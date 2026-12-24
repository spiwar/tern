//! `finish_layout`'s rounds: a fit that stages a write reads its layout in
//! another round of the same frame, so only the settled layout is painted.

use stencil_ui::{Document, Tag};

#[test]
fn a_staged_write_laid_out_by_a_later_read_still_gets_its_round() {
	let mut doc = Document::new();
	doc.set_viewport(400.0, 300.0, 1.0);
	let body = doc.body();
	let bar = doc.create(Tag::Div);
	doc.append(body, bar);
	doc.set_style(bar, "width:120px;height:20px");
	doc.begin_layout_batch();
	doc.finish_layout(|_| {});
	let mut staged = false;
	let mut measured = None;
	doc.begin_layout_batch();
	doc.finish_layout(|doc| {
		// A file toolbar's measure: widen, read the width next round, restore.
		if measured.is_none() {
			if staged {
				measured = Some(doc.box_size(bar).w);
				doc.set_style(bar, "width:120px;height:20px");
			} else {
				doc.set_style(bar, "width:300px;height:20px");
				staged = true;
			}
		}
		// A later fit reading geometry lays the write out at once.
		doc.rect(body);
	});
	assert_eq!(measured, Some(300.0), "the staged write was read in the same frame");
	assert_eq!(doc.box_size(bar).w, 120.0, "the measuring width is not what paints");
}

#[test]
fn a_six_stage_fit_converges_within_one_frame() {
	let mut doc = Document::new();
	doc.set_viewport(400.0, 300.0, 1.0);
	let body = doc.body();
	let bar = doc.create(Tag::Div);
	doc.append(body, bar);
	doc.set_style(bar, "width:100px;height:20px");
	doc.begin_layout_batch();
	doc.finish_layout(|_| {});

	// Six sequential stages (e.g. pane resize -> measure -> merge -> cut ->
	// finish measure -> refit facts) must settle inside one frame without
	// painting an intermediate width or waking another frame.
	let widths = [320.0_f32, 260.0, 210.0, 180.0, 140.0, 120.0];
	let mut stage = 0usize;
	doc.begin_layout_batch();
	doc.finish_layout(|doc| {
		if let Some(&target) = widths.get(stage) {
			doc.set_style(bar, format!("width:{target}px;height:20px"));
			stage += 1;
		}
	});
	assert_eq!(stage, widths.len(), "every stage ran in the same frame");
	assert_eq!(doc.box_size(bar).w, 120.0, "the final settled width paints");
	assert_eq!(doc.app_wake(), None, "a converged multi-stage fit requests no extra frame");
}

#[test]
fn an_oscillating_fit_yields_and_requests_another_frame() {
	let mut doc = Document::new();
	doc.set_viewport(400.0, 300.0, 1.0);
	let body = doc.body();
	let bar = doc.create(Tag::Div);
	doc.append(body, bar);
	doc.set_style(bar, "width:100px;height:20px");
	doc.begin_layout_batch();
	doc.finish_layout(|_| {});

	let mut calls = 0usize;
	doc.begin_layout_batch();
	doc.finish_layout(|doc| {
		calls += 1;
		let next = if calls.is_multiple_of(2) {
			100.0
		} else {
			200.0
		};
		doc.set_style(bar, format!("width:{next}px;height:20px"));
	});
	assert_eq!(doc.app_wake(), Some(doc.now), "yielding requests another frame at doc.now");
}
