//! Layout tests over styled documents.

use crate::{
	Document, NodeId, Tag,
	css::Property as P,
	gfx::{self, Size, Vec2},
};

/// A document with `css` registered, `html,body` margin-free.
fn doc(css: &str) -> Document {
	let mut doc = Document::new();
	let errors = doc.add_sheet("base.css", "html,body{margin:0} *{box-sizing:border-box}");
	assert!(errors.is_empty(), "{errors:?}");
	let errors = doc.add_sheet("test.css", css);
	assert!(errors.is_empty(), "{errors:?}");
	doc
}

/// Appends a `tag` with `class` to `parent`.
fn el(doc: &mut Document, parent: NodeId, tag: Tag, class: &str) -> NodeId {
	let node = doc.create(tag);
	if !class.is_empty() {
		for c in class.split(' ') {
			doc.add_class(node, c);
		}
	}
	doc.append(parent, node);
	node
}

/// The box of a node relative to the body.
fn rect(doc: &Document, node: NodeId) -> gfx::Rect {
	let at = doc.offset_in(node, doc.body());
	gfx::Rect::from_origin_size(at, doc.box_size(node))
}

#[test]
fn vertical_inline_fragments_follow_columns_and_span_orientations() {
	let mut d = doc(
		".v{width:100px;height:60px;writing-mode:vertical-rl;font-size:16px;line-height:20px;\
		 white-space:pre}
		 .upright{text-orientation:upright}",
	);
	let body = d.body();
	let v = el(&mut d, body, Tag::Div, "v");
	let first = d.append_text(v, "AB\n");
	let span = el(&mut d, v, Tag::Span, "upright");
	let second = d.append_text(span, "CD");
	d.flush();

	let inline = d.node(v).layout.inline.as_ref().unwrap();
	let a = inline.span_rects(first).next().unwrap();
	let b = inline.span_rects(second).next().unwrap();
	assert!(a.x > b.x && b.x > 0.0, "vertical-rl starts at the right edge: {a:?}, {b:?}");
	assert_eq!(a.y, b.y);
	assert!(a.h > 0.0 && b.h > 0.0);
	let paragraph = &inline.paragraph;
	assert!(paragraph.lines[0].runs.iter().all(|run| !run.upright));
	assert!(paragraph.lines[1].runs.iter().all(|run| run.upright));
	let span = inline.spans.iter().position(|&id| id == second).unwrap() as u32;
	let caret = paragraph.caret_rect(span, 1, 0.0).center();
	assert_eq!(paragraph.hit(caret.x, caret.y), (span, 1));
}

#[test]
fn vertical_glyph_ink_keeps_upright_glyphs_from_turning_twice() {
	let mut d = doc(
		".v{writing-mode:vertical-lr;font-size:32px}
		 .upright{text-orientation:upright}",
	);
	let body = d.body();
	let sideways = el(&mut d, body, Tag::Div, "v");
	let upright = el(&mut d, body, Tag::Div, "v upright");
	d.append_text(sideways, "I");
	d.append_text(upright, "I");
	let a = d.glyph_ink(sideways).unwrap();
	let b = d.glyph_ink(upright).unwrap();
	assert!(a.w > a.h && b.h > b.w, "{a:?} versus {b:?}");
	assert!((a.w - b.h).abs() < 0.02 && (a.h - b.w).abs() < 0.02);
}

#[test]
fn vertical_baseline_shift_raises_toward_block_start() {
	let mut d = doc(
		".v{writing-mode:vertical-rl;font-size:20px;line-height:24px}
		 .raised{baseline-shift:25%}",
	);
	let body = d.body();
	let v = el(&mut d, body, Tag::Div, "v");
	let a = d.append_text(v, "A");
	let raised = el(&mut d, v, Tag::Span, "raised");
	let b = d.append_text(raised, "A");
	let glyphs = d.glyph_info(v);
	let at = |node| glyphs.iter().find(|g| g.node == node).unwrap().position;
	assert!((at(b).x - at(a).x - 5.0).abs() < 0.02);
	assert!(at(b).y > at(a).y);
}

#[test]
fn vertical_textarea_uses_height_for_wrapping_and_reports_vertical_stops() {
	let mut d = doc(
		".v{display:block;writing-mode:vertical-rl;text-orientation:upright;width:100px;height:55px;\
		 line-height:20px;font-size:16px;overflow-wrap:anywhere}",
	);
	let body = d.body();
	let field = el(&mut d, body, Tag::Textarea, "v");
	d.set_input_value(field, "ABCDEFGHI");
	d.flush();
	let lines = d.field_lines(field);
	assert!(lines.len() > 1, "content wraps at the field's physical height");
	assert!(lines.iter().all(|l| l.vertical && l.rect.h <= 55.0));
	assert!(lines[0].rect.x > lines[1].rect.x);
	assert!(lines[0].stops.windows(2).all(|s| s[0].1 < s[1].1));
}

#[test]
fn block_margins_collapse() {
	let mut d = doc(".a{height:10px;margin:0 0 20px}.b{height:10px;margin:30px 0 0}");
	let body = d.body();
	let a = el(&mut d, body, Tag::Div, "a");
	let b = el(&mut d, body, Tag::Div, "b");
	d.flush();
	assert_eq!(rect(&d, a).y, 0.0);
	assert_eq!(rect(&d, b).y, 40.0, "30px wins over 20px");
	assert_eq!(rect(&d, a).w, 800.0, "blocks stretch to the viewport");
}

#[test]
fn flex_row_gap_grow_and_ellipsis() {
	let mut d = doc(
		".row{display:flex;gap:8px;width:200px;white-space:nowrap}.i{width:20px;height:10px;flex:\
		 none}.lbl{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis}",
	);
	let body = d.body();
	let row = el(&mut d, body, Tag::Div, "row");
	el(&mut d, row, Tag::Div, "i");
	let lbl = el(&mut d, row, Tag::Span, "lbl");
	d.append_text(lbl, "a very long label that cannot possibly fit into the remaining space");
	d.flush();
	let gfx::Rect { x, w, .. } = rect(&d, lbl);
	assert_eq!(x, 28.0);
	assert_eq!(w, 172.0, "min-width:0 lets the item shrink below its content");
	let ifc = d
		.node(lbl)
		.layout
		.inline
		.as_ref()
		.expect("label is an IFC root");
	assert_eq!(ifc.paragraph.lines.len(), 1);
	assert!(ifc.paragraph.lines[0].width <= 172.0 + 0.01, "truncated to the box");
	assert!(ifc.paragraph.max_content > 172.0);
}

#[test]
fn ellipsis_at_path_keeps_the_leaf_and_middle_keeps_both_ends() {
	let mut d = doc(
		".p{width:180px;font:14px/20px \
		 sans-serif;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}.\
		 path{-stencil-ellipsis-at:path}.mid{-stencil-ellipsis-at:middle}",
	);
	let body = d.body();
	let source = "/Users/can/Projects/stencil/crates/tern/src/view/routes/users.ts";
	let path = el(&mut d, body, Tag::Div, "p path");
	d.append_text(path, source);
	let mid = el(&mut d, body, Tag::Div, "p mid");
	d.append_text(mid, source);
	let end = el(&mut d, body, Tag::Div, "p");
	d.append_text(end, source);
	d.flush();
	// The line's runs in visual order, the ellipsis as `…`.
	let shown = |node: NodeId| {
		let line = &d
			.node(node)
			.layout
			.inline
			.as_ref()
			.expect("an IFC")
			.paragraph
			.lines[0];
		assert!(line.width <= 180.0 + 0.01, "fits the box: {}", line.width);
		line
			.runs
			.iter()
			.map(|run| {
				if run.text_range.is_empty() {
					"\u{2026}"
				} else {
					&source[run.text_range.clone()]
				}
			})
			.collect::<String>()
	};
	let cut = shown(path);
	assert!(cut.contains("\u{2026}/") && cut.ends_with("/users.ts"), "{cut}");
	let cut = shown(mid);
	let (head, tail) = cut.split_once('\u{2026}').expect("a middle ellipsis");
	assert!(source.starts_with(head) && source.ends_with(tail) && !tail.is_empty(), "{cut}");
	assert!(shown(end).ends_with('\u{2026}'), "end stays the default");
}

/// A collapsed rail hides its labels with `font-size: 0`: they take no
/// width and lay out no glyphs to paint.
#[test]
fn font_size_zero_labels_take_no_room_and_lay_out_no_glyphs() {
	let mut d = doc(
		".rail{display:flex;font:14px/20px \
		 sans-serif}.item{display:flex;align-items:center}.ico{width:16px;height:16px;flex:none}.\
		 lbl{font-size:0}",
	);
	let body = d.body();
	let rail = el(&mut d, body, Tag::Div, "rail");
	let item = el(&mut d, rail, Tag::Div, "item");
	el(&mut d, item, Tag::Div, "ico");
	let lbl = el(&mut d, item, Tag::Span, "lbl");
	d.append_text(lbl, "Projects");
	d.flush();
	assert_eq!(rect(&d, item).w, 16.0, "the label adds no width");
	let para = &d
		.node(lbl)
		.layout
		.inline
		.as_ref()
		.expect("the label's paragraph")
		.paragraph;
	assert_eq!(para.width, 0.0);
	assert!(
		para
			.lines
			.iter()
			.flat_map(|line| &line.runs)
			.all(|run| run.glyphs.is_empty())
	);
}

/// `white-space: nowrap` on an inline element keeps it on one line inside
/// a wrapping paragraph: a `<code>` command moves whole to the next line.
#[test]
fn a_nowrap_inline_moves_whole_to_the_next_line() {
	let mut d = doc(".p{width:150px;font:14px/20px sans-serif}.code{white-space:nowrap}");
	let body = d.body();
	let p = el(&mut d, body, Tag::Div, "p");
	d.append_text(p, "Then run ");
	let code = el(&mut d, p, Tag::Span, "code");
	d.append_text(code, "tern remote serve --port 7700");
	d.append_text(p, " on it.");
	d.flush();
	let ifc = d.node(p).layout.inline.as_ref().expect("the paragraph");
	let span = ifc
		.spans
		.iter()
		.position(|&s| s == code || d.node(s).parent == Some(code));
	let span = span.expect("the code span is in the paragraph") as u32;
	let lines: Vec<usize> = ifc
		.paragraph
		.lines
		.iter()
		.enumerate()
		.filter(|(_, line)| {
			line
				.runs
				.iter()
				.any(|run| run.span == span && !run.glyphs.is_empty())
		})
		.map(|(index, _)| index)
		.collect();
	assert_eq!(lines.len(), 1, "the command is on one line: {lines:?}");
	assert!(lines[0] > 0, "it moved below \"Then run\"");
}

#[test]
fn flex_order_is_stable_across_flattened_children_and_anonymous_runs() {
	let mut d = doc(concat!(
		".flow{display:flex;flex-direction:column;font:14px/20px sans-serif}",
		".item{flex:none;height:10px}.contents{display:contents}.first{order:-1}",
	));
	let body = d.body();
	let flow = el(&mut d, body, Tag::Div, "flow");
	let before = el(&mut d, flow, Tag::Div, "item");
	let contents = el(&mut d, flow, Tag::Div, "contents");
	let text = d.append_text(contents, "one line");
	let after = el(&mut d, contents, Tag::Div, "item");
	d.flush();
	assert_eq!(rect(&d, before).y, 0.0);
	assert_eq!(rect(&d, after).y, 30.0);

	d.add_class(after, "first");
	d.flush();
	assert_eq!(rect(&d, after).y, 0.0);
	assert_eq!(rect(&d, before).y, 10.0);
	let run = &d.node(flow).layout.anonymous[0];
	assert!(run.spans.contains(&text));
	assert_eq!(run.origin[1], 20.0);
}

#[test]
fn children_of_a_contents_box_blockify_by_its_box_parent() {
	let mut d = doc(concat!(
		".row{display:flex;width:200px;font:14px/20px sans-serif}",
		".row.stack{display:block;white-space:nowrap}",
		".slot{display:contents}",
		".lbl{flex:1;min-width:0;overflow:hidden;white-space:nowrap}",
		".meta{flex:none;display:inline-block;width:20px;height:10px}",
	));
	let body = d.body();
	let row = el(&mut d, body, Tag::Div, "row");
	let slot = el(&mut d, row, Tag::Span, "slot");
	let label = el(&mut d, slot, Tag::Span, "lbl");
	d.append_text(label, "a provider name far too long for a row two hundred pixels wide");
	let meta = el(&mut d, slot, Tag::Span, "meta");
	d.flush();
	// The row's items: the label shrinks and leaves the meta its width.
	assert_eq!((rect(&d, label).w, rect(&d, meta).x), (180.0, 180.0));

	// A block row makes them inline-level again (the meta follows the
	// label's text on its line), a flex row items again.
	d.add_class(row, "stack");
	d.flush();
	assert!(rect(&d, meta).x > 200.0, "after the text: {:?}", rect(&d, meta));
	d.remove_class(row, "stack");
	d.flush();
	assert_eq!((rect(&d, label).w, rect(&d, meta).x), (180.0, 180.0));
}

#[test]
fn moving_a_contents_box_blockifies_its_children_by_the_new_box_parent() {
	let mut d = doc(concat!(
		".row{width:200px;font:14px/20px sans-serif;white-space:nowrap}.flex{display:flex}",
		".slot{display:contents}",
		".slot::before{content:\"•\";flex:none;width:10px}",
		".lbl{flex:1;min-width:0;overflow:hidden}",
		".meta{flex:none;display:inline-block;width:20px;height:10px}",
	));
	let body = d.body();
	let block = el(&mut d, body, Tag::Div, "row");
	let flex = el(&mut d, body, Tag::Div, "row flex");
	let slot = el(&mut d, block, Tag::Span, "slot");
	let label = el(&mut d, slot, Tag::Span, "lbl");
	d.append_text(label, "a provider name far too long for a row two hundred pixels wide");
	let meta = el(&mut d, slot, Tag::Span, "meta");
	d.flush();
	assert!(rect(&d, meta).x > 200.0, "inline after the text: {:?}", rect(&d, meta));

	// Moved into a flex row, its children and generated box are the row's
	// items: the 10px bullet, the label shrunk, then the meta.
	d.append(flex, slot);
	d.flush();
	assert_eq!((rect(&d, label).w, rect(&d, meta).x), (170.0, 180.0));
}

#[test]
fn a_contents_box_shown_again_blockifies_its_children_by_a_changed_box_parent() {
	let mut d = doc(concat!(
		".row{display:flex;width:200px;font:14px/20px sans-serif;white-space:nowrap}",
		".row.stack{display:block}",
		".slot{display:contents}.slot.hide{content-visibility:hidden}",
		".lbl{flex:1;min-width:0;overflow:hidden}",
		".meta{flex:none;display:inline-block;width:20px;height:10px}",
	));
	let body = d.body();
	let row = el(&mut d, body, Tag::Div, "row");
	let slot = el(&mut d, row, Tag::Span, "slot");
	let label = el(&mut d, slot, Tag::Span, "lbl");
	d.append_text(label, "a provider name far too long for a row two hundred pixels wide");
	let meta = el(&mut d, slot, Tag::Span, "meta");
	d.flush();
	assert_eq!(rect(&d, meta).x, 180.0);

	// The row turns block while the slot's contents are skipped: shown
	// again, they are inline-level (the meta follows the label's text).
	d.add_class(slot, "hide");
	d.flush();
	d.add_class(row, "stack");
	d.flush();
	d.remove_class(slot, "hide");
	d.flush();
	assert!(rect(&d, meta).x > 200.0, "after the text: {:?}", rect(&d, meta));
}

#[test]
fn inline_layout_follows_runs_renumbered_by_a_removal() {
	let mut d = doc(".item{height:10px}");
	let body = d.body();
	let flow = el(&mut d, body, Tag::Div, "");
	let first = d.append_text(flow, "first");
	let gap = el(&mut d, flow, Tag::Div, "item");
	let second = d.append_text(flow, "second");
	el(&mut d, flow, Tag::Div, "item");
	let third = d.append_text(flow, "third");
	d.flush();
	let run = |d: &Document, text| {
		let (owner, ifc) = super::inline_layout(d, text).expect("text is laid out");
		assert_eq!(owner, flow);
		let runs = &d.node(flow).layout.anonymous;
		runs.iter().position(|r| std::ptr::eq(r, ifc)).unwrap()
	};
	assert_eq!((run(&d, second), run(&d, third)), (1, 2));

	d.remove(first);
	d.remove(gap);
	d.flush();
	assert_eq!((run(&d, second), run(&d, third)), (0, 1));
	assert!(super::inline_layout(&d, first).is_none());
}

#[test]
fn calc_lengths_follow_restyles_removals_and_new_boxes() {
	// `calc()` lengths live in a table behind handles each box owns: a
	// restyle that adds, swaps or drops expressions, and a freed box whose
	// slots a new box takes, must each resolve to their own expression.
	let mut d = doc(concat!(
		".a{width:calc(50% - 10px);height:0;padding-top:calc(10% + 2px)}",
		".a.b{width:calc(25% + 4px);height:20px;padding:0 0 0 calc(1% + 1px)}",
		".c{width:calc(10% + 3px);height:5px}",
	));
	let body = d.body();
	let a = el(&mut d, body, Tag::Div, "a");
	d.flush();
	assert_eq!(rect(&d, a).size(), gfx::Size::new(390.0, 82.0));
	d.toggle_class(a, "b", true);
	d.flush();
	assert_eq!(rect(&d, a).size(), gfx::Size::new(204.0, 20.0));
	assert_eq!(d.node(a).layout.padding.left, 9.0);
	d.toggle_class(a, "b", false);
	d.flush();
	assert_eq!(rect(&d, a).size(), gfx::Size::new(390.0, 82.0));
	d.remove(a);
	let c = el(&mut d, body, Tag::Div, "c");
	d.flush();
	assert_eq!(rect(&d, c).size(), gfx::Size::new(83.0, 5.0));
}

#[test]
fn ch_uses_the_elements_font_advance_before_layout_quantization() {
	let mut d = doc(concat!(
		".a{font-size:20px;width:10ch;height:1ch;padding-left:calc(2ch + 1px)}",
		".b{font-size:40px;width:3ch;height:10px}",
	));
	let body = d.body();
	let a = el(&mut d, body, Tag::Div, "a");
	let b = el(&mut d, a, Tag::Div, "b");
	d.flush();
	let (ch_a, ch_b) = (d.font_metrics(a).unwrap().ch, d.font_metrics(b).unwrap().ch);
	let quantize = |px: f32| (px * 64.0).round() / 64.0;
	assert_eq!(rect(&d, a), gfx::Rect::new(0.0, 0.0, quantize(10.0 * ch_a), quantize(ch_a)));
	assert_eq!(
		rect(&d, b),
		gfx::Rect::new(quantize(2.0 * ch_a + 1.0), 0.0, quantize(3.0 * ch_b), 10.0),
	);
}

#[test]
fn grid_auto_then_fr() {
	let mut d =
		doc(".g{display:grid;grid-template-columns:auto 1fr;width:300px}.k{width:50px;height:10px}");
	let body = d.body();
	let g = el(&mut d, body, Tag::Div, "g");
	let k = el(&mut d, g, Tag::Div, "k");
	let v = el(&mut d, g, Tag::Div, "");
	d.flush();
	assert_eq!(rect(&d, k).w, 50.0);
	assert_eq!(rect(&d, v).x, 50.0);
	assert_eq!(rect(&d, v).w, 250.0);
}

#[test]
fn grid_column_pins_an_item_to_its_column() {
	let mut d = doc(concat!(
		".g{display:grid;grid-template-columns:14px 1fr;column-gap:8px;width:200px}",
		".k,.n{height:10px}.n{grid-column:2}",
	));
	let body = d.body();
	let g = el(&mut d, body, Tag::Div, "g");
	let k = el(&mut d, g, Tag::Div, "k");
	let n = el(&mut d, g, Tag::Div, "n");
	d.flush();
	assert_eq!(rect(&d, k), gfx::Rect::new(0.0, 0.0, 14.0, 10.0));
	assert_eq!(rect(&d, n), gfx::Rect::new(22.0, 0.0, 178.0, 10.0), "the note sits in column 2");
}

#[test]
fn zero_fr_rows_collapse_accordion() {
	let mut d = doc(
		".acc{display:grid;grid-template-rows:0fr}.acc>div{overflow:hidden;min-height:0}.\
		 inner{height:100px}",
	);
	let body = d.body();
	let acc = el(&mut d, body, Tag::Div, "acc");
	let wrap = el(&mut d, acc, Tag::Div, "");
	el(&mut d, wrap, Tag::Div, "inner");
	d.flush();
	assert_eq!(rect(&d, acc).h, 0.0);
	assert_eq!(rect(&d, wrap).h, 0.0);
	assert_eq!(d.scroll_size(wrap).h, 100.0);
	d.add_class(acc, "open");
	d.add_sheet("open.css", ".acc.open{grid-template-rows:1fr}");
	d.flush();
	assert_eq!(rect(&d, acc).h, 100.0);
}

#[test]
fn absolute_inset_zero_fills_parent() {
	let mut d = doc(
		".p{position:relative;width:100px;height:50px;margin:10px;border:2px solid \
		 red}.c{position:absolute;inset:0}",
	);
	let body = d.body();
	let p = el(&mut d, body, Tag::Div, "p");
	let c = el(&mut d, p, Tag::Div, "c");
	d.flush();
	let l = &d.node(c).layout;
	assert_eq!([l.x, l.y, l.width, l.height], [2.0, 2.0, 96.0, 46.0], "padding box of the parent");
}

#[test]
fn fixed_topbar_is_viewport_relative() {
	let mut d = doc(".w{margin:40px;padding:10px}.t{position:fixed;inset:0 0 auto 0;height:56px}");
	let body = d.body();
	let w = el(&mut d, body, Tag::Div, "w");
	let t = el(&mut d, w, Tag::Div, "t");
	d.flush();
	assert_eq!(super::layout_parent(&d, t), Some(d.root()));
	let l = &d.node(t).layout;
	assert_eq!([l.x, l.y, l.width, l.height], [0.0, 0.0, 800.0, 56.0]);
}

#[test]
fn ifc_wraps_and_chip_spacer_widens_line() {
	let mut d =
		doc(".p{width:100px;font-size:14px}.q{white-space:nowrap}.chip code{padding:1px 5px}");
	let body = d.body();
	let p = el(&mut d, body, Tag::P, "p");
	d.append_text(p, "several words that must wrap onto more than one line here");
	let plain = el(&mut d, body, Tag::Div, "q");
	d.append_text(plain, "ab");
	let code = el(&mut d, plain, Tag::Code, "");
	d.append_text(code, "cd");
	let chip = el(&mut d, body, Tag::Div, "q chip");
	d.append_text(chip, "ab");
	let code2 = el(&mut d, chip, Tag::Code, "");
	d.append_text(code2, "cd");
	d.flush();
	let ifc = d.node(p).layout.inline.as_ref().expect("p is an IFC root");
	assert!(ifc.paragraph.lines.len() > 1);
	assert!(ifc.paragraph.lines.iter().all(|l| l.width <= 100.01));
	assert!(rect(&d, p).h >= ifc.paragraph.height);
	let w0 = d
		.node(plain)
		.layout
		.inline
		.as_ref()
		.unwrap()
		.paragraph
		.lines[0]
		.width;
	let w1 = d.node(chip).layout.inline.as_ref().unwrap().paragraph.lines[0].width;
	assert!((w1 - w0 - 10.0).abs() < 0.05, "{w0} {w1}");
	let (owner, ifc) = super::inline_layout(&d, code2).expect("code is inline");
	assert_eq!(owner, chip);
	assert_eq!(ifc.span_rects(code2).count(), 1);
	assert!(!d.node(code2).layout.has_box);
}

#[test]
fn table_sizes_three_columns() {
	let mut d = doc("table{width:300px;border-collapse:collapse}td{padding:4px}");
	let body = d.body();
	let table = el(&mut d, body, Tag::Table, "");
	let tbody = el(&mut d, table, Tag::Tbody, "");
	let mut rows = Vec::new();
	for texts in [["a", "bbbbbbbb", "c"], ["dd", "e", "ffff"]] {
		let tr = el(&mut d, tbody, Tag::Tr, "");
		let mut cells = Vec::new();
		for t in texts {
			let td = el(&mut d, tr, Tag::Td, "");
			d.append_text(td, t);
			cells.push(td);
		}
		rows.push(cells);
	}
	d.flush();
	assert_eq!(rect(&d, table).w, 300.0);
	let xs: Vec<gfx::Rect> = rows[0].iter().map(|&c| rect(&d, c)).collect();
	let total: f32 = xs.iter().map(|r| r.w).sum();
	assert!((total - 300.0).abs() < 0.05, "{xs:?}");
	assert!(xs[0].x < xs[1].x && xs[1].x < xs[2].x);
	assert!(xs[1].w > xs[0].w, "wider content gets a wider column");
	for (a, b) in rows[0].iter().zip(&rows[1]) {
		assert_eq!(rect(&d, *a).x, rect(&d, *b).x);
		assert_eq!(rect(&d, *a).w, rect(&d, *b).w);
	}
	assert!(rect(&d, rows[1][0]).y > rect(&d, rows[0][0]).y);
}

/// A one-row table of `texts` in a `div.{class}`; its cells.
fn table_row(d: &mut Document, class: &str, texts: &[&str]) -> Vec<NodeId> {
	let body = d.body();
	let wrap = el(d, body, Tag::Div, class);
	let table = el(d, wrap, Tag::Table, "");
	let tr = el(d, table, Tag::Tr, "");
	texts
		.iter()
		.map(|t| {
			let td = el(d, tr, Tag::Td, "");
			d.append_text(td, t);
			td
		})
		.collect()
}

#[test]
fn widest_table_shrink_keeps_short_columns_whole() {
	let mut d = doc(
		"table{border-collapse:collapse}td{padding:0}.wide{width:4000px}.narrow{width:400px}.widest \
		 table{-stencil-table-shrink:widest}",
	);
	let texts = [
		"06-14",
		"Brought the ladder back, but only for waits on a message from another agent",
		"Replaced the hub with wait and dropped a cap",
	];
	let natural = table_row(&mut d, "wide", &texts);
	let auto = table_row(&mut d, "narrow", &texts);
	let widest = table_row(&mut d, "narrow widest", &texts);
	d.flush();
	let w = |cells: &[NodeId]| cells.iter().map(|&c| rect(&d, c).w).collect::<Vec<_>>();
	let (natural, auto, widest) = (w(&natural), w(&auto), w(&widest));
	assert!(auto[0] < natural[0], "Blink's default squeezes the date too: {auto:?}");
	assert!((widest[0] - natural[0]).abs() < 0.05, "{widest:?} vs {natural:?}");
	assert!(widest[1] > widest[2], "the longer text gets the wider column: {widest:?}");
	let cap = (400.0 - widest[0]) / 2.0;
	assert!(widest[2] >= cap * 0.75 - 0.05, "the shorter keeps 3/4 of the cap: {widest:?}");
	assert!((widest.iter().sum::<f32>() - 400.0).abs() < 0.05, "{widest:?}");
}

#[test]
fn table_break_breaks_a_long_word_only_short_of_room() {
	// `-stencil-table-break`: a column of `break-word` cells keeps a word
	// longer than 120px whole while the table has room; short of it the word
	// breaks (no narrower than 120px) instead of the prose column shrinking
	// to its longest word and the table overflowing.
	let mut d = doc(
		"table{border-collapse:collapse;-stencil-table-break:120px}td{padding:0;overflow-wrap:\
		 break-word}.wide{width:4000px}.roomy{width:1400px}.tight{width:400px}.cramped{width:200px}.\
		 normal td{overflow-wrap:normal}",
	);
	let texts = [
		"27614e8863",
		"Rescanned work folds before mounting and mounted folded blocks as stubs hydrated on demand",
		"folded_work_blocks_mount_as_stubs_and_do_not_delay_the_bottom_answer",
	];
	let natural = table_row(&mut d, "wide", &texts);
	let roomy = table_row(&mut d, "roomy", &texts);
	let tight = table_row(&mut d, "tight", &texts);
	let cramped = table_row(&mut d, "cramped", &texts);
	let kept = table_row(&mut d, "tight normal", &texts);
	d.flush();
	let w = |cells: &[NodeId]| cells.iter().map(|&c| rect(&d, c).w).collect::<Vec<_>>();
	let (natural, roomy, tight) = (w(&natural), w(&roomy), w(&tight));
	let (cramped, kept) = (w(&cramped), w(&kept));
	let word = natural[2];
	assert!(word > 300.0, "{natural:?}");
	assert!(roomy[2] >= word - 0.05, "with room the word stays whole: {roomy:?}");
	assert!(near(tight.iter().sum(), 400.0), "short of room the table fits: {tight:?}");
	assert!(tight[2] < word && tight[2] >= 120.0, "{tight:?}");
	assert!(near(tight[0], natural[0]), "the hash keeps its line: {tight:?}");
	assert!(near(cramped[2], 120.0) && near(cramped[0], natural[0]), "{cramped:?}");
	// Cells keeping words whole keep CSS's layout: every column at its
	// longest word, the table wider than its container.
	assert!(kept[2] >= word - 0.05 && kept.iter().sum::<f32>() > 401.0, "{kept:?}");
	assert!(tight[1] > kept[1] + 20.0, "the prose gets the room: {tight:?} vs {kept:?}");
}

#[test]
fn squeezed_table_text_never_outgrows_its_natural_column_under_any_overflow_wrap() {
	// A table with no room lays its columns out at their min-content, one
	// with all the room at their max-content. Under every `overflow-wrap`
	// and wrapping `white-space` (tabs and runs of spaces kept included), a
	// squeezed cell is never wider than its natural one, and where words
	// may break its lines fit it.
	let mut d = doc(
		"table{border-collapse:collapse}td{padding:0}.wide{width:4000px}.none{width:1px}.bw \
		 td{overflow-wrap:break-word}.any td{overflow-wrap:anywhere}.pw td{white-space:pre-wrap}",
	);
	let texts = [
		"see folded_work_blocks_mount_as_stubs",
		"ab\tcdefgh\tij   klm",
		"x",
		"path/to/a/file_name.rs, then a little more prose",
	];
	for wrap in ["", "bw", "any"] {
		for space in ["", "pw"] {
			let class = |room: &str| {
				[room, wrap, space]
					.into_iter()
					.filter(|c| !c.is_empty())
					.collect::<Vec<_>>()
					.join(" ")
			};
			let natural = table_row(&mut d, &class("wide"), &texts);
			let squeezed = table_row(&mut d, &class("none"), &texts);
			d.flush();
			for (&n, &s) in natural.iter().zip(&squeezed) {
				let (max, min) = (rect(&d, n).w, rect(&d, s).w);
				assert!(min <= max + 0.05, "{wrap} {space}: min-content {min} over max-content {max}");
				let widest = d.node(s).layout.inline.as_ref().map_or(0.0, |i| {
					i.paragraph
						.lines
						.iter()
						.map(|l| l.width)
						.fold(0.0, f32::max)
				});
				if !wrap.is_empty() {
					assert!(widest <= min + 0.05, "{wrap} {space}: a line {widest} overflows {min}");
				}
			}
		}
	}
}

#[test]
fn table_floor_keeps_prose_columns_readable_and_overflows_short_of_room() {
	// `-stencil-table-floor: 50%`: short of room each prose column keeps half
	// the container and the table overflows it, where auto layout squeezes
	// them to fit; the date, wanting less than the floor, keeps its width.
	let mut d = doc(
		"table{border-collapse:collapse}td{padding:0}.floor \
		 table{-stencil-table-floor:50%}.wide{width:4000px}.tight{width:300px}",
	);
	let texts = [
		"06-14",
		"Brought the ladder back, but only for waits on a message from another agent",
		"Rescanned work folds before mounting and mounted folded blocks as stubs",
	];
	let natural = table_row(&mut d, "wide floor", &texts);
	let squeezed = table_row(&mut d, "tight", &texts);
	let floored = table_row(&mut d, "tight floor", &texts);
	d.flush();
	let w = |cells: &[NodeId]| cells.iter().map(|&c| rect(&d, c).w).collect::<Vec<_>>();
	let (natural, squeezed, floored) = (w(&natural), w(&squeezed), w(&floored));
	assert!(natural[1] > 300.0, "with room every column keeps its line: {natural:?}");
	assert!(near(squeezed.iter().sum(), 300.0) && squeezed[1] < 150.0, "{squeezed:?}");
	assert!(near(floored[1], 150.0) && near(floored[2], 150.0), "{floored:?}");
	assert!(near(floored[0], natural[0]), "the date keeps its width: {floored:?}");
	assert!(floored.iter().sum::<f32>() > 300.0, "the table overflows: {floored:?}");
}

#[test]
fn table_measure_widens_columns_once_the_table_overflows() {
	// `-stencil-table-measure: 80%`: a table its floors (40%) fit still fits;
	// one they overflow gives each column up to 80% of the container, but no
	// more than its longest line, and leaves a pinned column (it covers the
	// others) at its floor.
	let mut d = doc(
		"table{border-collapse:collapse;-stencil-table-floor:40%}td{padding:0}.measure \
		 table{-stencil-table-measure:80%}.pin \
		 td:first-child{position:sticky;left:0}.wide{width:4000px}.tight{width:300px}",
	);
	let prose = "Rescanned work folds before mounting and mounted folded blocks as stubs";
	let two = [prose, prose];
	let four = [prose, "06-14", prose, prose];
	let natural = table_row(&mut d, "wide measure", &four);
	let fits = table_row(&mut d, "tight measure", &two);
	let floored = table_row(&mut d, "tight", &four);
	let scrolls = table_row(&mut d, "tight measure", &four);
	let pinned = table_row(&mut d, "tight measure pin", &four);
	d.flush();
	let w = |cells: &[NodeId]| cells.iter().map(|&c| rect(&d, c).w).collect::<Vec<_>>();
	let date = w(&natural)[1];
	let near_all = |got: &[f32], want: &[f32]| {
		assert!(got.iter().zip(want).all(|(&g, &w)| near(g, w)), "{got:?}, not {want:?}");
	};
	near_all(&w(&fits), &[150.0, 150.0]);
	near_all(&w(&floored), &[120.0, date, 120.0, 120.0]);
	near_all(&w(&scrolls), &[240.0, date, 240.0, 240.0]);
	near_all(&w(&pinned), &[120.0, date, 240.0, 240.0]);
}

#[test]
fn table_measure_gives_prose_the_room_short_columns_spare_on_two_lines() {
	// `-stencil-table-floor: 200px`, `-stencil-table-measure: 300px`: 480px
	// hold the prose's measure and the label only wrapped, to two lines at
	// most, while the date (under half the floor) stays whole; 380px hold less
	// than the measure and still fit; 300px are under the floors and scroll,
	// the label whole again. The text is small enough for that in system
	// fonts wider than the Mac's.
	let mut d = doc(
		"table{font-size:13px;border-collapse:collapse;-stencil-table-floor:200px;\
		 -stencil-table-measure:300px}td{padding:0}.wide{width:4000px}.fits{width:480px}.\
		 tight{width:380px}.scrolls{width:300px}",
	);
	let prose = "Rescanned work folds before mounting and mounted folded blocks as stubs";
	let texts = ["06-14", "Rarely, a borderline repro", prose];
	let rows = ["wide", "fits", "tight", "scrolls"].map(|class| table_row(&mut d, class, &texts));
	d.flush();
	let [natural, fits, tight, scrolls] =
		rows.map(|cells| cells.iter().map(|&c| rect(&d, c).w).collect::<Vec<_>>());
	for (got, width) in [(&fits, 480.0), (&tight, 380.0)] {
		assert!(near(got.iter().sum(), width), "it fits: {got:?}");
		assert!(near(got[0], natural[0]), "the date stays whole: {got:?} of {natural:?}");
		assert!(got[1] < natural[1] && got[1] >= natural[1] / 2.0, "two lines: {got:?}");
	}
	assert!(fits[2] >= 299.95, "the prose has its measure: {fits:?}");
	assert!(tight[2] > 200.0 && tight[2] < 300.0, "the prose takes what is left: {tight:?}");
	assert!(near(scrolls[1], natural[1]) && near(scrolls[2], 300.0), "{scrolls:?}");
}

#[test]
fn percent_max_width_chip_widens_its_table_column_to_its_longest_word() {
	// A chip that wraps inside its own box (inline-block, `max-width: 100%`)
	// adds its own min-content width to its cell's: the column fits the
	// chip's longest word instead of the word overflowing a narrow column.
	let mut d = doc(
		"table{width:300px;border-collapse:collapse}td{padding:0}code{display:inline-block;\
		 max-width:100%;padding:0 5px}.probe{display:inline-block;padding:0 5px}",
	);
	let body = d.body();
	let probe = el(&mut d, body, Tag::Span, "probe");
	d.append_text(probe, "moonshotai_kimi_k3");
	let table = table_in(&mut d, "");
	let tr = el(&mut d, table, Tag::Tr, "");
	let cell = el(&mut d, tr, Tag::Td, "");
	let code = el(&mut d, cell, Tag::Code, "");
	d.append_text(code, "moonshotai_kimi_k3 base");
	td(&mut d, tr, "a cell of prose long enough to want every pixel the table can give it", &[]);
	d.flush();
	let word = rect(&d, probe).w;
	assert!(rect(&d, cell).w >= word - 0.05, "{:?} vs {word}", rect(&d, cell));
	assert!(rect(&d, code).w >= word - 0.05, "{:?} vs {word}", rect(&d, code));
}

/// A `table` in a `div.{class}`.
fn table_in(d: &mut Document, class: &str) -> NodeId {
	let body = d.body();
	let wrap = el(d, body, Tag::Div, class);
	el(d, wrap, Tag::Table, "")
}

/// Appends a `td` holding `text` to `tr`, with attributes `attrs`.
fn td(d: &mut Document, tr: NodeId, text: &str, attrs: &[(&str, &'static str)]) -> NodeId {
	let td = el(d, tr, Tag::Td, "");
	d.append_text(td, text);
	for &(name, value) in attrs {
		d.set_attr(td, name, value);
	}
	td
}

/// Whether `a` and `b` are the same length, give or take layout quantizing.
fn near(a: f32, b: f32) -> bool {
	(a - b).abs() < 0.1
}

#[test]
fn colspan_row_spans_every_column_and_keeps_the_others_in_place() {
	let mut d = doc("table{width:300px;border-collapse:collapse}td{padding:0}");
	let table = table_in(&mut d, "");
	let tbody = el(&mut d, table, Tag::Tbody, "");
	let tr = el(&mut d, tbody, Tag::Tr, "");
	let category = td(&mut d, tr, "Category", &[]);
	let mut rows = Vec::new();
	for texts in [["Forum", "Threads", "Posts"], ["General", "12", "345"]] {
		let tr = el(&mut d, tbody, Tag::Tr, "");
		rows.push(texts.map(|t| td(&mut d, tr, t, &[])));
	}
	d.flush();
	// Set after a first layout: the table takes the new span.
	d.set_attr(category, "colspan", "3");
	d.flush();
	let c = rect(&d, category);
	let first = rows[0].map(|n| rect(&d, n));
	assert_eq!(c.x, first[0].x, "the spanning cell starts at the first column");
	assert!(near(c.w, 300.0), "it covers all three columns: {c:?}");
	assert!(near(first.iter().map(|r| r.w).sum(), 300.0), "{first:?}");
	assert!(first[0].x < first[1].x && first[1].x < first[2].x);
	for (a, b) in rows[0].iter().zip(&rows[1]) {
		assert_eq!(rect(&d, *a).x, rect(&d, *b).x);
		assert_eq!(rect(&d, *a).w, rect(&d, *b).w);
	}
}

#[test]
fn colspan_cell_covers_the_spacing_between_its_columns() {
	let mut d = doc("table{width:300px}td{padding:0}");
	let table = table_in(&mut d, "");
	let tr = el(&mut d, table, Tag::Tr, "");
	let wide = td(&mut d, tr, "x", &[("colspan", "2")]);
	let last = td(&mut d, tr, "y", &[]);
	let tr = el(&mut d, table, Tag::Tr, "");
	let cells = ["a", "b", "c"].map(|t| td(&mut d, tr, t, &[]));
	d.flush();
	let [a, b, c] = cells.map(|n| rect(&d, n));
	let (wide, last) = (rect(&d, wide), rect(&d, last));
	assert_eq!(wide.x, a.x);
	assert!(near(wide.w, a.w + 2.0 + b.w), "{wide:?} over {a:?} {b:?}");
	assert_eq!(last.x, c.x, "the next cell lands in the third column");
	assert_eq!(last.w, c.w);
}

#[test]
fn spanning_cell_with_wide_content_widens_its_columns() {
	let mut d =
		doc("table{border-collapse:collapse}td{padding:0}.wide{width:4000px}.narrow{width:20px}");
	let heading = "A heading much wider than the cells below it";
	let natural = table_row(&mut d, "wide", &[heading])[0];
	let table = table_in(&mut d, "wide");
	let tr = el(&mut d, table, Tag::Tr, "");
	td(&mut d, tr, "x", &[]);
	let spanning = td(&mut d, tr, heading, &[("colspan", "2")]);
	let tr = el(&mut d, table, Tag::Tr, "");
	td(&mut d, tr, "x", &[]);
	let below = [td(&mut d, tr, "bb", &[]), td(&mut d, tr, "bb", &[])];
	// Squeezed: the columns still hold the spanning cell's unbreakable word.
	let word = "Supercalifragilisticexpialidocious";
	let unbroken = table_row(&mut d, "wide", &[word])[0];
	let table = table_in(&mut d, "narrow");
	let tr = el(&mut d, table, Tag::Tr, "");
	let squeezed = td(&mut d, tr, word, &[("colspan", "2")]);
	let tr = el(&mut d, table, Tag::Tr, "");
	let under = [td(&mut d, tr, "a", &[]), td(&mut d, tr, "b", &[])];
	d.flush();

	let natural = rect(&d, natural).w;
	let spanning = rect(&d, spanning);
	let [b, c] = below.map(|n| rect(&d, n));
	assert!(near(spanning.w, natural), "max-content width: {spanning:?} vs {natural}");
	assert!(near(b.w + c.w, natural), "{b:?} {c:?} vs {natural}");
	assert!(near(b.w, c.w), "shared by the columns' max-content widths: {b:?} {c:?}");
	assert_eq!(spanning.x, b.x);

	let unbroken = rect(&d, unbroken).w;
	let squeezed = rect(&d, squeezed);
	let [a, b] = under.map(|n| rect(&d, n));
	assert!(near(squeezed.w, unbroken), "{squeezed:?} vs {unbroken}");
	assert!(near(a.w + b.w, unbroken), "{a:?} {b:?} vs {unbroken}");
}

#[test]
fn rows_with_fewer_cells_and_odd_spans_keep_their_columns() {
	let mut d = doc("table{width:300px;border-collapse:collapse}td{padding:0}");
	let table = table_in(&mut d, "");
	let tr = el(&mut d, table, Tag::Tr, "");
	let full = ["a", "bbbb", "cc"].map(|t| td(&mut d, tr, t, &[]));
	let tr = el(&mut d, table, Tag::Tr, "");
	let lone = td(&mut d, tr, "d", &[]);
	let tr = el(&mut d, table, Tag::Tr, "");
	// `0` and junk read as 1; a number with trailing text as its digits.
	let zero = td(&mut d, tr, "e", &[("colspan", "0")]);
	let junk = td(&mut d, tr, "f", &[("colspan", "x2")]);
	let tr = el(&mut d, table, Tag::Tr, "");
	let first = td(&mut d, tr, "g", &[]);
	let pair = td(&mut d, tr, "h", &[("colspan", " +2px")]);
	d.flush();
	let [a, b, c] = full.map(|n| rect(&d, n));
	let lone = rect(&d, lone);
	assert_eq!((lone.x, lone.w), (a.x, a.w), "a lone cell takes the first column");
	let (zero, junk) = (rect(&d, zero), rect(&d, junk));
	assert_eq!((zero.x, zero.w), (a.x, a.w));
	assert_eq!((junk.x, junk.w), (b.x, b.w));
	let (first, pair) = (rect(&d, first), rect(&d, pair));
	assert_eq!(first.w, a.w);
	assert_eq!(pair.x, b.x);
	assert!(near(pair.w, b.w + c.w), "{pair:?} over {b:?} {c:?}");
}

#[test]
fn input_placeholder_has_line_height() {
	let mut d = doc("input{font-size:15px;line-height:20px;padding:0;border:0;width:200px}");
	let body = d.body();
	let input = el(&mut d, body, Tag::Input, "");
	d.set_attr(input, "placeholder", "Search");
	d.flush();
	let l = &d.node(input).layout;
	assert_eq!(l.width, 200.0);
	assert_eq!(l.height, 20.0);
	let ifc = l.inline.as_ref().expect("input paragraph");
	assert_eq!(ifc.spans, vec![input]);
	assert!(ifc.paragraph.width > 0.0, "placeholder text is shaped");
}

#[test]
fn textarea_is_two_lines_tall_and_shows_its_placeholder_wrapped() {
	let mut d = doc(
		"textarea{font-size:15px;line-height:20px;padding:3px;border:1px \
		 solid;box-sizing:content-box;width:60px}",
	);
	let body = d.body();
	let area = el(&mut d, body, Tag::Textarea, "");
	d.set_attr(area, "placeholder", "Describe the change");
	d.flush();
	let l = &d.node(area).layout;
	assert_eq!([l.width, l.height], [68.0, 48.0], "two 20px lines plus padding and border");
	let ifc = l.inline.as_ref().expect("textarea paragraph");
	assert_eq!(ifc.origin, Vec2::new(4.0, 4.0), "text starts at the content-box top");
	assert!(ifc.paragraph.lines.len() > 1, "the placeholder wraps at 60px");

	d.set_input_value(area, "x");
	d.flush();
	let para = &d.node(area).layout.inline.as_ref().unwrap().paragraph;
	assert_eq!(para.lines.len(), 1, "the value replaces the placeholder");
}

#[test]
fn textarea_wraps_its_value_and_scrolls_the_overflow() {
	let mut d =
		doc("textarea{font-size:15px;line-height:20px;padding:0;border:0;width:50px;height:50px}");
	let body = d.body();
	let area = el(&mut d, body, Tag::Textarea, "");
	// A soft-wrapped line, an explicit break, an empty last line.
	d.set_input_value(area, "aaaa bbbb\ncc\n");
	d.flush();
	let l = &d.node(area).layout;
	assert_eq!([l.width, l.height], [50.0, 50.0], "CSS sizes the box, not the content");
	let para = &l.inline.as_ref().expect("textarea paragraph").paragraph;
	let tops: Vec<f32> = para.lines.iter().map(|line| line.y).collect();
	assert_eq!(tops, [0.0, 20.0, 40.0, 60.0]);
	assert_eq!(para.caret(0, 13), (0.0, 60.0, 20.0), "the caret after the final break");
	assert_eq!(d.scroll_size(area), Size::new(50.0, 80.0));
	assert_eq!(d.max_scroll(area), Vec2::new(0.0, 30.0));

	d.set_scroll(area, 0.0, 30.0);
	d.set_input_value(area, "short");
	d.flush();
	assert_eq!(
		d.node(area).scroll,
		Vec2::new(0.0, 0.0),
		"the offset is clamped when content shrinks"
	);
}

#[test]
fn field_sizing_content_grows_a_textarea_a_line_at_a_time_between_min_and_max() {
	let mut d = doc(
		"textarea{font-size:15px;line-height:20px;padding:0;border:0;width:50px;field-sizing:\
		 content;min-height:20px;max-height:60px}",
	);
	let body = d.body();
	let area = el(&mut d, body, Tag::Textarea, "");
	d.flush();
	assert_eq!(d.node(area).layout.height, 20.0, "empty: one line, the min height");
	// Each 4-letter word fits the 50px content box alone, two do not.
	d.set_input_value(area, "aaaa bbbb");
	d.flush();
	assert_eq!(d.node(area).layout.height, 40.0, "two wrapped lines");
	d.set_input_value(area, "aaaa bbbb cccc");
	d.flush();
	assert_eq!(d.node(area).layout.height, 60.0, "three lines reach the max");
	d.set_input_value(area, "aaaa bbbb cccc dddd eeee");
	d.flush();
	assert_eq!(d.node(area).layout.height, 60.0, "the max height holds");
	assert_eq!(d.max_scroll(area), Vec2::new(0.0, 40.0), "the rest scrolls");
	d.set_input_value(area, "x");
	d.flush();
	assert_eq!(d.node(area).layout.height, 20.0, "it shrinks back with its text");

	d.style(area).text(P::FieldSizing, "fixed");
	d.flush();
	assert_eq!(d.node(area).layout.height, 40.0, "fixed: two rows whatever the text");
}

/// A content-sized composer whose draft is set before its first layout
/// counts its lines at the width the row gives it, not at a default width:
/// one line of text, one line tall (`AuditApps` P0-2).
#[test]
fn field_sizing_content_counts_a_preset_draft_at_the_laid_out_width() {
	let mut d = doc(
		".bar{display:flex;align-items:center;width:600px;height:58px}textarea{flex:1;min-width:0;\
		 font-size:15px;line-height:20px;padding:0;border:0;field-sizing:content;max-height:160px}",
	);
	let body = d.body();
	let bar = el(&mut d, body, Tag::Div, "bar");
	let area = el(&mut d, bar, Tag::Textarea, "");
	// Wider than a 150px default field, narrower than the bar.
	d.set_input_value(area, "Summarize the open review threads for me please");
	d.flush();
	let r = rect(&d, area);
	assert_eq!(r.w, 600.0, "the field takes the row");
	assert_eq!(r.h, 20.0, "one line at its own width");
	assert_eq!(r.y, 19.0, "centered in the 58px bar");
	let para = &d
		.node(area)
		.layout
		.inline
		.as_ref()
		.expect("a paragraph")
		.paragraph;
	assert_eq!(para.lines.len(), 1);
}

#[test]
fn field_sizing_content_fits_an_input_to_its_text() {
	let mut d = doc("input{font-size:15px;padding:0;border:0;field-sizing:content;min-width:8px}");
	let body = d.body();
	let input = el(&mut d, body, Tag::Input, "");
	d.flush();
	assert_eq!(d.node(input).layout.width, 8.0, "empty: the min width");
	d.set_input_value(input, "ab");
	d.flush();
	let short = d.node(input).layout.width;
	d.set_input_value(input, "abcdefgh");
	d.flush();
	let long = d.node(input).layout.width;
	assert!(short > 8.0 && long > short * 2.0, "{short} {long}");
	let text = d
		.node(input)
		.layout
		.inline
		.as_ref()
		.unwrap()
		.paragraph
		.width;
	assert!((long - (text + 1.0)).abs() < 1.0 / 32.0, "the text and the caret: {long} {text}");
	d.set_input_value(input, "");
	d.set_attr(input, "placeholder", "Search files");
	d.flush();
	assert!(d.node(input).layout.width > short, "the placeholder sizes an empty field");

	d.style(input).text(P::FieldSizing, "fixed");
	d.flush();
	assert_eq!(d.node(input).layout.width, 150.0, "fixed: the default width");
}

#[test]
fn textarea_under_white_space_pre_keeps_lines_whole_and_scrolls_sideways() {
	let mut d = doc(
		"textarea{font-size:15px;line-height:20px;padding:0;border:0;width:50px;height:20px;\
		 white-space:pre}",
	);
	let body = d.body();
	let area = el(&mut d, body, Tag::Textarea, "");
	d.set_input_value(area, "aaaa bbbb cccc");
	d.flush();
	let para = &d
		.node(area)
		.layout
		.inline
		.as_ref()
		.expect("textarea paragraph")
		.paragraph;
	assert_eq!(para.lines.len(), 1, "the line runs past the 50px box");
	let Vec2 { x, y } = d.max_scroll(area);
	assert!(x > 0.0, "the overflow scrolls sideways");
	assert_eq!(y, 0.0, "nothing wraps below the one line");

	d.set_input_value(area, "aaaa\nbb");
	d.flush();
	let para = &d.node(area).layout.inline.as_ref().unwrap().paragraph;
	assert_eq!(para.lines.len(), 2, "a line break still breaks");
}

#[test]
fn scrolled_offsets_ignore_transforms_and_count_each_parent_scroll_once() {
	let mut d = doc(
		".outer{height:100px;overflow:auto}.inner{height:300px;overflow:auto}
		 .content{height:1000px}.scaled{transform:scale(.25)}",
	);
	let body = d.body();
	let outer = el(&mut d, body, Tag::Div, "outer");
	let inner = el(&mut d, outer, Tag::Div, "inner");
	let content = el(&mut d, inner, Tag::Div, "content");
	d.flush();
	d.set_scroll(outer, 0.0, 40.0);
	d.set_scroll(inner, 0.0, 90.0);
	let offset = d.offset_in(content, outer);
	assert_eq!(d.scrolled_offset_in(content, outer), offset - gfx::Vec2::new(0.0, 130.0));
	assert_eq!(
		d.scrolled_offset_in(content, outer).y + d.node(outer).scroll.y,
		offset.y - 90.0,
		"ancestor-content coordinates subtract only intermediate scrolling"
	);
	d.add_class(body, "scaled");
	d.flush();
	assert_eq!(d.scrolled_offset_in(content, outer), offset - gfx::Vec2::new(0.0, 130.0));
	assert_eq!(d.scrolled_offset_in(inner, inner), gfx::Vec2::ZERO);
}

#[test]
fn scroll_offsets_clamp_when_the_overflow_goes() {
	let mut d = doc(
		".s{width:100px;height:50px;overflow-y:auto;overflow-x:hidden}.wide{width:300px;height:\
		 200px}",
	);
	let body = d.body();
	let scroller = el(&mut d, body, Tag::Div, "s");
	let content = el(&mut d, scroller, Tag::Div, "wide");
	d.flush();
	d.set_scroll(scroller, 40.0, 100.0);
	// The content narrows to fit: no horizontal overflow remains to scroll.
	d.style(content).set(P::Width, 80.0);
	d.flush();
	assert_eq!(d.node(scroller).scroll, Vec2::new(0.0, 100.0), "only the vanished overflow resets");
	d.style(content).set(P::Height, 70.0);
	d.flush();
	assert_eq!(
		d.node(scroller).scroll,
		Vec2::new(0.0, 20.0),
		"a shorter content clamps to its new end"
	);
}

#[test]
fn auto_margins_center_with_max_width() {
	let mut d = doc(".doc{max-width:400px;margin:0 auto;height:10px}");
	let body = d.body();
	let doc_el = el(&mut d, body, Tag::Div, "doc");
	d.flush();
	assert_eq!(rect(&d, doc_el), gfx::Rect::new(200.0, 0.0, 400.0, 10.0));
	d.set_viewport(300.0, 600.0, 1.0);
	d.flush();
	assert_eq!(rect(&d, doc_el), gfx::Rect::new(0.0, 0.0, 300.0, 10.0));
}

#[test]
fn button_content_is_centered_vertically() {
	let mut d = doc(
		"button{height:26px;padding:0 12px;border:0;font-size:13px;line-height:16px}.f{display:flex}",
	);
	let body = d.body();
	let block = el(&mut d, body, Tag::Button, "");
	d.append_text(block, "Canvas");
	let flex = el(&mut d, body, Tag::Button, "f");
	d.append_text(flex, "Review");
	d.flush();
	assert_eq!(d.box_size(block).h, 26.0);
	let ifc = d.node(block).layout.inline.as_ref().expect("button label");
	assert_eq!(ifc.paragraph.height, 16.0);
	assert_eq!(ifc.origin[1], 5.0, "(26 - 16) / 2");
	let flex_ifc = &d.node(flex).layout.anonymous[0];
	assert_eq!(flex_ifc.origin[1], 0.0, "flex buttons keep their own alignment");
}

/// An end-aligned flex item (a chat bubble) holding a `max-width: 100%`
/// image fits its container: the image's min-content contribution is zero,
/// so the item's fit-content width gives way. A fixed-width image without
/// a percentage max-width is not compressible and still widens the item.
#[test]
fn percent_max_width_image_lets_a_fit_content_item_shrink() {
	let mut d = doc(
		".col{display:flex;flex-direction:column;align-items:flex-end;width:200px}
		 .bubble{padding:0 10px}
		 .bubble img{display:block;max-width:100%}
		 .bubble img.fixed{width:300px;max-width:none}",
	);
	let body = d.body();
	let col = el(&mut d, body, Tag::Div, "col");
	let fluid = el(&mut d, col, Tag::Div, "bubble");
	let img = el(&mut d, fluid, Tag::Img, "");
	d.set_intrinsic(img, Some(gfx::Size::new(400.0, 100.0)));
	let rigid = el(&mut d, col, Tag::Div, "bubble");
	let fixed = el(&mut d, rigid, Tag::Img, "fixed");
	d.set_intrinsic(fixed, Some(gfx::Size::new(400.0, 100.0)));
	d.flush();
	assert_eq!(rect(&d, fluid), gfx::Rect::new(0.0, 0.0, 200.0, 45.0));
	assert_eq!(d.box_size(img), Size::new(180.0, 45.0));
	assert_eq!(d.box_size(rigid).w, 320.0);
}

#[test]
fn replaced_height_follows_ratio_under_max_width() {
	let mut d =
		doc(".fig{width:600px}.fig svg{display:block;max-width:100%;height:auto}.w{width:100px}");
	let body = d.body();
	let fig = el(&mut d, body, Tag::Div, "fig");
	let svg = el(&mut d, fig, Tag::Svg, "");
	d.set_intrinsic(svg, Some(gfx::Size::new(726.17, 241.45)));
	let fixed = el(&mut d, fig, Tag::Svg, "w");
	d.set_intrinsic(fixed, Some(gfx::Size::new(200.0, 50.0)));
	d.flush();
	let Size { w, h } = d.box_size(svg);
	assert_eq!(w, 600.0);
	assert!((h - 600.0 * 241.45 / 726.17).abs() < 0.02, "{h}");
	assert_eq!(d.box_size(fixed), Size::new(100.0, 25.0), "auto height follows a CSS width");
}

#[test]
fn disc_marker_is_a_blink_symbol() {
	let mut d = doc("ul{padding-left:22px;font-size:15.5px}li{padding-left:3px}");
	let body = d.body();
	let ul = el(&mut d, body, Tag::Ul, "");
	let li = el(&mut d, ul, Tag::Li, "");
	d.append_text(li, "item");
	d.flush();
	let marker = d.children(li)[0];
	let style = crate::style::text_style(&d.node(marker).style.computed);
	let ascent = d.fonts.metrics(&style).ascent as i32;
	let l = &d.node(marker).layout;
	let symbol = l.symbol.expect("disc marker is a symbol");
	assert_eq!(symbol.shape, super::SymbolShape::Disc);
	assert!(l.inline.is_none());
	let bullet = (ascent * 2 / 3 + 1) / 2;
	assert_eq!(symbol.rect.w, bullet as f32);
	assert_eq!(l.x, -((ascent * 2 / 3 + 8) as f32), "offset + 7 + 1 left of the padding box");
	let ifc = d.node(li).layout.inline.as_ref().unwrap();
	let baseline = ifc.origin[1] + ifc.paragraph.lines[0].baseline;
	assert_eq!(l.y, baseline - ascent as f32);
}

#[test]
fn marker_takes_a_line_in_an_item_without_line_boxes() {
	// Chrome's numbers for the same page: an item no line box carries the
	// marker on holds the marker's line, so `1.` never lies over what follows.
	let mut d = doc(
		"ol{margin:0 0 11px;padding-left:22px;font-size:15px;line-height:22px}li{margin:0 0 \
		 4px}.t{display:block}.d{height:10px}.o{overflow:hidden}.pad{padding:5px 0 3px}.q{margin:0 \
		 0 10px;height:30px}",
	);
	let body = d.body();
	let ol = el(&mut d, body, Tag::Ol, "");
	let bare = el(&mut d, ol, Tag::Li, "");
	let wrapped = el(&mut d, ol, Tag::Li, "");
	el(&mut d, wrapped, Tag::Span, "t");
	let short = el(&mut d, ol, Tag::Li, "");
	el(&mut d, short, Tag::Div, "d");
	let scroll = el(&mut d, ol, Tag::Li, "");
	el(&mut d, scroll, Tag::Div, "o");
	let pad = el(&mut d, ol, Tag::Li, "pad");
	let q = el(&mut d, body, Tag::Div, "q");
	d.flush();
	let span = |n| {
		let gfx::Rect { y, h, .. } = rect(&d, n);
		[y, h]
	};
	assert_eq!(span(bare), [0.0, 22.0], "an empty item");
	assert_eq!(span(wrapped), [26.0, 22.0], "an empty block inside");
	assert_eq!(span(short), [52.0, 22.0], "a block shorter than the line");
	assert_eq!(span(scroll), [78.0, 22.0], "an empty scroll container has no line either");
	assert_eq!(span(pad), [104.0, 30.0], "between its padding");
	assert_eq!(span(q), [145.0, 30.0]);
	let marker = d.children(bare)[0];
	assert_eq!(d.node(marker).layout.y, 0.0, "on the content box's top");
}

#[test]
fn an_oversized_marker_pushes_its_items_text_down() {
	// Chrome moves the content down rather than let the marker stick out
	// above the item, into the one before.
	let mut d = doc(
		"ol{padding-left:40px;font-size:15px;line-height:22px}li::marker{font-size:40px;line-height:\
		 normal}",
	);
	let body = d.body();
	let ol = el(&mut d, body, Tag::Ol, "");
	let li = el(&mut d, ol, Tag::Li, "");
	d.append_text(li, "x");
	d.flush();
	let marker = &d.node(d.children(li)[0]).layout;
	assert_eq!(marker.y, 0.0, "the marker starts at the content box's top");
	let own = marker.inline.as_ref().unwrap().paragraph.lines[0].baseline;
	let ifc = d.node(li).layout.inline.as_ref().unwrap();
	let text = ifc.origin[1] + ifc.paragraph.lines[0].baseline;
	assert!((marker.y + own - text).abs() < 0.5, "on the text's baseline: {own} vs {text}");
	assert!(rect(&d, li).h > 22.0, "the item holds the pushed line");
}

#[test]
fn an_empty_scroll_container_lends_its_block_no_baseline() {
	// Chrome: `a`'s baseline is its `x` line under the empty box, not the box's
	// bottom edge, so `b` lines up with `x`.
	let mut d = doc(
		".f{display:flex;align-items:baseline;font-size:15px;line-height:22px}.o{overflow:hidden;\
		 height:30px}",
	);
	let body = d.body();
	let f = el(&mut d, body, Tag::Div, "f");
	let a = el(&mut d, f, Tag::Div, "");
	el(&mut d, a, Tag::Div, "o");
	let x = el(&mut d, a, Tag::Div, "");
	d.append_text(x, "x");
	let b = el(&mut d, f, Tag::Div, "");
	d.append_text(b, "y");
	d.flush();
	assert_eq!(rect(&d, b).y, 30.0);
}

#[test]
fn atomic_inline_boxes_align_on_their_baselines() {
	let mut d = doc(
		".p{font-size:14px;line-height:20px}.k{display:inline-flex;align-items:center;height:20px;\
		 padding:0 4px;font-size:11px}.b{display:inline-block;height:12px;width:12px;overflow:\
		 hidden}",
	);
	let body = d.body();
	let p = el(&mut d, body, Tag::Div, "p");
	d.append_text(p, "Press ");
	let kbd = el(&mut d, p, Tag::Span, "k");
	d.append_text(kbd, "K");
	d.append_text(p, " now ");
	let clip = el(&mut d, p, Tag::Span, "b");
	d.append_text(clip, "x");
	d.flush();
	let ifc = d.node(p).layout.inline.as_ref().expect("p is an IFC root");
	let baseline = ifc.origin[1] + ifc.paragraph.lines[0].baseline;
	let k = &d.node(kbd).layout;
	let inner = &k.anonymous[0];
	let kbd_baseline = k.y + inner.origin[1] + inner.paragraph.lines[0].baseline;
	assert!(
		(kbd_baseline - baseline).abs() < 0.02,
		"inline-flex sits on its text baseline: {kbd_baseline} vs {baseline}"
	);
	let c = &d.node(clip).layout;
	assert!(
		(c.y + c.height - baseline).abs() < 0.02,
		"overflow:hidden inline-block sits on its bottom edge"
	);
}

#[test]
fn scroll_height_counts_block_end_margins_and_empty_boxes() {
	let mut d =
		doc(".s{height:100px;overflow-y:auto;padding:4px 0 78px}.t{height:200px;margin:10px 0}");
	let body = d.body();
	let s = el(&mut d, body, Tag::Div, "s");
	let flow = el(&mut d, s, Tag::Div, "");
	el(&mut d, flow, Tag::Div, "t");
	d.flush();
	// 4 padding + 10 margin + 200 + 10 collapsed end margin + 78 padding.
	assert_eq!(d.scroll_size(s).h, 302.0);
	el(&mut d, s, Tag::Div, "");
	d.flush();
	assert_eq!(d.scroll_size(s).h, 302.0, "an empty trailing box sits after the collapsed margin");
}

#[test]
fn fr_accordion_groups_do_not_shrink_in_scrolling_column() {
	let mut d = doc(
		".side{display:flex;flex-direction:column;gap:14px;overflow:auto;height:200px}.\
		 group{display:flex;flex-direction:column}.head{height:28px}.items{display:grid;\
		 grid-template-rows:1fr}.items>div{overflow:hidden;display:flex;flex-direction:column;gap:\
		 1px}.row{height:32px;flex:none}",
	);
	let body = d.body();
	let side = el(&mut d, body, Tag::Div, "side");
	let mut groups = Vec::new();
	for _ in 0..3 {
		let group = el(&mut d, side, Tag::Div, "group");
		let head = el(&mut d, group, Tag::Div, "head");
		let items = el(&mut d, group, Tag::Div, "items");
		let inner = el(&mut d, items, Tag::Div, "");
		for _ in 0..4 {
			el(&mut d, inner, Tag::Div, "row");
		}
		groups.push((group, head));
	}
	d.flush();
	for (i, &(group, head)) in groups.iter().enumerate() {
		assert_eq!(d.box_size(head).h, 28.0);
		assert_eq!(d.box_size(group).h, 159.0, "28 + 4×32 + 3×1");
		assert_eq!(d.node(group).layout.y, i as f32 * (159.0 + 14.0));
	}
	assert_eq!(d.scroll_size(side).h, 3.0 * 159.0 + 2.0 * 14.0);
}

#[test]
fn stretched_item_is_never_narrower_than_its_padding() {
	let mut d = doc(
		".g{display:grid;grid-template-columns:minmax(0,1fr) \
		 0px;width:300px}.src{display:flex;flex-direction:column;min-width:0;overflow:hidden;margin:\
		 0 10px 10px 0}.head{display:flex;align-items:center;height:38px;padding:0 \
		 16px;flex:none;white-space:nowrap}.src pre{flex:1;margin:0;overflow:auto}",
	);
	let body = d.body();
	let g = el(&mut d, body, Tag::Div, "g");
	el(&mut d, g, Tag::Div, "");
	let src = el(&mut d, g, Tag::Div, "src");
	let head = el(&mut d, src, Tag::Div, "head");
	let name = el(&mut d, head, Tag::Span, "");
	d.append_text(name, "diagram-source.mmd");
	let pre = el(&mut d, src, Tag::Pre, "");
	d.append_text(pre, "flowchart LR\n  a --> b");
	d.flush();
	assert_eq!(d.box_size(src).w, 0.0);
	assert_eq!(d.box_size(head), Size::new(32.0, 38.0), "content box floors at 0");
}

#[test]
fn absolute_without_positioned_ancestor_uses_initial_containing_block() {
	let mut d = doc(
		".w{margin:30px}.cv{position:absolute;inset:0}.half{position:absolute;left:10px;top:20px;\
		 width:50%;height:25%}",
	);
	let body = d.body();
	let w = el(&mut d, body, Tag::Div, "w");
	let cv = el(&mut d, w, Tag::Div, "cv");
	let half = el(&mut d, body, Tag::Div, "half");
	d.flush();
	assert_eq!(d.box_size(body).h, 0.0, "body has auto height and no in-flow content");
	for (node, expected) in [(cv, [0.0, 0.0, 800.0, 600.0]), (half, [10.0, 20.0, 400.0, 150.0])] {
		assert_eq!(super::layout_parent(&d, node), Some(d.root()));
		let l = &d.node(node).layout;
		assert_eq!([l.x, l.y, l.width, l.height], expected);
	}
}

#[test]
fn absolute_max_content_width_ignores_insets_but_not_max_width() {
	// Kit's toast: `left:50%` centered by a transform; shrink-to-fit would
	// leave it half the viewport.
	let mut d = doc(
		".t{position:fixed;left:50%;bottom:0;width:max-content;display:flex}.cap{max-width:700px}.\
		 c{flex:none;width:500px;height:10px}",
	);
	let body = d.body();
	let one = el(&mut d, body, Tag::Div, "t");
	el(&mut d, one, Tag::Div, "c");
	let two = el(&mut d, body, Tag::Div, "t cap");
	el(&mut d, two, Tag::Div, "c");
	el(&mut d, two, Tag::Div, "c");
	d.flush();
	assert_eq!(d.box_size(one), Size::new(500.0, 10.0));
	assert_eq!(d.box_size(two), Size::new(700.0, 10.0));
}

#[test]
fn absolute_inside_a_static_wrapper_uses_the_nearest_positioned_ancestor() {
	// An edge tab bar: the `+` sits in a padded flex wrapper of a fixed bar.
	let mut d = doc(
		".bar{position:fixed;top:0;left:0;right:0;height:40px;border:2px solid \
		 red}.in{display:flex;margin:5px;padding:0 \
		 84px}.add{position:absolute;top:6px;right:8px;width:28px;height:28px}",
	);
	let body = d.body();
	let bar = el(&mut d, body, Tag::Div, "bar");
	let inner = el(&mut d, bar, Tag::Div, "in");
	let add = el(&mut d, inner, Tag::Div, "add");
	d.flush();
	assert_eq!(super::layout_parent(&d, add), Some(bar));
	let l = &d.node(add).layout;
	// The bar's padding box: 796px wide from its 2px border, not the wrapper.
	assert_eq!([l.x, l.y, l.width, l.height], [762.0, 8.0, 28.0, 28.0]);
	assert_eq!(rect(&d, add), gfx::Rect::new(762.0, 8.0, 28.0, 28.0));
}

#[test]
fn centered_anonymous_grid_item_aligns_text_in_its_own_width() {
	// A `kbd` keycap: bare text in an `inline-grid` with `place-items: center`,
	// inheriting `text-align: center` from a button.
	let mut d = doc(
		".b{text-align:center}.k{display:inline-grid;place-items:center;min-width:40px;height:20px;\
		 border:1px solid;font:12px sans-serif}",
	);
	let body = d.body();
	let b = el(&mut d, body, Tag::Div, "b");
	let k = el(&mut d, b, Tag::Kbd, "k");
	d.append_text(k, "A");
	d.flush();
	let text = d.node(k).children[0];
	let k = rect(&d, k);
	let r = d.rect(text).raw();
	let center = r.center().x;
	assert!((center - k.center().x).abs() < 0.1, "text centered: {r:?} in {k:?}");
}

/// `text-fit: shrink` with words kept whole (`overflow-wrap: normal`) sets
/// a word too wide for its box smaller until it fits, and the box's lines
/// shorter with it; the property inherits; `none` leaves the word
/// overflowing.
#[test]
fn text_fit_shrinks_a_word_into_its_box() {
	let mut d = doc(concat!(
		".t{width:60px;font:10px/1.5 monospace;overflow-wrap:normal}",
		".fit{text-fit:shrink}",
	));
	let body = d.body();
	let word = "Supercalifragilistic";
	let plain = el(&mut d, body, Tag::Div, "t");
	d.append_text(plain, word);
	let outer = el(&mut d, body, Tag::Div, "fit");
	let fitted = el(&mut d, outer, Tag::Div, "t");
	d.append_text(fitted, word);
	d.flush();
	let line = |d: &Document, node| {
		d.node(node)
			.layout
			.inline
			.as_ref()
			.expect("IFC root")
			.paragraph
			.lines[0]
			.clone()
	};
	let (plain_line, fitted_line) = (line(&d, plain), line(&d, fitted));
	assert!(plain_line.width > 60.0, "the word overflows: {}", plain_line.width);
	assert!((fitted_line.width - 60.0).abs() < 0.01, "it fits: {}", fitted_line.width);
	assert!(fitted_line.runs[0].size < 10.0, "set smaller: {}", fitted_line.runs[0].size);
	assert!(d.box_size(fitted).h < d.box_size(plain).h, "its line is shorter");
}

#[test]
fn line_clamp_keeps_n_lines_and_ends_the_last_with_an_ellipsis() {
	let mut d = doc(concat!(
		".t{width:120px;font:14px/20px sans-serif;overflow:hidden}",
		".wk{display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2}",
		".std{line-clamp:2}",
	));
	let body = d.body();
	let long = "a title long enough to need well over two lines at this narrow width";
	let wk = el(&mut d, body, Tag::Div, "t wk");
	d.append_text(wk, long);
	let std = el(&mut d, body, Tag::Div, "t std");
	d.append_text(std, long);
	let short = el(&mut d, body, Tag::Div, "t wk");
	d.append_text(short, "short");
	d.flush();
	for node in [wk, std] {
		assert_eq!(d.box_size(node).h, 40.0, "the box ends after the second line");
		let lines = &d
			.node(node)
			.layout
			.inline
			.as_ref()
			.expect("IFC root")
			.paragraph
			.lines;
		assert_eq!(lines.len(), 2);
		let last = lines[1].runs.last().expect("runs");
		assert!(last.text_range.is_empty() && !last.glyphs.is_empty(), "ends in …: {last:?}");
		assert!(lines[1].width <= 120.01, "the ellipsis fits the line: {}", lines[1].width);
	}
	let lines = &d
		.node(short)
		.layout
		.inline
		.as_ref()
		.expect("IFC root")
		.paragraph
		.lines;
	assert_eq!(lines.len(), 1);
	assert!(lines[0].runs.iter().all(|r| !r.text_range.is_empty()), "nothing cut, no ellipsis");
}

#[test]
fn line_relative_vertical_align_uses_the_line_box_edges() {
	// Console's effort glyph: an `overflow: hidden` inline-block (baseline at
	// its bottom edge) as tall as the line, aligned `bottom`.
	let mut d = doc(concat!(
		".p{font:14px/20px sans-serif}",
		".b{display:inline-block;width:8px;height:20px;overflow:hidden;vertical-align:bottom}",
		".t{display:inline-block;width:8px;height:30px;vertical-align:top}",
	));
	let body = d.body();
	let plain = el(&mut d, body, Tag::Div, "p");
	d.append_text(plain, "x");
	let bottom = el(&mut d, body, Tag::Div, "p");
	d.append_text(bottom, "x");
	let b = el(&mut d, bottom, Tag::Span, "b");
	let top = el(&mut d, body, Tag::Div, "p");
	d.append_text(top, "x");
	let t = el(&mut d, top, Tag::Span, "t");
	d.flush();
	let baseline = |d: &Document, n: NodeId| {
		d.node(n)
			.layout
			.inline
			.as_ref()
			.expect("IFC root")
			.paragraph
			.lines[0]
			.baseline
	};
	assert_eq!(d.box_size(bottom).h, 20.0, "a line-high bottom box leaves the line alone");
	assert_eq!(rect(&d, b).y, rect(&d, bottom).y, "its bottom on the line bottom");
	assert_eq!(baseline(&d, bottom), baseline(&d, plain));
	assert_eq!(d.box_size(top).h, 30.0, "a taller top box grows the line below");
	assert_eq!(rect(&d, t).y, rect(&d, top).y, "its top on the line top");
	assert_eq!(baseline(&d, top), baseline(&d, plain), "the text keeps its baseline");
}

#[test]
fn sticky_insets_do_not_offset_layout() {
	let mut d = doc(".s{position:sticky;top:30px;left:5px;height:10px}");
	let body = d.body();
	let s = el(&mut d, body, Tag::Div, "s");
	d.flush();
	assert_eq!(
		rect(&d, s).origin(),
		gfx::Vec2::new(0.0, 0.0),
		"sticky is not relatively positioned"
	);
}

#[test]
fn identical_rebuilt_text_publishes_its_new_nodes() {
	// A view redrawing a block with the same text under new nodes shapes an
	// equal paragraph; the published spans must still name the live nodes
	// (hit testing and painting index the document with them).
	let mut d = doc("");
	let body = d.body();
	let p = el(&mut d, body, Tag::Div, "");
	let span = el(&mut d, p, Tag::Span, "");
	let old = d.append_text(span, "2% of 1M");
	d.flush();
	d.remove(old);
	let new = d.append_text(span, "2% of 1M");
	d.flush();
	assert!(!d.contains(old));
	let spans = &d.node(p).layout.inline.as_ref().expect("IFC root").spans;
	assert!(spans.contains(&new), "{spans:?}");
	assert!(spans.iter().all(|&s| d.contains(s)), "{spans:?}");
}

#[test]
fn surviving_run_does_not_inherit_a_removed_runs_layout() {
	// Two runs around an empty block; removing the first moves the second
	// into its index and origin.
	let mut d = doc(".z{height:0}");
	let body = d.body();
	let o = el(&mut d, body, Tag::Div, "");
	let first = d.append_text(o, "one");
	el(&mut d, o, Tag::Div, "z");
	let second = d.append_text(o, "two");
	d.flush();
	d.remove(first);
	d.flush();
	let ifcs = &d.node(o).layout.anonymous;
	assert_eq!(ifcs.len(), 1);
	assert!(ifcs[0].spans.contains(&second), "{:?}", ifcs[0].spans);
	assert!(ifcs[0].spans.iter().all(|&s| d.contains(s)), "{:?}", ifcs[0].spans);
}

/// A chat pane laid out: a transcript of `messages` messages above a
/// composer. Returns the document and the composer's text flow.
fn chat(messages: usize) -> (Document, NodeId) {
	let mut d = doc(concat!(
		".pane{display:flex;flex-direction:column;height:600px;font:14px/20px sans-serif}",
		".log{flex:1;min-height:0;overflow:hidden}",
		".msg{padding:4px 8px;margin-bottom:6px}.who{font-weight:700}",
		".dock{flex:none;padding:8px}.caret{display:inline-block;width:2px;height:16px}",
	));
	let body = d.body();
	let pane = el(&mut d, body, Tag::Div, "pane");
	let log = el(&mut d, pane, Tag::Div, "log");
	for i in 0..messages {
		let msg = el(&mut d, log, Tag::Div, "msg");
		let who = el(&mut d, msg, Tag::Span, "who");
		d.append_text(who, "app");
		d.append_text(msg, &format!(" says message {i}, long enough to wrap in this pane"));
	}
	let dock = el(&mut d, pane, Tag::Div, "dock");
	let flow = el(&mut d, dock, Tag::Div, "flow");
	type_into(&mut d, flow, "hel");
	d.flush();
	(d, flow)
}

/// Redraws the composer's text flow with `text` and a caret after it, as a
/// surface editor does on each keystroke.
fn type_into(d: &mut Document, flow: NodeId, text: &str) {
	#[derive(Clone, Copy, PartialEq, Eq, Hash)]
	struct Slot(u64, u8);
	struct Gen(u64);
	let generation = if let Some(g) = d.state_mut::<Gen>(flow) {
		g.0 = g.0.wrapping_add(1);
		g.0
	} else {
		d.set_state(flow, Gen(1));
		1
	};
	d.reconcile_children(
		flow,
		[(flow, Slot(generation, 0), 0u8), (flow, Slot(generation, 1), 1u8)],
		|doc, parent, _, &slot| {
			if slot == 0 {
				let run = el(doc, parent, Tag::Span, "run");
				doc.append_text(run, text);
				run
			} else {
				el(doc, parent, Tag::Span, "caret")
			}
		},
		|_, _, _, _| {},
	);
}

#[test]
fn a_keystroke_restyles_and_lays_out_only_the_composer_path() {
	let keystroke = |messages: usize| {
		let (mut d, flow) = chat(messages);
		let _ = std::mem::take(&mut d.flush_times);
		type_into(&mut d, flow, "hell");
		d.flush();
		let t = std::mem::take(&mut d.flush_times);
		(t.restyled, t.laid_out, t.emitted)
	};
	let short = keystroke(2);
	let long = keystroke(400);
	assert_eq!(short, long, "(restyled, laid out, emitted) grew with the transcript");
	assert!(long.2 < 20, "a keystroke wrote {} boxes", long.2);
}

#[test]
fn a_growing_block_moves_a_clean_sibling_with_its_contents() {
	let mut d = doc(".b{width:200px;font:14px/20px sans-serif}.in{margin-left:10px;height:30px}");
	let body = d.body();
	let first = el(&mut d, body, Tag::Div, "b");
	let text = d.append_text(first, "one line");
	let second = el(&mut d, body, Tag::Div, "b");
	let inner = el(&mut d, second, Tag::Div, "in");
	d.flush();
	assert_eq!(rect(&d, inner), gfx::Rect::new(10.0, 20.0, 190.0, 30.0));
	d.set_text(text, "a first block that now wraps onto more lines at this narrow width");
	d.flush();
	let grown = d.box_size(first).h;
	assert!(grown >= 40.0, "the first block wraps: {grown}");
	assert_eq!(rect(&d, second).y, grown, "the sibling moves down");
	assert_eq!(
		rect(&d, inner),
		gfx::Rect::new(10.0, grown, 190.0, 30.0),
		"its contents move with it"
	);
}

#[test]
fn a_subtree_shown_again_gets_its_boxes_back() {
	let mut d = doc(".hide{display:none}.c{padding:5px}.g{height:10px}");
	let body = d.body();
	let p = el(&mut d, body, Tag::Div, "");
	let c = el(&mut d, p, Tag::Div, "c");
	let g = el(&mut d, c, Tag::Div, "g");
	d.flush();
	d.add_class(p, "hide");
	d.flush();
	assert!(!d.node(g).layout.has_box);
	d.remove_class(p, "hide");
	d.flush();
	assert!(d.node(c).layout.has_box && d.node(g).layout.has_box, "boxes are back");
	assert_eq!(rect(&d, g), gfx::Rect::new(5.0, 5.0, 790.0, 10.0));
}

#[test]
fn a_fixed_box_in_a_clean_subtree_follows_the_viewport() {
	let mut d =
		doc(".side{width:100px}.fix{position:fixed;right:0;bottom:0;width:10px;height:10px}");
	let body = d.body();
	let side = el(&mut d, body, Tag::Div, "side");
	let fix = el(&mut d, side, Tag::Div, "fix");
	d.flush();
	let at = |d: &Document| [d.node(fix).layout.x, d.node(fix).layout.y];
	assert_eq!(at(&d), [790.0, 590.0]);
	d.set_viewport(400.0, 300.0, 1.0);
	d.flush();
	assert_eq!(at(&d), [390.0, 290.0], "placed against the new viewport");
}

/// Every node's published geometry in tree order.
fn geometry(d: &Document) -> Vec<String> {
	let mut out = Vec::new();
	let mut stack = vec![d.root()];
	while let Some(n) = stack.pop() {
		let l = &d.node(n).layout;
		let ifcs: Vec<_> = l
			.inline
			.as_deref()
			.into_iter()
			.chain(&l.anonymous)
			.map(|i| format!("{:?} {:?} {:?}", i.origin, i.spans, i.paragraph))
			.collect();
		out.push(format!(
			"{n:?} {:?} {:?} {:?} {:?} {:?} {ifcs:?}",
			[l.x, l.y, l.width, l.height],
			[l.scroll_width, l.scroll_height],
			(l.border, l.padding),
			(l.has_box, super::layout_parent(d, n)),
			l.symbol,
		));
		stack.extend(d.children(n).iter().rev());
	}
	out
}

/// Builds a document with `build`, lays it out, applies `change` and lays
/// it out again; asserts every node's geometry matches a document built,
/// changed and laid out once. Returns the updated document, `build`'s nodes
/// and the elements the change laid out.
fn relayout(
	css: &str,
	build: impl Fn(&mut Document) -> Vec<NodeId>,
	change: impl Fn(&mut Document, &[NodeId]),
) -> (Document, Vec<NodeId>, Vec<NodeId>) {
	let mut fresh = doc(css);
	let nodes = build(&mut fresh);
	change(&mut fresh, &nodes);
	fresh.flush();
	let mut d = doc(css);
	let nodes = build(&mut d);
	d.flush();
	change(&mut d, &nodes);
	let _ = std::mem::take(&mut d.flush_times);
	d.work_trace = Some(crate::WorkTrace::default());
	d.flush();
	let laid_out = d.work_trace.take().expect("trace").laid_out;
	assert_eq!(geometry(&d), geometry(&fresh), "incremental layout differs from a fresh one");
	(d, nodes, laid_out)
}

/// A virtualized list like Kit's `RowPool` in a side panel: `.side`
/// (absolute, fixed width) › scroller › spacer › plane (absolute, zero
/// height) › `rows` absolutely positioned 24 px slots, each an icon and a
/// label. Returns `[side, scroller, spacer, plane, row…, label text…]`.
const POOL_CSS: &str = concat!(
	".stage{position:relative;height:400px;font:14px/20px sans-serif}",
	".side{position:absolute;top:0;bottom:0;left:0;width:40%;display:flex;flex-direction:column}",
	".head{height:30px;flex:none}",
	".scroller{flex:1;min-height:0;overflow-y:auto;position:relative}",
	".pool{position:relative;height:2400px}",
	".plane{position:absolute;left:0;right:0;top:0;height:0}",
	".row{position:absolute;left:0;width:100%;height:24px;display:flex;gap:4px;white-space:nowrap}",
	".ic{width:14px;height:14px;flex:none}.lbl{flex:1;min-width:0}",
);

fn pool(d: &mut Document, rows: usize) -> Vec<NodeId> {
	let body = d.body();
	let stage = el(d, body, Tag::Div, "stage");
	let side = el(d, stage, Tag::Div, "side");
	el(d, side, Tag::Div, "head");
	let scroller = el(d, side, Tag::Div, "scroller");
	let spacer = el(d, scroller, Tag::Div, "pool");
	let plane = el(d, spacer, Tag::Div, "plane");
	let mut slots = Vec::new();
	let mut texts = Vec::new();
	for i in 0..rows {
		let row = el(d, plane, Tag::Div, "row");
		set_top(d, row, i as f32 * 24.0);
		el(d, row, Tag::Span, "ic");
		let lbl = el(d, row, Tag::Span, "lbl");
		texts.push(d.append_text(lbl, &format!("row {i}")));
		slots.push(row);
	}
	let mut nodes = vec![side, scroller, spacer, plane];
	nodes.extend(slots);
	nodes.extend(texts);
	nodes
}

fn set_top(d: &mut Document, node: NodeId, top: f32) {
	d.style(node).set(P::Top, top);
}

#[test]
fn a_change_in_a_hidden_subtree_is_laid_out_when_shown() {
	let css = ".hide{display:none}.w{width:120px;font:14px/20px sans-serif}";
	let build = |d: &mut Document| {
		let body = d.body();
		let p = el(d, body, Tag::Div, "hide");
		let w = el(d, p, Tag::Div, "w");
		let text = d.append_text(w, "one");
		let after = el(d, body, Tag::Div, "w");
		vec![p, w, text, after]
	};
	let (mut d, nodes, _) = relayout(css, build, |_, _| {});
	let [p, w, text, after] = nodes[..] else {
		unreachable!()
	};
	let _ = std::mem::take(&mut d.flush_times);
	d.set_text(text, "a text that now wraps onto several lines at this width");
	d.flush();
	assert_eq!(d.flush_times.laid_out, 0, "nothing is laid out while hidden");
	d.remove_class(p, "hide");
	d.flush();
	assert!(d.box_size(w).h >= 60.0, "the new text is laid out: {:?}", d.box_size(w));
	assert_eq!(rect(&d, after).y, d.box_size(w).h, "the sibling moves below it");

	// The same through `relayout`: hidden, changed, shown.
	let (d, nodes, _) = relayout(css, build, |d, nodes| {
		d.set_text(nodes[2], "a text that now wraps onto several lines at this width");
		d.flush();
		d.remove_class(nodes[0], "hide");
	});
	assert!(d.box_size(nodes[1]).h >= 60.0);
}

#[test]
fn a_change_in_a_hidden_subtree_beside_a_boundary_lays_out_only_the_boundary() {
	// Both changes flag `.stage`; the hidden one stops at its `display: none`
	// ancestor.
	let css = concat!(
		".stage{position:relative;height:100px;font:14px/20px sans-serif}.hide{display:none}",
		".box{position:absolute;left:0;top:0;width:100px;height:40px}",
	);
	let build = |d: &mut Document| {
		let body = d.body();
		let stage = el(d, body, Tag::Div, "stage");
		let b = el(d, stage, Tag::Div, "box");
		let shown = d.append_text(b, "one");
		let h = el(d, stage, Tag::Div, "hide");
		let inner = el(d, h, Tag::Span, "");
		let hidden = d.append_text(inner, "two");
		vec![b, shown, hidden]
	};
	let (_, nodes, laid_out) = relayout(css, build, |d, nodes| {
		d.set_text(nodes[1], "three words that wrap");
		d.set_text(nodes[2], "four");
	});
	assert_eq!(laid_out, [nodes[0]]);
}

#[test]
fn a_fitting_label_in_a_fixed_size_box_keeps_the_pool_layout() {
	let label = |rows: usize| {
		let (d, nodes, laid_out) = relayout(
			POOL_CSS,
			|d| pool(d, rows),
			|d, nodes| {
				d.set_text(nodes[4 + rows + 3], "a renamed row");
			},
		);
		let text = nodes[4 + rows + 3];
		let (_, ifc) = super::inline_layout(&d, text).unwrap();
		assert_eq!(ifc.paragraph.lines[0].runs.last().unwrap().text_range.end, "a renamed row".len());
		assert!(laid_out.is_empty(), "relayed out {laid_out:?}");
		d.flush_times.laid_out
	};
	assert_eq!(label(10), label(200), "the work grew with the pool");
}

#[test]
fn moving_a_slot_lays_out_the_plane_and_not_its_ancestors() {
	let (d, nodes, laid_out) = relayout(
		POOL_CSS,
		|d| pool(d, 10),
		|d, nodes| {
			// Inside the rows' extent: the plane's overflow is unchanged.
			set_top(d, nodes[4 + 5], 132.0);
		},
	);
	let (plane, row) = (nodes[3], nodes[4 + 5]);
	assert!(laid_out.contains(&plane) && laid_out.contains(&row), "{laid_out:?}");
	assert!(
		laid_out
			.iter()
			.all(|&n| d.inclusive_ancestors(n).any(|a| a == plane)),
		"laid out above the plane: {laid_out:?}"
	);
	assert_eq!(d.node(row).layout.y, 132.0);
	// Past the other rows but inside the spacer: the plane's overflow grows
	// within its parent's box, which stands.
	let (d, nodes, laid_out) = relayout(
		POOL_CSS,
		|d| pool(d, 10),
		|d, nodes| {
			set_top(d, nodes[4], 1200.0);
		},
	);
	let plane = nodes[3];
	assert!(
		laid_out
			.iter()
			.all(|&n| d.inclusive_ancestors(n).any(|a| a == plane)),
		"laid out above the plane: {laid_out:?}"
	);
}

#[test]
fn a_slot_moved_past_the_rows_updates_the_scrollable_overflow() {
	// The plane's overflow grows: the chain above it up to `.side` is laid
	// out again, and the scroller's extent follows.
	let (d, nodes, laid_out) = relayout(
		POOL_CSS,
		|d| pool(d, 10),
		|d, nodes| {
			set_top(d, nodes[4 + 5], 2600.0);
		},
	);
	let (side, scroller) = (nodes[0], nodes[1]);
	assert!(laid_out.contains(&scroller), "{laid_out:?}");
	assert!(
		laid_out
			.iter()
			.all(|&n| d.inclusive_ancestors(n).any(|a| a == side)),
		"laid out above the side panel: {laid_out:?}"
	);
	assert_eq!(d.scroll_size(scroller).h, 2624.0);
}

#[test]
fn content_overflowing_a_boundary_updates_the_overflow_above_it() {
	// A label wider than its row overflows the row, the plane and the
	// spacer into the scroller's horizontal extent.
	let (d, nodes, _) = relayout(
		POOL_CSS,
		|d| pool(d, 10),
		|d, nodes| {
			d.set_text(nodes[4 + 10 + 2], &"a very long file name ".repeat(20));
		},
	);
	let scroller = nodes[1];
	assert!(
		d.scroll_size(scroller).w > d.client_size(scroller).w + 100.0,
		"{:?} {:?}",
		d.scroll_size(scroller),
		d.client_size(scroller)
	);
}

#[test]
fn percentage_sized_boundaries_follow_their_container() {
	let css = concat!(
		".stage{position:relative;width:300px;height:200px;font:14px/20px sans-serif}",
		".stage.wide{width:500px}",
		".box{position:absolute;left:10%;top:5px;width:50%;height:25%}",
	);
	let build = |d: &mut Document| {
		let body = d.body();
		let stage = el(d, body, Tag::Div, "stage");
		let b = el(d, stage, Tag::Div, "box");
		let text = d.append_text(b, "one");
		vec![stage, b, text]
	};
	// The container and the content change together.
	let (d, nodes, _) = relayout(css, build, |d, nodes| {
		d.add_class(nodes[0], "wide");
		d.set_text(nodes[2], "a text that wraps inside the box at this width");
	});
	assert_eq!(rect(&d, nodes[1]), gfx::Rect::new(50.0, 5.0, 250.0, 50.0));
	// Then the content alone.
	let (d, nodes, laid_out) = relayout(css, build, |d, nodes| {
		d.set_text(nodes[2], "a text that wraps inside the box at this width");
	});
	assert_eq!(laid_out, [nodes[1]]);
	assert_eq!(rect(&d, nodes[1]), gfx::Rect::new(30.0, 5.0, 150.0, 50.0));
}

#[test]
fn an_absolute_box_returning_to_a_detached_parent_uses_its_size_again() {
	let mut d = doc(concat!(
		".stage{position:relative;width:240px;height:100px}.wide{width:400px}",
		".box{position:absolute;left:0;top:0;width:50%;height:20px}",
		".content{height:60px}",
	));
	let body = d.body();
	let a = el(&mut d, body, Tag::Div, "stage");
	let b = el(&mut d, body, Tag::Div, "stage wide");
	let child = el(&mut d, a, Tag::Div, "box");
	d.flush();
	assert_eq!(d.box_size(child), Size::new(120.0, 20.0));

	d.detach(a);
	d.append(b, child);
	d.flush();
	assert_eq!(d.box_size(child), Size::new(200.0, 20.0));

	// A never rebuilt its old list. The content change must not reuse B's
	// layout request as a boundary inside A.
	d.append(body, a);
	d.append(a, child);
	let content = el(&mut d, child, Tag::Div, "content");
	d.flush();
	assert_eq!(d.box_size(child), Size::new(120.0, 20.0));
	assert_eq!(d.box_size(content), Size::new(120.0, 60.0));
}

#[test]
fn nested_boundaries_stop_at_the_innermost() {
	let css = concat!(
		".stage{position:relative;height:300px;font:14px/20px sans-serif}",
		".outer{position:absolute;left:0;top:0;width:300px;height:200px;overflow:hidden}",
		".mid{position:relative;padding:4px}",
		".inner{position:absolute;inset:10px 20px}",
	);
	let build = |d: &mut Document| {
		let body = d.body();
		let stage = el(d, body, Tag::Div, "stage");
		let outer = el(d, stage, Tag::Div, "outer");
		let mid = el(d, outer, Tag::Div, "mid");
		let first = d.append_text(mid, "static text above");
		let inner = el(d, mid, Tag::Div, "inner");
		let text = d.append_text(inner, "one line of text that also wraps inside the nested box");
		vec![outer, mid, inner, text, first]
	};
	let inside = |d: &Document, laid_out: &[NodeId], at: NodeId| {
		laid_out
			.iter()
			.all(|&n| d.inclusive_ancestors(n).any(|a| a == at))
	};
	let (_, nodes, laid_out) = relayout(css, build, |d, nodes| {
		d.set_text(nodes[3], "two lines of text that wrap inside the nested boundary");
	});
	assert_eq!(laid_out, [nodes[2]]);
	// Overflowing the inner box reaches the outer one, which clips it.
	let (d, nodes, laid_out) = relayout(css, build, |d, nodes| {
		d.set_text(nodes[3], &"many words overflowing the inner box ".repeat(12));
	});
	assert!(laid_out.contains(&nodes[1]) && laid_out.contains(&nodes[0]), "{laid_out:?}");
	assert!(inside(&d, &laid_out, nodes[0]), "{laid_out:?}");
	// A change beside the inner box lays out the outer one.
	let (d, nodes, laid_out) = relayout(css, build, |d, nodes| {
		d.set_text(nodes[4], "static text above, now longer and wrapping onto a second line");
	});
	assert!(laid_out.contains(&nodes[0]) && laid_out.contains(&nodes[1]), "{laid_out:?}");
	assert!(inside(&d, &laid_out, nodes[0]), "{laid_out:?}");
}

/// Every sibling boundary changing in one pass reruns before the boundary
/// they all overflow into, whichever of them comes up last.
#[test]
fn many_boundaries_rerun_before_the_boundary_above_them() {
	const INNER: usize = 64;
	let css = concat!(
		".stage{position:relative;height:300px;font:14px/20px sans-serif}",
		".outer{position:absolute;left:0;top:0;width:300px;height:200px;overflow:hidden}",
		".inner{position:absolute;left:0;top:0;width:100px;height:20px}",
	);
	let build = |d: &mut Document| {
		let body = d.body();
		let stage = el(d, body, Tag::Div, "stage");
		let outer = el(d, stage, Tag::Div, "outer");
		let mut nodes = vec![outer];
		for _ in 0..INNER {
			let inner = el(d, outer, Tag::Div, "inner");
			nodes.push(inner);
			nodes.push(d.append_text(inner, "one"));
		}
		nodes
	};
	let (d, nodes, laid_out) = relayout(css, build, |d, nodes| {
		for i in 0..INNER {
			let words = if i == 0 { 60 } else { 4 };
			d.set_text(nodes[2 + 2 * i], &"word ".repeat(words));
		}
	});
	// Each inner box's text overflows it; the first's, the longest, sets how
	// far the outer box scrolls.
	let outer = nodes[0];
	assert!(nodes[1..].iter().step_by(2).all(|b| laid_out.contains(b)), "{laid_out:?}");
	assert!(laid_out.contains(&outer), "{laid_out:?}");
	assert!(d.scroll_size(outer).h > 300.0, "{:?}", d.scroll_size(outer));
}

/// A pass that flags every item of a wide flex row for its content, their
/// styles unchanged, answers which of them are relayout boundaries from
/// the row's lists as last built, also for an item moved to another row in
/// the same pass, whose new row does not list it yet.
#[test]
fn a_wide_flex_row_with_every_item_changed_matches_a_fresh_layout() {
	const ITEMS: usize = 300;
	let css = concat!(
		".row{display:flex;flex-wrap:wrap;width:600px;font:14px/20px sans-serif}",
		".item{flex:none;width:60px;height:20px;overflow:hidden}",
	);
	let build = |d: &mut Document| {
		let body = d.body();
		let row = el(d, body, Tag::Div, "row");
		let other = el(d, body, Tag::Div, "row");
		let mut nodes = vec![row, other];
		for i in 0..ITEMS {
			let item = el(d, row, Tag::Div, "item");
			nodes.push(item);
			nodes.push(d.append_text(item, &format!("item {i}")));
		}
		nodes
	};
	// Wrapping past the item's height, so its overflow changes and the item
	// is laid out, not reflowed in place.
	let rename = |d: &mut Document, nodes: &[NodeId]| {
		for i in 0..ITEMS {
			d.set_text(nodes[3 + 2 * i], &format!("renamed item {i} wraps onto lines"));
		}
	};
	let (_, nodes, laid_out) = relayout(css, build, rename);
	assert!(
		nodes[2..]
			.iter()
			.step_by(2)
			.all(|item| laid_out.contains(item)),
		"{laid_out:?}"
	);
	// One item moves to the other row as they all change.
	let (d, nodes, _) = relayout(css, build, |d, nodes| {
		rename(d, nodes);
		d.append(nodes[1], nodes[2 + 2 * 7]);
	});
	let moved = nodes[2 + 2 * 7];
	assert_eq!(d.parent(moved), Some(nodes[1]));
	assert_eq!(d.box_size(moved), gfx::Size::new(60.0, 20.0));
}

#[test]
fn a_fixed_box_grows_with_its_text_without_its_ancestors() {
	let css = concat!(
		".w{margin:10px;font:14px/20px sans-serif}",
		".tip{position:fixed;left:20px;bottom:10px;max-width:120px}",
	);
	let build = |d: &mut Document| {
		let body = d.body();
		let w = el(d, body, Tag::Div, "w");
		d.append_text(w, "content");
		let tip = el(d, w, Tag::Div, "tip");
		let text = d.append_text(tip, "tip");
		vec![w, tip, text]
	};
	let (d, nodes, laid_out) = relayout(css, build, |d, nodes| {
		d.set_text(nodes[2], "a tooltip long enough to wrap onto more lines");
	});
	assert!(laid_out.iter().all(|&n| n == nodes[1]), "{laid_out:?}");
	assert!(d.box_size(nodes[1]).h >= 40.0);
}

#[test]
fn paint_only_class_changes_do_not_lay_out() {
	let mut d = doc(concat!(
		".r{width:100px;height:20px;border:1px solid;font:14px/20px sans-serif}",
		".r.on{color:red;background:blue;box-shadow:0 1px 2px black;outline:2px solid red;",
		"outline-offset:2px;opacity:.5;visibility:hidden;cursor:pointer;text-decoration:underline \
		 red;",
		"border-color:red;border-style:dashed;border-radius:4px;filter:blur(1px);",
		"backdrop-filter:blur(2px);transform:translateX(3px);fill:red;stroke:blue;z-index:2}",
	));
	let body = d.body();
	let r = el(&mut d, body, Tag::Div, "r");
	d.append_text(r, "label");
	d.flush();
	let _ = std::mem::take(&mut d.flush_times);
	d.add_class(r, "on");
	d.flush();
	assert_eq!(d.flush_times.laid_out, 0);
	d.remove_class(r, "on");
	d.flush();
	assert_eq!(d.flush_times.laid_out, 0);
}

/// A pool whose plane spans its spacer: 10 flex rows of an icon, a label
/// and empty meta and status items. Returns `[plane, (row, label, text,
/// meta, status)…]`.
const FULL_PLANE_CSS: &str = concat!(
	".stage{position:relative;height:400px;font:14px/20px sans-serif}",
	".scroller{position:absolute;inset:0;overflow-y:auto}",
	".pool{position:relative;height:2400px}",
	".plane{position:absolute;left:0;right:0;top:0;bottom:0}",
	".row{position:absolute;left:0;width:100%;height:24px;display:flex;align-items:center;gap:7px;",
	"padding:0 10px;white-space:nowrap}",
	".ic{width:14px;height:14px;flex:none}.lbl{flex:1;min-width:0;overflow:hidden}",
	".meta{flex:none;margin-left:4px}.st{flex:none;min-width:8px}",
);

fn full_plane(d: &mut Document) -> Vec<NodeId> {
	let body = d.body();
	let stage = el(d, body, Tag::Div, "stage");
	let scroller = el(d, stage, Tag::Div, "scroller");
	let pool = el(d, scroller, Tag::Div, "pool");
	let plane = el(d, pool, Tag::Div, "plane");
	let mut nodes = vec![plane];
	for i in 0..10 {
		let row = el(d, plane, Tag::Div, "row");
		set_top(d, row, i as f32 * 24.0);
		el(d, row, Tag::Span, "ic");
		let lbl = el(d, row, Tag::Span, "lbl");
		let text = d.append_text(lbl, &format!("row {i}"));
		let meta = el(d, row, Tag::Span, "meta");
		let st = el(d, row, Tag::Span, "st");
		nodes.extend([row, lbl, text, meta, st]);
	}
	nodes
}

#[test]
fn empty_flex_items_keep_their_measures_when_a_sibling_changes() {
	// Empty items collapse through (margin metadata the cache keeps for one
	// request only): a flex container never reads it, so their sizes are
	// cached as plain measurements.
	let (_, nodes, laid_out) = relayout(FULL_PLANE_CSS, full_plane, |d, nodes| {
		d.set_text(nodes[3], "a renamed row");
	});
	let (row, lbl) = (nodes[1], nodes[2]);
	assert!(laid_out.iter().all(|&n| n == row || n == lbl), "{laid_out:?}");
}

#[test]
fn a_slot_moved_inside_its_plane_lays_out_the_slot_alone() {
	// Restyled for its `top` (and its padding, its box unchanged), the slot
	// stays a relayout boundary: moved in place, laid out from its last
	// request, the plane's layout standing.
	let (d, nodes, laid_out) = relayout(FULL_PLANE_CSS, full_plane, |d, nodes| {
		set_top(d, nodes[1 + 5 * 3], 1200.0);
		d.style(nodes[1 + 5 * 3]).set(P::PaddingLeft, 30.0);
		d.set_text(nodes[3 + 5 * 3], "moved");
	});
	let row = nodes[1 + 5 * 3];
	assert!(!laid_out.contains(&nodes[0]), "the plane was laid out: {laid_out:?}");
	assert!(
		laid_out
			.iter()
			.all(|&n| d.inclusive_ancestors(n).any(|a| a == row)),
		"{laid_out:?}"
	);
	assert_eq!(d.node(row).layout.y, 1200.0);
	// Out of the plane, or its padding past its box: the plane lays it out
	// (`relayout` checks the geometry against a fresh layout).
	let (_, nodes, laid_out) = relayout(FULL_PLANE_CSS, full_plane, |d, nodes| {
		set_top(d, nodes[1], 2500.0);
	});
	assert!(laid_out.contains(&nodes[0]), "{laid_out:?}");
	let (_, nodes, laid_out) = relayout(FULL_PLANE_CSS, full_plane, |d, nodes| {
		set_top(d, nodes[1], 48.0);
		d.style(nodes[1]).set(P::PaddingTop, 30.0);
	});
	assert!(laid_out.contains(&nodes[0]), "{laid_out:?}");
}

#[test]
fn flex_column_sizes_items_at_their_max_width() {
	// The column's content height measures the item at its used width (300px
	// clamped to 200px: the boxes wrap to two rows), margins included; measured
	// at 300px it would be one row short and the item would shrink to fit.
	let mut d = doc(
		".col{display:flex;flex-direction:column;width:300px}.item{display:flex;flex-wrap:wrap;\
		 width:100%;max-width:200px;min-height:0;margin-bottom:10px}.box{width:120px;height:20px;\
		 flex:none}",
	);
	let body = d.body();
	let col = el(&mut d, body, Tag::Div, "col");
	let item = el(&mut d, col, Tag::Div, "item");
	el(&mut d, item, Tag::Div, "box");
	el(&mut d, item, Tag::Div, "box");
	d.flush();
	assert_eq!(rect(&d, item).size(), gfx::Size::new(200.0, 40.0));
	assert_eq!(rect(&d, col).h, 50.0);
}

#[test]
fn a_shrink_to_fit_flex_column_lays_its_items_out_within_its_max_width() {
	// A chat bubble: a flex column aligned to the end of its grid area, as
	// wide as its content up to its max-width. Its items wrap at 200px (two
	// rows), so it is 40px tall; measured in the 300px area it would be one row
	// tall, its content spilling out below it.
	let mut d = doc(
		".g{display:grid;grid-template-columns:minmax(0,1fr);width:300px;align-items:start}.\
		 bubble{display:flex;flex-direction:column;justify-self:end;max-width:200px}.row{display:\
		 flex;flex-wrap:wrap}.box{width:120px;height:20px;flex:none}",
	);
	let body = d.body();
	let grid = el(&mut d, body, Tag::Div, "g");
	let bubble = el(&mut d, grid, Tag::Div, "bubble");
	let row = el(&mut d, bubble, Tag::Div, "row");
	el(&mut d, row, Tag::Div, "box");
	el(&mut d, row, Tag::Div, "box");
	d.flush();
	assert_eq!(rect(&d, bubble), gfx::Rect::new(100.0, 0.0, 200.0, 40.0));
	assert_eq!(rect(&d, row).h, 40.0);
	assert_eq!(rect(&d, grid).h, 40.0);
}

#[test]
fn a_wrapping_row_as_wide_as_its_items_keeps_them_on_one_line() {
	// A row as wide as its items (fit-content in a centered column, as an
	// error card's buttons are) keeps them on one line whatever fractions
	// their widths have (zoomed text): summed in another order they could
	// come out a hair over the row's own width, wrapping the last item below
	// the one line the row was measured at.
	for i in 0..400u16 {
		let first = 40.0 + f32::from(i) * 0.137;
		let mut d = doc(&format!(
			".col{{display:flex;flex-direction:column;align-items:center;width:400px}}.row{{display:\
			 flex;flex-wrap:wrap;gap:6.15px}}.a{{width:{first}px;height:20px;flex:none}}.b{{width:\
			 102.97px;height:20px;flex:none}}"
		));
		let body = d.body();
		let col = el(&mut d, body, Tag::Div, "col");
		let row = el(&mut d, col, Tag::Div, "row");
		el(&mut d, row, Tag::Div, "a");
		let last = el(&mut d, row, Tag::Div, "b");
		d.flush();
		assert_eq!(rect(&d, row).h, 20.0, "first item {first}px");
		assert_eq!(rect(&d, last).y, rect(&d, row).y, "first item {first}px");
	}
}

/// A 300px scroller holding `n` `content-visibility: auto` items (`.i`, 50px
/// placeholders) of one 120px child each: `(doc, scroller, items, children)`.
fn skippable_list(n: usize, css: &str) -> (Document, NodeId, Vec<NodeId>, Vec<NodeId>) {
	let mut d = doc(&format!(
		".s{{overflow:auto;height:300px}}.i{{content-visibility:auto;contain-intrinsic-height:auto \
		 50px}}.c{{height:120px}}{css}"
	));
	let body = d.body();
	let s = el(&mut d, body, Tag::Div, "s");
	let mut items = Vec::new();
	let mut children = Vec::new();
	for _ in 0..n {
		let i = el(&mut d, s, Tag::Div, "i");
		children.push(el(&mut d, i, Tag::Div, "c"));
		items.push(i);
	}
	d.flush();
	(d, s, items, children)
}

#[test]
fn content_visibility_auto_lays_out_only_what_its_clip_viewport_nears() {
	let (mut d, s, items, children) = skippable_list(100, "");
	let laid_out = |d: &Document| {
		children
			.iter()
			.filter(|&&c| d.node(c).layout.has_box)
			.count()
	};
	assert!(d.node(children[0]).layout.has_box);
	assert_eq!(d.box_size(items[0]).h, 120.0);
	assert_eq!(d.box_size(items[99]).h, 50.0, "far items stand in at their intrinsic size");
	assert!(!d.node(children[99]).layout.has_box);
	assert!(laid_out(&d) < 10, "within a viewport of the scrollport: {}", laid_out(&d));

	d.scroll_to(s, 0.0, 4000.0, crate::ScrollBehavior::Instant);
	d.flush();
	let top = d.node(s).scroll[1];
	let shown = items
		.iter()
		.position(|&i| {
			let y = d.offset_in(i, s).y;
			y + d.box_size(i).h > top
		})
		.expect("an item shows");
	assert!(d.node(children[shown]).layout.has_box, "what shows is laid out");
	assert_eq!(d.box_size(items[shown]).h, 120.0);
	assert!(!d.node(children[0]).layout.has_box, "far behind, skipped again");
	assert_eq!(d.box_size(items[0]).h, 120.0, "keeping its remembered size");
	assert!(laid_out(&d) < 20, "{}", laid_out(&d));
}

#[test]
fn visible_reads_computed_visibility_and_rendering() {
	let mut d = doc(
		".box{width:20px;height:20px}.off{visibility:hidden}.on{visibility:visible}.gone{display:\
		 none}",
	);
	let body = d.body();
	let shown = el(&mut d, body, Tag::Div, "box");
	let off = el(&mut d, body, Tag::Div, "box off");
	let inside = el(&mut d, off, Tag::Div, "box");
	let back = el(&mut d, off, Tag::Div, "box on");
	let gone = el(&mut d, body, Tag::Div, "box gone");
	let hidden = el(&mut d, body, Tag::Div, "box");
	let under_hidden = el(&mut d, hidden, Tag::Div, "box");
	d.set_attr(hidden, "hidden", "");
	d.flush();
	assert!(d.visible(shown));
	assert!(!d.visible(off), "visibility: hidden");
	assert!(d.rendered(off), "keeps its box");
	assert!(!d.visible(inside), "inherits hidden");
	assert!(d.visible(back), "a descendant may show again");
	assert!(!d.visible(gone), "display: none");
	assert!(!d.visible(under_hidden), "below [hidden]");
}

#[test]
fn layout_revisions_follow_subtree_geometry_not_layout_passes() {
	let mut d = doc(
		".holder{width:200px;height:100px}.child{width:50px;height:20px}.child.wide{width:80px}.\
		 holder.skipped{content-visibility:hidden}.child.same{width:80px}",
	);
	let body = d.body();
	let holder = el(&mut d, body, Tag::Div, "holder");
	let child = el(&mut d, holder, Tag::Div, "child");
	let other = el(&mut d, body, Tag::Div, "holder");
	d.flush();
	let initial = d.layout_revision(holder);
	let unrelated = d.layout_revision(other);
	d.add_class(child, "wide");
	d.flush();
	let changed = d.layout_revision(holder);
	assert!(changed > initial, "descendant width changes reach a fixed-size ancestor");
	assert_eq!(d.box_size(holder), Size::new(200.0, 100.0));
	assert_eq!(d.layout_revision(other), unrelated, "an unrelated subtree stays unchanged");
	assert_eq!(d.layout_revision(child), changed);

	d.add_class(child, "same");
	d.flush();
	assert_eq!(d.layout_revision(holder), changed, "stable layout writes do not refit");
	d.add_class(holder, "skipped");
	d.flush();
	assert!(!d.node(child).layout.has_box);
	let skipped = d.layout_revision(holder);
	assert!(skipped > changed);
	assert_eq!(d.layout_revision(child), skipped);
	d.remove_class(holder, "skipped");
	d.flush();
	assert!(d.node(child).layout.has_box);
	assert!(d.layout_revision(holder) > skipped, "laid-out availability changes the revision");
}

#[test]
fn skipped_contents_keep_their_styles_until_revealed() {
	let (mut d, s, _, children) = skippable_list(100, ".dark .c{width:10px}");
	let root = d.root();
	let width = |d: &Document, c: NodeId| d.node(c).style.computed.px(P::Width, 0.0);
	let before = d.flush_times.restyled;
	d.add_class(root, "dark");
	d.flush();
	assert!(
		d.flush_times.restyled - before < 120,
		"skipped children are not restyled: {}",
		d.flush_times.restyled - before
	);
	assert_eq!(width(&d, children[0]), 10.0);
	assert_eq!(width(&d, children[99]), 0.0, "deferred while skipped");
	d.scroll_to(s, 0.0, 1e6, crate::ScrollBehavior::Instant);
	d.flush();
	assert_eq!(width(&d, children[99]), 10.0, "resolved when relevant");
}

#[test]
fn scroll_into_view_lays_out_a_skipped_ancestor() {
	let (mut d, s, items, children) = skippable_list(100, "");
	let target = el(&mut d, children[80], Tag::Span, "");
	d.flush();
	assert!(!d.node(target).layout.has_box && d.node(items[80]).layout.has_box);
	d.scroll_into_view(target, crate::ScrollBlock::Start);
	d.flush();
	assert!(d.node(children[80]).layout.has_box);
	let top = d.offset_in(children[80], s).y - d.node(s).scroll.y;
	assert!(top.abs() < 1.0, "scrolled to the item: {top}");
}

/// A terminal's blocks layer: a clipping box whose content its host moves.
#[test]
fn scroll_into_view_within_leaves_the_scrollers_around_its_root() {
	let mut d = doc(
		".clip{position:relative;overflow:hidden;height:200px}.root{position:absolute;top:0;left:0;\
		 right:0}.inner{overflow:auto;height:100px}.tall{height:1000px}",
	);
	let body = d.body();
	let clip = el(&mut d, body, Tag::Div, "clip");
	let root = el(&mut d, clip, Tag::Div, "root");
	let inner = el(&mut d, root, Tag::Div, "inner");
	el(&mut d, inner, Tag::Div, "tall");
	let deep = el(&mut d, inner, Tag::Div, "tall");
	el(&mut d, root, Tag::Div, "tall");
	let below = el(&mut d, root, Tag::Div, "tall");
	d.flush();
	d.scroll_into_view_within(deep, root, crate::ScrollBlock::Start);
	assert_eq!(d.node(inner).scroll[1], 1000.0, "a scroller inside the root moves");
	assert_eq!(d.node(clip).scroll[1], 0.0, "the box around the root stays");
	d.scroll_into_view_within(below, root, crate::ScrollBlock::Nearest);
	assert_eq!(d.node(clip).scroll[1], 0.0, "nothing inside the root scrolls to it");
	d.scroll_into_view(below, crate::ScrollBlock::Nearest);
	assert_eq!(d.node(clip).scroll[1], 1100.0, "unbounded, the box around the root moves");
}

#[test]
fn revealed_contents_paint_and_hit_test_again() {
	let (mut d, s, _, children) = skippable_list(100, "");
	let hit = |d: &Document, el: NodeId| {
		let r = d.rect_now(el).raw();
		crate::paint::hit_test(d, r.x + 1.0, r.y + 1.0)
	};
	assert_eq!(hit(&d, children[0]), Some(children[0]));
	d.scroll_to(s, 0.0, 1e6, crate::ScrollBehavior::Instant);
	d.flush();
	assert!(!d.node(children[0]).layout.has_box);
	// The paint order brought up to date with the first item skipped.
	let _ = crate::paint::hit_test(&d, 1.0, 1.0);
	d.scroll_to(s, 0.0, 0.0, crate::ScrollBehavior::Instant);
	d.flush();
	assert_eq!(hit(&d, children[0]), Some(children[0]), "its contents paint again");
}

#[test]
fn skipped_elements_carried_into_view_by_an_ancestor_lay_out() {
	let mut d = doc(
		".s{overflow:auto;height:300px}.lead{height:5000px}.lead.gone{height:0}.\
		 i{content-visibility:auto;contain-intrinsic-height:auto 50px}.c{height:120px}",
	);
	let body = d.body();
	let s = el(&mut d, body, Tag::Div, "s");
	let lead = el(&mut d, s, Tag::Div, "lead");
	// The items sit still in their wrapper: only the wrapper moves.
	let wrapper = el(&mut d, s, Tag::Div, "");
	let children: Vec<NodeId> = (0..3)
		.map(|_| {
			let i = el(&mut d, wrapper, Tag::Div, "i");
			el(&mut d, i, Tag::Div, "c")
		})
		.collect();
	d.flush();
	assert!(children.iter().all(|&c| !d.node(c).layout.has_box), "far below: skipped");
	d.add_class(lead, "gone");
	d.flush();
	assert!(children.iter().all(|&c| d.node(c).layout.has_box), "in view: laid out");
	d.remove_class(lead, "gone");
	d.flush();
	assert!(children.iter().all(|&c| !d.node(c).layout.has_box), "far again: skipped");
}

#[test]
fn checks_after_a_big_subtree_moves_decide_as_a_full_check() {
	/// Whether a full check over the layout as it stands changes nothing.
	fn agrees(d: &mut Document) -> bool {
		d.visibility.dirty = true;
		!crate::visibility::check(d)
	}
	let mut d = doc(
		".s{overflow:auto;height:300px}.i{content-visibility:auto;contain-intrinsic-height:auto \
		 50px}.c{height:120px}.z{content-visibility:auto;height:0}",
	);
	let body = d.body();
	let s = el(&mut d, body, Tag::Div, "s");
	// Resizing the lead moves the wrapper alone.
	let lead = el(&mut d, s, Tag::Div, "");
	let wrapper = el(&mut d, s, Tag::Div, "");
	let mut items = Vec::new();
	for _ in 0..40 {
		let group = el(&mut d, wrapper, Tag::Div, "");
		for _ in 0..3 {
			el(&mut d, group, Tag::Div, "");
		}
		let i = el(&mut d, group, Tag::Div, "i");
		el(&mut d, i, Tag::Div, "c");
		items.push(i);
	}
	d.flush();
	let skipped = |d: &Document| {
		items
			.iter()
			.map(|&i| d.skips_contents(i))
			.collect::<Vec<_>>()
	};
	let lead_to = |d: &mut Document, px: u32| {
		d.set_style(lead, format!("height:{px}px"));
		d.flush();
		assert!(agrees(d), "a full check after a move to {px}px agrees");
	};
	let shown = skipped(&d);
	for px in [3, 6, 9, 12, 15] {
		lead_to(&mut d, px);
		assert_eq!(skipped(&d), shown, "moving a few px lays nothing out nor skips anything");
	}
	assert!(d.visibility.found.contains_key(&wrapper), "the walk inside the wrapper is cached");

	lead_to(&mut d, 3000);
	assert!(skipped(&d).iter().all(|&k| k), "far below: every item skipped");
	lead_to(&mut d, 0);
	assert!(!d.skips_contents(items[0]) && d.skips_contents(items[39]), "back: the near ones");
	lead_to(&mut d, 3);
	assert!(d.visibility.found.contains_key(&wrapper));

	// A new `auto` element inside, moving nothing: the cached walk goes.
	let group = d.parent(items[0]).expect("a group");
	let late = el(&mut d, group, Tag::Div, "z");
	assert!(!d.visibility.found.contains_key(&wrapper), "a child list changed inside");
	d.flush();
	assert!(!d.skips_contents(late));
	lead_to(&mut d, 3000);
	assert!(d.skips_contents(late), "the next walk finds it");
}

#[test]
fn set_lazy_false_lays_out_every_skippable_element() {
	let (mut d, _, _, children) = skippable_list(50, "");
	d.set_lazy(false);
	d.flush();
	assert!(children.iter().all(|&c| d.node(c).layout.has_box));
}

#[test]
fn absolute_column_flex_lays_items_out_at_its_shrink_to_fit_width() {
	// Stencil's canvas hint: centered by `left/top: 50%` and a transform, its
	// height must come from items laid out at its final width, or the
	// transform moves it off center.
	let mut d = doc(
		".cv{position:relative;width:161px;height:770px}.hint{position:absolute;left:50%;top:50%;\
		 display:flex;flex-direction:column;align-items:center}.wide{flex:none;width:197px;height:\
		 20px}.wrap{display:flex;flex-wrap:wrap}.wrap>div{flex:none;width:90px;height:20px}",
	);
	let body = d.body();
	let cv = el(&mut d, body, Tag::Div, "cv");
	let hint = el(&mut d, cv, Tag::Div, "hint");
	el(&mut d, hint, Tag::Div, "wide");
	let wrap = el(&mut d, hint, Tag::Div, "wrap");
	for _ in 0..4 {
		el(&mut d, wrap, Tag::Div, "");
	}
	d.flush();
	assert_eq!(d.box_size(wrap), Size::new(197.0, 40.0), "two 90px boxes a line");
	assert_eq!(d.box_size(hint), Size::new(197.0, 60.0));
}

#[test]
fn a_painted_leaf_takes_the_height_its_column_width_gives_it() {
	/// `.0` px of content in 20px lines, wrapped to the content box's width.
	struct Lines(f32);
	impl crate::Painted for Lines {
		fn paint(&mut self, _: &mut crate::PaintCx<'_>) {}

		fn measure(
			&self,
			_: &Document,
			_: NodeId,
			_: [Option<f32>; 2],
			avail: [crate::AvailableSpace; 2],
		) -> Option<gfx::Size> {
			let width = match avail[0] {
				crate::AvailableSpace::Definite(w) => w.clamp(1.0, self.0),
				_ => self.0,
			};
			Some(gfx::Size::new(width, 20.0 * (self.0 / width).ceil()))
		}
	}
	let mut d = doc(
		".col{display:flex;flex-direction:column;width:200px}.col.narrow{width:100px}.m{padding:\
		 10px}.after{height:5px}",
	);
	let body = d.body();
	let col = el(&mut d, body, Tag::Div, "col");
	let m = el(&mut d, col, Tag::Div, "m");
	let after = el(&mut d, col, Tag::Div, "after");
	d.set_painted(m, Lines(400.0));
	d.flush();
	assert_eq!(
		rect(&d, m),
		gfx::Rect::new(0.0, 0.0, 200.0, 80.0),
		"180px wide: three lines and the padding"
	);
	assert_eq!(rect(&d, after).y, 80.0);
	d.add_class(col, "narrow");
	d.flush();
	assert_eq!(rect(&d, m), gfx::Rect::new(0.0, 0.0, 100.0, 120.0), "80px wide: five lines");
	d.update_painted::<Lines, _>(m, |lines| lines.0 = 800.0);
	d.flush();
	assert_eq!(
		rect(&d, m),
		gfx::Rect::new(0.0, 0.0, 100.0, 220.0),
		"an update measures again: ten lines"
	);
	d.clear_painted(m);
	d.flush();
	assert_eq!(rect(&d, m).h, 20.0, "the padding alone");
}

#[test]
fn a_negative_margin_narrows_a_content_sized_flex_row() {
	// An item's margins apply after its padding and border floor its size: a
	// row sized to its content in a column (a stacked dock region) is 20px of
	// padding - 6px + 20px wide, not 40px with the margin dropped.
	let mut d = doc(
		".col{display:flex;flex-direction:column;width:300px;align-items:flex-start}.row{display:\
		 flex}.a{padding:10px;width:0;height:0;margin-right:-6px;box-sizing:content-box;flex:none}.\
		 b{width:20px;height:20px;flex:none}",
	);
	let body = d.body();
	let col = el(&mut d, body, Tag::Div, "col");
	let row = el(&mut d, col, Tag::Div, "row");
	el(&mut d, row, Tag::Div, "a");
	el(&mut d, row, Tag::Div, "b");
	d.flush();
	assert_eq!(rect(&d, row).w, 34.0);
}

/// The lines of the inline formatting context holding text node `text`:
/// `(x, y, width)` of each relative to the context's owner border box.
fn lines_of(d: &Document, text: NodeId) -> Vec<(f32, f32, f32)> {
	let (_, ifc) = super::inline_layout(d, text).expect("text is laid out");
	let (ox, oy) = (ifc.origin.x, ifc.origin.y);
	ifc.paragraph
		.lines
		.iter()
		.map(|l| (ox + l.runs.first().map_or(0.0, |r| r.x), oy + l.y, l.width))
		.collect()
}

#[test]
fn left_and_right_floats_sit_side_by_side_out_of_the_flow() {
	let mut d = doc(concat!(
		".w{width:400px}.l{float:left;width:100px;height:50px}",
		".r{float:right;width:120px;height:30px}.l2{float:left;width:80px;height:20px}",
		".after{height:10px}",
	));
	let body = d.body();
	let w = el(&mut d, body, Tag::Div, "w");
	let l = el(&mut d, w, Tag::Div, "l");
	let r = el(&mut d, w, Tag::Div, "r");
	let l2 = el(&mut d, w, Tag::Div, "l2");
	let after = el(&mut d, body, Tag::Div, "after");
	d.flush();
	assert_eq!(rect(&d, l), gfx::Rect::new(0.0, 0.0, 100.0, 50.0));
	assert_eq!(rect(&d, r), gfx::Rect::new(280.0, 0.0, 120.0, 30.0));
	assert_eq!(rect(&d, l2), gfx::Rect::new(100.0, 0.0, 80.0, 20.0), "beside the first left float");
	assert_eq!(rect(&d, w).h, 0.0, "a block in the flow does not grow for its floats");
	assert_eq!(rect(&d, after).y, 0.0, "the next block ignores them");
}

#[test]
fn a_floated_inline_box_is_blockified_and_shrinks_to_fit() {
	let mut d =
		doc(".w{width:300px}.f{float:left;padding:0 5px}.g{float:left;clear:left;width:auto}");
	let body = d.body();
	let w = el(&mut d, body, Tag::Div, "w");
	let f = el(&mut d, w, Tag::Span, "f");
	d.append_text(f, "hi");
	let g = el(&mut d, w, Tag::Span, "g");
	d.append_text(g, &"words that wrap ".repeat(20));
	d.flush();
	let gfx::Rect { x, w: width, h: height, .. } = rect(&d, f);
	assert!(d.node(f).layout.has_box, "a floated span has a box of its own");
	assert_eq!(x, 0.0);
	assert!(width > 10.0 && width < 50.0, "as wide as its text: {width}");
	assert!(height > 0.0);
	let gfx::Rect { y, w: width, .. } = rect(&d, g);
	assert_eq!(width, 300.0, "text wider than the container fills it");
	assert_eq!(y, height, "clear: left puts it below the first float");
}

#[test]
fn text_wraps_around_a_left_and_a_right_float() {
	let mut d = doc(concat!(
		".w{width:300px;font-size:16px;line-height:20px}",
		".l{float:left;width:60px;height:30px}.r{float:right;width:50px;height:50px}",
	));
	let body = d.body();
	let w = el(&mut d, body, Tag::Div, "w");
	let l = el(&mut d, w, Tag::Div, "l");
	let r = el(&mut d, w, Tag::Div, "r");
	let text = d.append_text(w, &"word ".repeat(60));
	d.flush();
	assert_eq!(rect(&d, l), gfx::Rect::new(0.0, 0.0, 60.0, 30.0));
	assert_eq!(rect(&d, r), gfx::Rect::new(250.0, 0.0, 50.0, 50.0));
	let lines = lines_of(&d, text);
	assert!(lines.len() > 4, "{lines:?}");
	for &(x, y, width) in &lines {
		// A line box `[y, y + 20)` beside a float is shortened on its side.
		let left = if y < 30.0 { 60.0 } else { 0.0 };
		let right = if y < 50.0 { 250.0 } else { 300.0 };
		assert_eq!(x, left, "line at {y} starts after the left float: {lines:?}");
		assert!(x + width <= right + 0.01, "line at {y} ends before the right float");
	}
	assert_eq!(lines[..4].iter().map(|l| l.1).collect::<Vec<_>>(), [0.0, 20.0, 40.0, 60.0]);
	let height = rect(&d, w).h;
	assert_eq!(height, lines.len() as f32 * 20.0, "the lines alone give the block its height");
}

#[test]
fn a_float_among_inline_text_goes_on_its_line() {
	let mut d = doc(".w{width:300px;line-height:20px}.f{float:right;width:40px;height:16px}");
	let body = d.body();
	let w = el(&mut d, body, Tag::Div, "w");
	let text = d.append_text(w, "text ");
	let f = el(&mut d, w, Tag::Span, "f");
	d.append_text(f, "x");
	d.append_text(w, " more");
	d.flush();
	assert_eq!(
		rect(&d, f),
		gfx::Rect::new(260.0, 0.0, 40.0, 16.0),
		"at the right of the first line"
	);
	let lines = lines_of(&d, text);
	assert_eq!(lines.len(), 1, "the text around it stays on one line: {lines:?}");
	assert!(lines[0].0 == 0.0 && lines[0].2 <= 260.0);
	assert_eq!(rect(&d, w).h, 20.0);
}

#[test]
fn clear_moves_a_block_below_the_floats_it_clears() {
	let mut d = doc(concat!(
		".w{width:300px}.l{float:left;width:50px;height:40px}",
		".r{float:right;width:50px;height:70px}.b{clear:both;height:10px}",
		".c{clear:left;height:10px}",
	));
	let body = d.body();
	let w = el(&mut d, body, Tag::Div, "w");
	el(&mut d, w, Tag::Div, "l");
	el(&mut d, w, Tag::Div, "r");
	let c = el(&mut d, w, Tag::Div, "c");
	let b = el(&mut d, w, Tag::Div, "b");
	d.flush();
	assert_eq!(rect(&d, c).y, 40.0, "clear: left goes below the left float alone");
	assert_eq!(rect(&d, b).y, 70.0, "clear: both below both");
	assert_eq!(rect(&d, w).h, 80.0, "cleared boxes are in the flow");
}

#[test]
fn a_formatting_context_root_contains_its_floats() {
	let mut d = doc(concat!(
		".root{display:flow-root}.hidden{overflow:hidden}.plain{}",
		".f{float:left;width:20px;height:60px}",
	));
	let body = d.body();
	let mut heights = Vec::new();
	for class in ["root", "hidden", "plain"] {
		let w = el(&mut d, body, Tag::Div, class);
		el(&mut d, w, Tag::Div, "f");
		heights.push((class, w));
	}
	d.flush();
	let heights: Vec<(&str, f32)> = heights.iter().map(|&(c, w)| (c, rect(&d, w).h)).collect();
	assert_eq!(heights, [("root", 60.0), ("hidden", 60.0), ("plain", 0.0)]);
}

#[test]
fn a_formatting_context_root_goes_beside_floats_or_below_them() {
	let mut d = doc(concat!(
		".w{width:300px}.f{float:left;width:100px;height:50px}",
		".hidden{overflow:hidden;height:20px}.wide{display:flow-root;width:250px;height:10px}",
	));
	let body = d.body();
	let w = el(&mut d, body, Tag::Div, "w");
	el(&mut d, w, Tag::Div, "f");
	let hidden = el(&mut d, w, Tag::Div, "hidden");
	let wide = el(&mut d, w, Tag::Div, "wide");
	d.flush();
	assert_eq!(
		rect(&d, hidden),
		gfx::Rect::new(100.0, 0.0, 200.0, 20.0),
		"narrowed beside the float"
	);
	assert_eq!(rect(&d, wide), gfx::Rect::new(0.0, 50.0, 250.0, 10.0), "too wide beside it: below");
}

#[test]
fn a_float_in_a_table_cell_sits_at_the_cells_right() {
	let mut d = doc(concat!(
		"table{width:300px;border-collapse:collapse}td{padding:0;line-height:20px}",
		".f{float:right;width:16px;height:16px}",
	));
	let body = d.body();
	let table = el(&mut d, body, Tag::Table, "");
	let tbody = el(&mut d, table, Tag::Tbody, "");
	let tr = el(&mut d, tbody, Tag::Tr, "");
	let td = el(&mut d, tr, Tag::Td, "");
	let f = el(&mut d, td, Tag::Span, "f");
	let text = d.append_text(td, "Category");
	d.flush();
	let cell = rect(&d, td);
	let float = rect(&d, f);
	assert_eq!(float.right(), cell.right(), "{float:?} in {cell:?}");
	assert_eq!(float.y, cell.y);
	assert_eq!(lines_of(&d, text).len(), 1, "the title stays beside it");
	assert_eq!(cell.h, 20.0);
}

/// Settings' stacked picker row: a column whose items keep their width
/// (`align-items: flex-start`) holds a control row (`.pf-ctl`) holding a
/// wrapping picker (`.tn-psh`, `width: 100%`). The control row's width is
/// fit-content in the column's width, and the picker wraps at it, so the
/// control row is as tall as all the picker's lines, not its first.
#[test]
fn a_wrapping_row_in_a_fit_content_flex_item_sizes_it_by_all_its_lines() {
	let mut d = doc(concat!(
		".r{display:flex;flex-direction:column;align-items:flex-start;gap:12px;width:600px;padding:\
		 13px 16px 14px}.l{height:20px}",
		".c{display:flex;flex:none;flex-wrap:wrap;align-items:center;gap:8px;min-height:28px}",
		".p{display:flex;flex-wrap:wrap;gap:6px;width:100%}",
		".o{flex:1 1 260px;min-width:0;height:60px}.o>i{display:block;width:220px;height:10px}",
	));
	let body = d.body();
	let r = el(&mut d, body, Tag::Div, "r");
	el(&mut d, r, Tag::Div, "l");
	let c = el(&mut d, r, Tag::Div, "c");
	let p = el(&mut d, c, Tag::Div, "p");
	let opts: Vec<_> = (0..4)
		.map(|_| {
			let o = el(&mut d, p, Tag::Div, "o");
			el(&mut d, o, Tag::I, "");
			o
		})
		.collect();
	d.flush();
	assert_eq!(
		rect(&d, c),
		gfx::Rect::new(16.0, 45.0, 568.0, 126.0),
		"fit to the column, all lines"
	);
	assert_eq!(rect(&d, p), rect(&d, c));
	assert_eq!(rect(&d, opts[2]), gfx::Rect::new(16.0, 111.0, 281.0, 60.0), "two to a line");
	assert_eq!(rect(&d, r).h, 13.0 + 20.0 + 12.0 + 126.0 + 14.0);
}

/// A fit-content wrapping row with padding (an item of a column that keeps
/// its items' widths) takes the whole space once it wraps: its border box,
/// not its content box, fills the space.
#[test]
fn a_wrapped_fit_content_row_fills_the_space_with_its_border_box() {
	let mut d = doc(
		".r{display:flex;flex-direction:column;align-items:flex-start;width:600px}.w{display:flex;\
		 flex-wrap:wrap;padding:0 10px}.i{width:200px;height:10px;flex:none}",
	);
	let body = d.body();
	let r = el(&mut d, body, Tag::Div, "r");
	let w = el(&mut d, r, Tag::Div, "w");
	for _ in 0..5 {
		el(&mut d, w, Tag::Div, "i");
	}
	d.flush();
	assert_eq!(rect(&d, w), gfx::Rect::new(0.0, 0.0, 600.0, 30.0), "two to a line in 580");
}

/// The dock palette: a bottom-anchored card, a column of a head, a list
/// scrolling at its `max-height` and a foot. Only the list's clamped height
/// counts toward the card's, however long its content: a flex item's
/// contribution is its flex base size clamped by its max main size.
#[test]
fn a_max_height_scroller_contributes_its_clamped_height_to_an_auto_height_column() {
	let mut d = doc(concat!(
		".c{position:absolute;bottom:0;width:400px;display:flex;flex-direction:column;overflow:\
		 hidden}.h{height:30px;flex:none}.f{height:34px;flex:none}",
		".l{flex:0 1 auto;min-height:0;max-height:420px;overflow-y:auto;padding:6px 8px 8px}",
		".t{height:5000px}.c.flow{position:static}",
		".row{position:absolute;top:0;display:flex;align-items:flex-start;height:600px}",
	));
	let body = d.body();
	let card = |d: &mut Document| {
		let c = el(d, body, Tag::Div, "c");
		el(d, c, Tag::Div, "h");
		let l = el(d, c, Tag::Div, "l");
		el(d, c, Tag::Div, "f");
		(c, l)
	};
	let (plain, plain_list) = card(&mut d);
	el(&mut d, plain_list, Tag::Div, "t");
	let (virt, virt_list) = card(&mut d);
	d.set_uniform_items(virt_list, crate::ItemSelection::Mount, 180, 44.0);
	// In flow the column's height is its max-content size: the scroller
	// contributes its clamped flex base size there too.
	let (flow, flow_list) = card(&mut d);
	d.add_class(flow, "flow");
	d.set_uniform_items(flow_list, crate::ItemSelection::Mount, 180, 44.0);
	// As an item of a row that keeps its items' heights, the column is sized
	// against definite space: the same contribution.
	let row = el(&mut d, body, Tag::Div, "row");
	d.append(row, flow);
	d.flush();
	for (c, l) in [(plain, plain_list), (virt, virt_list)] {
		assert_eq!(rect(&d, c), gfx::Rect::new(0.0, 600.0 - 484.0, 400.0, 484.0));
		assert_eq!(rect(&d, l), gfx::Rect::new(0.0, 600.0 - 454.0, 400.0, 420.0));
	}
	assert_eq!(rect(&d, flow), gfx::Rect::new(0.0, 0.0, 400.0, 484.0));
	assert_eq!(rect(&d, flow_list), gfx::Rect::new(0.0, 30.0, 400.0, 420.0));
}

/// `contain: inline-size` sizes a box's inline axis as if empty: its long
/// text adds nothing to a shrink-to-fit parent's width, and lays out inside
/// the width the box gets.
#[test]
fn inline_size_containment_contributes_no_content_width() {
	let mut d = doc(
		".p{display:inline-block}.w{width:30px;height:10px}.c{contain:inline-size;padding:0 \
		 2px;white-space:nowrap}.f{float:left}",
	);
	let body = d.body();
	let p = el(&mut d, body, Tag::Div, "p");
	el(&mut d, p, Tag::Div, "w");
	let c = el(&mut d, p, Tag::Div, "c");
	d.append_text(c, "a caption far wider than the thirty pixels beside it");
	let f = el(&mut d, body, Tag::Div, "f c");
	d.append_text(f, "floated caption");
	d.flush();
	assert_eq!(rect(&d, p).w, 30.0, "only the sized sibling counts");
	assert_eq!(rect(&d, c).w, 30.0, "the contained box stretches to its parent");
	assert!(rect(&d, c).h > 0.0, "its block size still follows content");
	assert_eq!(rect(&d, f).w, 4.0, "a contained float shrinks to its padding");
}

/// `contain: size` also sizes the block axis as if empty.
#[test]
fn size_containment_ignores_content_height() {
	let mut d = doc(".c{contain:size;padding:3px}.t{height:50px}");
	let body = d.body();
	let c = el(&mut d, body, Tag::Div, "c");
	el(&mut d, c, Tag::Div, "t");
	d.flush();
	assert_eq!(rect(&d, c).h, 6.0);
	assert_eq!(rect(&d, c).w, 800.0);
}

/// Asserts `a` and `b` agree to layout precision (1/64 px).
#[track_caller]
fn close(a: f32, b: f32, what: &str) {
	assert!((a - b).abs() <= 1.0 / 64.0, "{what}: {a} vs {b}");
}

/// The font metrics of `node`'s text.
fn metrics(d: &mut Document, node: NodeId) -> crate::text::FontMetrics {
	let style = crate::style::text_style(&d.node(node).style.computed);
	d.fonts.metrics(&style)
}

/// The first and last baselines of `node`'s own inline formatting context,
/// from its border-box top.
fn baselines(d: &Document, node: NodeId) -> (f32, f32) {
	let ifc = d.node(node).layout.inline.as_ref().expect("an IFC root");
	let lines = &ifc.paragraph.lines;
	(ifc.origin[1] + lines[0].baseline, ifc.origin[1] + lines[lines.len() - 1].baseline)
}

/// The text-box sheet: `.u` untrimmed, `.t` trimmed by `trim`, both 14px
/// text on 20px lines.
fn text_box_doc(trim: &str) -> Document {
	doc(&format!(".u,.t{{font:14px/20px sans-serif}}.t{{text-box:{trim}}}"))
}

#[test]
fn text_box_trim_cuts_a_line_to_its_cap_band() {
	let mut d = text_box_doc("trim-both cap alphabetic");
	let body = d.body();
	let u = el(&mut d, body, Tag::Div, "u");
	d.append_text(u, "Hello");
	let t = el(&mut d, body, Tag::Div, "t");
	d.append_text(t, "Hello");
	d.flush();
	let m = metrics(&mut d, t);
	let (full, _) = baselines(&d, u);
	let (first, last) = baselines(&d, t);
	// The box runs from the cap height down to the baseline.
	close(d.box_size(t).h, m.cap_height, "height");
	close(first, m.cap_height, "baseline");
	assert_eq!(first, last);
	assert!(full > first + 1.0, "the baseline moves up by the start trim");
	close(rect(&d, t).y, 20.0, "the next box starts below the untrimmed one");
}

#[test]
fn text_box_trim_keeps_the_cut_ink_inside_an_overflow_clip() {
	// Ellipsized labels clip (`text-overflow` needs it); what the trim cut
	// off (descenders) still draws.
	let mut d = doc(
		".u,.t{font:14px/20px sans-serif}.t{text-box:trim-both cap \
		 alphabetic}.c{overflow:hidden;white-space:nowrap}.s{overflow:auto}",
	);
	let body = d.body();
	let boxes = ["t c", "u c", "t s"].map(|class| {
		let node = el(&mut d, body, Tag::Div, class);
		d.append_text(node, "quipping");
		node
	});
	d.flush();
	let cap = metrics(&mut d, boxes[0]).cap_height;
	let clip = |node| {
		let g = crate::paint::geometry::BoxGeom::of(&d, node, Vec2::ZERO, Vec2::ZERO, 1.0);
		(g.overflow_clip([true, true]).0, g.padding_box())
	};
	let (trimmed, padding) = clip(boxes[0]);
	// The box snaps to whole px; its lines do not.
	assert!((padding.h - cap).abs() <= 0.5, "the box is trimmed: {padding:?}");
	close(trimmed.h, 20.0, "the clip spans the untrimmed line");
	assert!(trimmed.y < padding.y && trimmed.bottom() > padding.bottom(), "{trimmed:?}");
	let (untrimmed, padding) = clip(boxes[1]);
	assert_eq!(untrimmed, padding, "untrimmed text clips at the padding box");
	let (scroller, padding) = clip(boxes[2]);
	assert_eq!(scroller, padding, "a scroller's lines move under its edge");
}

#[test]
fn text_box_trim_cuts_only_the_outer_sides_of_a_paragraph() {
	let mut d = text_box_doc("trim-both cap alphabetic");
	let body = d.body();
	let text = "several words wrap onto more than one line here";
	let u = el(&mut d, body, Tag::Div, "u");
	d.append_text(u, text);
	let t = el(&mut d, body, Tag::Div, "t");
	d.append_text(t, text);
	for n in [u, t] {
		d.set_style(n, "width:80px");
	}
	d.flush();
	let m = metrics(&mut d, t);
	let (full_first, full_last) = baselines(&d, u);
	let (first, last) = baselines(&d, t);
	let lines = d
		.node(t)
		.layout
		.inline
		.as_ref()
		.unwrap()
		.paragraph
		.lines
		.len();
	assert!(lines >= 3, "{lines} lines");
	let start = full_first - m.cap_height;
	close(first, m.cap_height, "first baseline");
	close(last, full_last - start, "lines between keep their 20px");
	close(d.box_size(t).h, last, "bottom at the last baseline");
	close(d.box_size(u).h, (lines * 20) as f32, "untrimmed");
}

#[test]
fn text_box_trim_start_alone_keeps_the_bottom_leading() {
	let mut d = text_box_doc("trim-start cap");
	let body = d.body();
	let u = el(&mut d, body, Tag::Div, "u");
	d.append_text(u, "Hello");
	let t = el(&mut d, body, Tag::Div, "t");
	d.append_text(t, "Hello");
	d.flush();
	let m = metrics(&mut d, t);
	let (full, _) = baselines(&d, u);
	close(baselines(&d, t).0, m.cap_height, "baseline");
	close(d.box_size(t).h, 20.0 - (full - m.cap_height), "only the top is trimmed");
}

#[test]
fn text_box_edge_text_trims_only_half_leading() {
	let mut d = doc(
		".t{font:14px/20px sans-serif;text-box:trim-both text}.tight{font:14px/5px \
		 sans-serif;text-box:text}",
	);
	let body = d.body();
	let t = el(&mut d, body, Tag::Div, "t");
	d.append_text(t, "Hello");
	// A line box shorter than the content area grows to its edges.
	let tight = el(&mut d, body, Tag::Div, "tight");
	d.append_text(tight, "Hello");
	d.flush();
	let m = metrics(&mut d, t);
	for n in [t, tight] {
		close(d.box_size(n).h, m.ascent + m.descent, "the content area");
		close(baselines(&d, n).0, m.ascent, "baseline at the ascent");
	}
}

#[test]
fn text_box_trim_centers_an_icon_on_the_capitals() {
	let mut d = doc(
		".row{display:flex;align-items:center;gap:6px}.icon{width:13px;height:13px;flex:none}.\
		 t{font:14px/20px sans-serif;text-box:trim-both cap alphabetic}",
	);
	let body = d.body();
	let row = el(&mut d, body, Tag::Div, "row");
	let icon = el(&mut d, row, Tag::Div, "icon");
	let t = el(&mut d, row, Tag::Span, "t");
	d.append_text(t, "Settings");
	d.flush();
	let m = metrics(&mut d, t);
	close(d.box_size(row).h, 13.0, "the icon is the taller item");
	let icon_center = rect(&d, icon).y + 6.5;
	let baseline = rect(&d, t).y + baselines(&d, t).0;
	close(icon_center, baseline - m.cap_height * 0.5, "icon center on the cap band's");
}

#[test]
fn text_box_trim_edge_cases() {
	let mut d = doc(
		".t{font:14px/20px sans-serif;text-box:trim-both cap \
		 alphabetic}.ib{display:inline-block;width:10px;height:30px}.f{display:flex;font:14px/20px \
		 sans-serif;text-box:trim-both cap alphabetic}.b{height:10px}",
	);
	let body = d.body();
	// Nothing to trim.
	let empty = el(&mut d, body, Tag::Div, "t");
	// An atomic box on the first line overflows the trimmed top.
	let with_box = el(&mut d, body, Tag::Div, "t");
	let ib = el(&mut d, with_box, Tag::Span, "ib");
	d.append_text(with_box, "Hello");
	// Text right in a flex container is in an anonymous block that does not
	// trim (css-inline-3: no propagation through flex).
	let flex = el(&mut d, body, Tag::Div, "f");
	d.append_text(flex, "Hello");
	// Runs around a block child: the first trims its top, the last its bottom.
	let mixed = el(&mut d, body, Tag::Div, "t");
	d.append_text(mixed, "top");
	let block = el(&mut d, mixed, Tag::Div, "b");
	d.append_text(mixed, "bottom");
	d.flush();
	let m = metrics(&mut d, with_box);
	assert_eq!(d.box_size(empty).h, 0.0);
	close(d.box_size(with_box).h, m.cap_height, "trimmed to the root inline box's cap height");
	close(rect(&d, ib).y - rect(&d, with_box).y, m.cap_height - 30.0, "the box sticks out above");
	close(d.box_size(flex).h, 20.0, "untrimmed");
	let full = {
		let anon = &d.node(mixed).layout.anonymous;
		anon[1].origin[1] + anon[1].paragraph.lines[0].baseline
			- (anon[0].origin[1] + anon[0].paragraph.lines[0].baseline)
	};
	let first = d.node(mixed).layout.anonymous[0].paragraph.lines[0].baseline
		+ d.node(mixed).layout.anonymous[0].origin[1];
	close(first, m.cap_height, "the first run's top is trimmed");
	close(d.box_size(mixed).h, first + full, "the last run's bottom is trimmed");
	// A block put before the first run takes its first formatted line away.
	let untrimmed = {
		let anon = &d.node(flex).layout.anonymous[0];
		anon.origin[1] + anon.paragraph.lines[0].baseline
	};
	let before = d.create(Tag::Div);
	d.add_class(before, "b");
	let top = d.children(mixed)[0];
	d.insert_before(mixed, before, Some(top));
	d.flush();
	let anon = &d.node(mixed).layout.anonymous[0];
	close(anon.origin[1], 10.0, "below the new block");
	close(anon.paragraph.lines[0].baseline, untrimmed, "no longer trimmed");
	assert_eq!(d.node(block).layout.height, 10.0);
}

#[test]
fn align_content_shifts_a_block_containers_content() {
	let mut d = doc(
		".b{height:40px;font:14px/20px \
		 sans-serif}.c{align-content:center}.e{align-content:end}.s{align-content:space-between}.\
		 a{align-content:space-around}.m{height:auto;min-height:40px}.k{height:10px}",
	);
	let body = d.body();
	let text = |d: &mut Document, class: &str| {
		let n = el(d, body, Tag::Div, class);
		d.append_text(n, "Hello");
		n
	};
	let start = text(&mut d, "b");
	let center = text(&mut d, "b c");
	let end = text(&mut d, "b e");
	let between = text(&mut d, "b s");
	let around = text(&mut d, "b a");
	let min = text(&mut d, "b c m");
	// Block children move as one subject.
	let blocks = el(&mut d, body, Tag::Div, "b c");
	let first = el(&mut d, blocks, Tag::Div, "k");
	let second = el(&mut d, blocks, Tag::Div, "k");
	d.flush();
	let top = |d: &Document, n| {
		d.node(n)
			.layout
			.inline
			.as_ref()
			.expect("an IFC root")
			.origin[1]
	};
	assert_eq!(top(&d, start), 0.0);
	close(top(&d, center), 10.0, "center");
	close(top(&d, end), 20.0, "end");
	close(top(&d, between), 0.0, "space-between falls back to start");
	close(top(&d, around), 10.0, "space-around falls back to center");
	close(top(&d, min), 10.0, "centered in the min-height");
	assert_eq!(d.box_size(min).h, 40.0);
	close(rect(&d, first).y - rect(&d, blocks).y, 10.0, "first block");
	close(rect(&d, second).y - rect(&d, blocks).y, 20.0, "second block follows");
}

#[test]
fn align_content_overflow_is_safe_unless_unsafe() {
	let mut d = doc(
		".b{height:10px;font:14px/20px \
		 sans-serif}.c{align-content:center}.e{align-content:end}.sc{align-content:safe \
		 center}.uc{align-content:unsafe center}.ue{align-content:unsafe \
		 end}.a{align-content:space-evenly}",
	);
	let body = d.body();
	let text = |d: &mut Document, class: &str| {
		let n = el(d, body, Tag::Div, class);
		d.append_text(n, "Hello");
		n
	};
	let center = text(&mut d, "b c");
	let end = text(&mut d, "b e");
	let safe = text(&mut d, "b sc");
	let unsafe_center = text(&mut d, "b uc");
	let unsafe_end = text(&mut d, "b ue");
	let evenly = text(&mut d, "b a");
	d.flush();
	let top = |d: &Document, n| {
		d.node(n)
			.layout
			.inline
			.as_ref()
			.expect("an IFC root")
			.origin[1]
	};
	for (n, what) in
		[(center, "center"), (end, "end"), (safe, "safe center"), (evenly, "space-evenly")]
	{
		close(top(&d, n), 0.0, what);
	}
	close(top(&d, unsafe_center), -5.0, "unsafe center overflows both edges");
	close(top(&d, unsafe_end), -10.0, "unsafe end overflows the start");
}

#[test]
fn align_content_centers_trimmed_text_on_its_capitals() {
	let mut d = doc(
		".t{height:18px;font:12px/18px sans-serif;align-content:center;text-box:trim-both cap \
		 alphabetic}",
	);
	let body = d.body();
	let t = el(&mut d, body, Tag::Div, "t");
	d.append_text(t, "AB");
	d.flush();
	let m = metrics(&mut d, t);
	assert_eq!(d.box_size(t).h, 18.0, "the height holds");
	let (baseline, _) = baselines(&d, t);
	close(baseline - m.cap_height * 0.5, 9.0, "the cap band's middle is the box's");
}

/// Text lays out in the device px of the document's display, as Chrome
/// does under zoom-for-DSF: Geist 13px on 1.3 lines sits its baseline 12px
/// down at 1x and 12.5px down at 2x (ascent and descent rounded to whole
/// device px, the half-leading floored to one). Changing the viewport's
/// scale lays the text out again; returning to 1x restores it exactly.
#[test]
fn text_lays_out_in_device_px_of_the_viewport_scale() {
	let mut d = doc(".g{font:13px/1.3 Geist}");
	d.fonts
		.add_face(
			"Geist",
			&std::path::Path::new("../text/tests/fixtures").join("GeistVariable.ttf"),
			(100.0, 900.0),
			false,
		)
		.expect("the fixture face");
	let body = d.body();
	let g = el(&mut d, body, Tag::Div, "g");
	d.append_text(g, "Worked 12s");
	d.flush();
	let at_1x = (baselines(&d, g).0, rect(&d, g).h);
	assert_eq!(at_1x.0, 12.0);
	d.set_viewport(800.0, 600.0, 2.0);
	d.flush();
	assert_eq!(baselines(&d, g).0, 12.5);
	d.set_viewport(800.0, 600.0, 1.0);
	d.flush();
	assert_eq!((baselines(&d, g).0, rect(&d, g).h), at_1x);
}

/// Boxes quantize to Blink's `LayoutUnit` in device px (zoom-for-DSF): a
/// 10.005px tall box is 10px at 1x (1/64 px) but 10.0078125 at 2x (1/128
/// px). Changing the scale lays every box out again, back to 1x exactly.
#[test]
fn boxes_quantize_to_layout_units_of_the_device_px() {
	let mut d = doc(".a{height:10.005px}");
	let body = d.body();
	let a = el(&mut d, body, Tag::Div, "a");
	d.flush();
	assert_eq!(rect(&d, a).h, 10.0);
	d.set_viewport(800.0, 600.0, 2.0);
	d.flush();
	assert_eq!(rect(&d, a).h, 10.0078125);
	d.set_viewport(800.0, 600.0, 1.0);
	d.flush();
	assert_eq!(rect(&d, a).h, 10.0);
}

/// A disc marker sizes from its font's ascent in whole device px, as Blink's
/// `list_marker.cc` does under zoom-for-DSF: Geist 14.5px has a 15px ascent
/// at 1x (offset 10, bullet 5, 7px down) and 29 device px at 2x (offset 19,
/// bullet 10 device px, 15 device px down).
#[test]
fn disc_markers_size_in_device_px() {
	let mut d = doc("ul{padding-left:22px;font:14.5px Geist}");
	d.fonts
		.add_face(
			"Geist",
			&std::path::Path::new("../text/tests/fixtures").join("GeistVariable.ttf"),
			(100.0, 900.0),
			false,
		)
		.expect("the fixture face");
	let body = d.body();
	let ul = el(&mut d, body, Tag::Ul, "");
	let li = el(&mut d, ul, Tag::Li, "");
	d.append_text(li, "item");
	let marker_at = |d: &mut Document| {
		d.flush();
		let marker = d.children(li)[0];
		let l = &d.node(marker).layout;
		let symbol = l.symbol.expect("disc marker is a symbol");
		let ifc = d.node(li).layout.inline.as_ref().unwrap();
		let baseline = ifc.origin[1] + ifc.paragraph.lines[0].baseline;
		(l.x, baseline - l.y, symbol.rect.y, symbol.rect.w)
	};
	assert_eq!(marker_at(&mut d), (-18.0, 15.0, 7.0, 5.0));
	d.set_viewport(800.0, 600.0, 2.0);
	assert_eq!(marker_at(&mut d), (-17.5, 14.5, 7.5, 5.0));
}
