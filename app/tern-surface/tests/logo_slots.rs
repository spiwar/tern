//! A provider logo handed to a kit component (a button, a picker's tab
//! chips, a `tabs` strip) is fitted to the slot's size like any glyph: the
//! kit mounts its own `<svg>`, so the adopting kind has to fit it after the
//! mount or the logo keeps its viewBox size and spills over its neighbours.
//!
//! `provider:charm-hyper` is a 512-unit mark off the 16-unit grid (the
//! inline size `IconHandle::show` gives it).

use serde_json::json;

use crate::support::Pane;

const HUGE: &str = "provider:charm-hyper";

/// The kit's own icons (`svg[part="icon"]`) under node `el`, in document
/// order: a button's is its child, a tab's a grandchild.
fn slot_icons(pane: &Pane, el: &str) -> Vec<stencil_ui::NodeId> {
	let ui = &pane.app.ui;
	let mut todo = vec![pane.el(el).expect("host drawn")];
	let mut icons = Vec::new();
	let mut at = 0;
	while at < todo.len() {
		let node = todo[at];
		at += 1;
		if ui.attr(node, "part").and_then(|v| v.text()).as_deref() == Some("icon") {
			assert_eq!(ui.node(node).tag(), Some(stencil_ui::Tag::Svg), "the kit names its `<svg>`");
			icons.push(node);
		}
		todo.extend(ui.children(node).iter().copied());
	}
	assert!(!icons.is_empty(), "{el} holds a kit icon slot");
	icons
}

/// The first kit icon under node `el`.
fn slot_icon(pane: &Pane, el: &str) -> stencil_ui::NodeId {
	slot_icons(pane, el)[0]
}

#[test]
fn a_button_fits_a_provider_logo_to_its_icon_slot() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "b", "k": "button", "p": {"icon": HUGE, "text": "Charm"}})]);
	let svg = slot_icon(&pane, "b");
	let ui = &pane.app.ui;
	assert!(ui.has_class(svg, "ico"), "the logo is drawn in the slot's `.ico` sizing");
	assert!(ui.has_class(svg, "logo"));
	let size = ui.box_size(svg);
	assert_eq!([size.w, size.h], [14.0, 14.0], "`.sf-button > .ico`, not the 512-unit viewBox");
}

#[test]
fn a_tabs_strip_fits_a_provider_logo_to_its_tab_icon_slot() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "t", "k": "tabs", "p": {
		"active": "a",
		"items": [
			{"id": "a", "label": "Anthropic", "icon": HUGE},
			{"id": "b", "label": "Files", "icon": "folder"},
		],
	}})]);
	let svg = slot_icon(&pane, "t");
	let ui = &pane.app.ui;
	assert!(
		ui.has_class(svg, "ico") && ui.has_class(svg, "logo"),
		"the logo takes the slot's `.ico` sizing"
	);
	let size = ui.box_size(svg);
	assert_eq!([size.w, size.h], [16.0, 16.0], "the strip's `.ico` size, not the viewBox");
}

#[test]
fn picker_tab_chips_fit_a_provider_logo_to_their_chip_slot() {
	let mut pane = Pane::new();
	// More than four categories: the tab row becomes chips, the one shape
	// that draws a tab's icon.
	let tabs: Vec<_> = (0..5)
		.map(|i| {
			let icon = if i == 0 { json!(HUGE) } else { json!("grid") };
			json!({"id": format!("t{i}"), "label": format!("Category {i}"), "icon": icon})
		})
		.collect();
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
	["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Icons", "size": "lg", "layout": "rows", "focus": "scopes",
		"scopes": [{"id": "p0", "label": "Provider", "group": "Providers", "count": 1}],
		"scope": "p0", "tabs": tabs, "tab": "t0",
		"items": [{"id": "m", "label": "Model"}], "selected": "m",
	}}]]));
	pane.sync();
	let ui = &pane.app.ui;
	let tab = ui
		.query_all(".pk-tab")
		.expect("selector")
		.into_iter()
		.next()
		.expect("a tab chip");
	let svg = ui
		.children(tab)
		.iter()
		.copied()
		.find(|&c| ui.attr(c, "part").and_then(|v| v.text()).as_deref() == Some("icon"))
		.expect("a chip draws its icon");
	assert!(
		ui.has_class(svg, "ico") && ui.has_class(svg, "logo"),
		"the logo takes the chip's `.ico` sizing"
	);
	let size = ui.box_size(svg);
	assert_eq!([size.w, size.h], [15.0, 15.0], "`.pk-tab > .ico`, not the 512-unit viewBox");
}
