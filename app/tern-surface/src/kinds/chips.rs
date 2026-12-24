//! Small inline kinds (`docs/src/elements/data.md`).
//!
//! `badge` (a tone-tinted pill), `kbd` (keycaps with platform glyphs, `⌃O`)
//! and `icon` (a named icon from Tern's set), plus the icon and keycap
//! helpers other kinds share.
//!
//! DOM: `span.sf-badge[data-tone]` with its text; `span.sf-kbd(role=img,
//! aria-label="Control O") > span.kbd…`; `span.sf-icon > svg.ico`. On a
//! phone a `kbd` with a click action is a button showing what it does
//! (`.sf-kbd-tap`: Send's arrow for ⏎, else a chevron) and one without is
//! hidden (`.sf-phone-hint`), as a touch screen has no keys to press.

use stencil_icons::{IconHandle, IconSet, IconStyle};
use stencil_kit::{Badge, Kbds, spoken_key};
use stencil_term::{Kind, Node};
use stencil_ui::{Document, NodeId, css::Property};
use tern_icons::Icon;

use crate::{
	files, icons,
	props::Props,
	view::{Cx, Mounted, Pass},
};

/// Builds or patches a chip kind.
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	let p = Props(node.props());
	let ui = &mut *cx.ui;
	match node.kind() {
		Kind::Badge => {
			let text = p.str("text").unwrap_or_default();
			if pass.first {
				ui.attach_component::<Badge>(m.el, ());
			}
			ui.patch_component::<Badge>(m.el, text);
		},
		Kind::Kbd => {
			let keys: Vec<&str> = p
				.arr("keys")
				.iter()
				.filter_map(serde_json::Value::as_str)
				.collect();
			// A phone has no keys to press: a keycap that is a button (omp's
			// Send) shows what it does, one that only names a key hides.
			let tap = p.obj("actions").and_then(|a| a.str("click")).is_some();
			let phone = cx.env.phone;
			ui.toggle_class(m.el, "sf-phone-hint", phone && !tap);
			ui.toggle_class(m.el, "sf-kbd-tap", phone && tap);
			if phone && tap {
				let icon = if keys == ["enter"] {
					Icon::Send
				} else {
					Icon::ChevR
				};
				set_icon(ui, m.el, Some(icon));
			} else {
				// The kit `Kbds` owner keeps the caps and patches them in
				// place: only a changed chord rebuilds. An alternate glyph
				// (the phone's substitute button, `set_icon`) may have
				// replaced the caps since the chord was built, so re-adopt
				// the owner when they are gone — the retained chord must not
				// hide the rebuild.
				let caps_gone =
					!keys.is_empty() && !ui.children(m.el).iter().any(|&c| ui.has_class(c, "kbd"));
				if pass.first || caps_gone {
					set_icon(ui, m.el, None);
					ui.attach_component::<Kbds>(m.el, Kbds::default());
				}
				ui.patch_component::<Kbds>(m.el, Kbds::default().named_keys(&keys));
			}
			if p.str("aria").is_none() {
				let spoken = keys
					.iter()
					.map(|k| spoken_key(k))
					.collect::<Vec<_>>()
					.join(" ");
				// The phone's button says what it does: its title's words
				// before the shortcut (`Send  ⏎`).
				let label = match p
					.str("title")
					.map(|t| t.split("  ").next().unwrap_or(t).trim())
				{
					Some(t) if phone && tap && !t.is_empty() => t.to_owned(),
					_ => spoken,
				};
				ui.set_attr(m.el, "role", if phone && tap { "button" } else { "img" });
				ui.set_attr(m.el, "aria-label", label);
			}
		},
		Kind::Icon => {
			let icon = p.str("name").and_then(icons::named);
			files::mark_entry(ui, m.el, icon);
			set_icon(ui, m.el, icon);
			if p.str("aria").is_none() {
				ui.set_attr(m.el, "aria-hidden", "true");
			} else {
				ui.remove_attr(m.el, "aria-hidden");
			}
		},
		_ => {},
	}
}

/// Replaces `holder`'s children with `icon` (decorative), or empties it.
/// When it already holds just an icon, keep its element and, for the same
/// glyph, its painter as well.
pub fn set_icon(ui: &mut Document, holder: NodeId, icon: Option<Icon>) {
	#[derive(Clone, Copy, PartialEq, Eq, Hash)]
	struct IconSlot;
	if ui
		.children(holder)
		.iter()
		.any(|&c| IconHandle { root: c }.current(ui).is_none())
	{
		for c in ui.children(holder).to_vec() {
			if (IconHandle { root: c }).current(ui).is_none() {
				ui.remove(c);
			}
		}
	}
	ui.reconcile_children(
		holder,
		icon.map(|ic| (holder, IconSlot, ic)),
		|doc, parent, _, &ic| append_icon(doc, parent, ic),
		|doc, svg, _, &ic| patch_icon_node(doc, svg, ic),
	);
}

/// Patches an already-mounted icon `<svg>` node in place to display `icon`.
pub fn patch_icon_node(ui: &mut Document, svg: NodeId, icon: Icon) {
	let handle = IconHandle { root: svg };
	if let Some(current) = handle.current(ui) {
		if current != icon.any() {
			handle.show(ui, icon);
			fit_icon(ui, svg);
		} else if !ui.has_class(svg, "ico") {
			fit_icon(ui, svg);
		}
		ui.set_attr(svg, "aria-hidden", "true");
	}
}

/// Appends `icon` to `parent` as decoration (`aria-hidden`). Needs only the
/// document, so a keyed row's mount builds it too.
///
/// A logo (a model provider's, `provider:<id>`) mounts at its viewBox size;
/// here it takes `.ico` (and `.logo`) without that size, so the slot's icon
/// rule fits it like any icon instead of letting it spill over the text.
pub fn append_icon(ui: &mut Document, parent: NodeId, icon: Icon) -> NodeId {
	let svg = IconHandle::mount(icon, ui, parent).root;
	fit_icon(ui, svg);
	ui.set_attr(svg, "aria-hidden", "true");
	svg
}

/// Apply the surface slot's sizing after `IconHandle::show` (also during
/// mount): a mark off the 16-unit grid takes its viewBox size inline and no
/// `.ico`, which no slot rule can size, so it spills over its neighbours.
///
/// A kit component mounts its own icon ([`stencil_kit::decorative_icon`]),
/// so the kinds that hand one a logo adopt it here: every icon a slot holds
/// is drawn at the slot's size, whatever mounted it. What the painter holds
/// decides, not the classes, so fitting an already fitted icon changes
/// nothing (a redraw must not churn the classes it settled on).
pub(crate) fn fit_icon(ui: &mut Document, svg: NodeId) {
	let logo = IconHandle { root: svg }.current(ui).is_some_and(|icon| {
		icon.style() != IconStyle::Stroke && [icon.size().w, icon.size().h] != [16.0, 16.0]
	});
	ui.toggle_class(svg, "logo", logo);
	ui.add_class(svg, "ico");
	if logo {
		ui.style(svg).clear(Property::Width).clear(Property::Height);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn swapping_a_glyph_and_a_logo_keeps_the_slot_size_and_decorative_svg() {
		let mut ui = Document::new();
		assert!(
			ui.add_sheet("slot.css", ".ico { display: block; width: 12px; height: 12px }")
				.is_empty()
		);
		ui.set_viewport(100.0, 100.0, 1.0);
		let holder = ui.body();
		set_icon(&mut ui, holder, Some(Icon::Folder));
		let svg = ui.children(holder)[0];
		for icon in [Icon::ProviderAnthropic, Icon::ProviderAnthropic, Icon::File] {
			set_icon(&mut ui, holder, Some(icon));
			ui.update(ui.now);
			assert_eq!(ui.children(holder), &[svg]);
			assert_eq!(ui.has_class(svg, "logo"), icon == Icon::ProviderAnthropic);
			assert_eq!([ui.box_size(svg).w, ui.box_size(svg).h], [12.0, 12.0]);
			assert_eq!(
				ui.attr(svg, "aria-hidden")
					.and_then(|a| a.text())
					.as_deref(),
				Some("true")
			);
		}
		set_icon(&mut ui, holder, None);
		assert!(ui.children(holder).is_empty());
	}
}
