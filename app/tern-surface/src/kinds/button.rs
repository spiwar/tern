//! Buttons (`docs/src/elements/input.md`): `button`, a labeled push button
//! with an optional icon and keycaps, in four variants and two sizes.
//!
//! The canonical kit [`Button`] is mounted into the node's own element
//! ([`Button::mount_into`], `bare` so the surface skin is the only one) with
//! its label/keycap slots: `button.sf.sf-button[data-variant=default|primary|
//! quiet|danger][data-size=md|sm][.on][.disabled][.busy][.only-ic]
//! (aria-pressed, aria-disabled, aria-busy) > [svg.ico |
//! span.sf-btn-ic > span.sf-orbit > i, span.sf-btn-label,
//! span.sf-kbd.kbds > span.kbd…]`, each part present only when it shows
//! something; busy draws the ring in the icon's place (before the label when
//! there is no icon).
//!
//! A click sends the node's `actions.click`, else `click`; disabled and busy
//! buttons send nothing (the view's common actions, [`sends`]). Like `el`
//! controls a button is pointer-only: a press never takes focus, so keys stay
//! with the program (`keys` shows which). Without a `title` the tooltip is
//! the label and its keycaps (`"Refresh  R"`, [`tooltip`]); a `disabled`
//! reason string wins over both. [`draw`] is shared with table button cells.

use stencil_kit::{Button, Kbds};
use stencil_term::Node;
use stencil_ui::{Document, EventKind, NodeId, PointerButton, Tag};
use tern_icons::Icon;

use crate::{
	icons,
	kinds::chips,
	props::Props,
	view::{Cx, Mounted, Pass, State},
};

/// What a button shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Look<'a> {
	/// The label (empty: icon-only).
	pub text:     &'a str,
	/// The leading icon.
	pub icon:     Option<Icon>,
	/// Key names drawn as keycaps after the label.
	pub keys:     Vec<&'a str>,
	/// `default`, `primary`, `quiet` or `danger`.
	pub variant:  &'static str,
	/// `md` or `sm`.
	pub size:     &'static str,
	/// Pressed (a toggle that is on).
	pub on:       bool,
	/// Dimmed and inert.
	pub disabled: bool,
	/// Working: a ring in the icon's place, inert.
	pub busy:     bool,
}

impl<'a> Look<'a> {
	/// Reads a button's props (the `button` kind's, or a table button cell's);
	/// unknown variants and sizes read as the defaults.
	pub fn from_props(p: Props<'a>) -> Self {
		Self {
			text:     p.str("text").unwrap_or_default(),
			icon:     p.str("icon").and_then(icons::named),
			keys:     p
				.arr("keys")
				.iter()
				.filter_map(serde_json::Value::as_str)
				.collect(),
			variant:  match p.str("variant") {
				Some("primary") => "primary",
				Some("quiet") => "quiet",
				Some("danger") => "danger",
				_ => "default",
			},
			size:     if p.str("size") == Some("sm") {
				"sm"
			} else {
				"md"
			},
			on:       p.flag("on"),
			disabled: disabled(p).is_some(),
			busy:     p.flag("busy"),
		}
	}

	/// Whether a click sends nothing.
	pub const fn inert(&self) -> bool {
		self.disabled || self.busy
	}
}

/// The `disabled` prop: `Some("")` for `true`, `Some(reason)` for a
/// non-empty reason string, `None` when enabled.
pub fn disabled(p: Props<'_>) -> Option<&str> {
	match p.get("disabled")? {
		serde_json::Value::Bool(true) => Some(""),
		serde_json::Value::String(reason) if !reason.is_empty() => Some(reason),
		_ => None,
	}
}

/// The tooltip of a button showing `look`: the disabled `reason`, else its
/// `title`, else its label and keycaps (`"Refresh  R"`, which the tooltip
/// draws as keycaps); `None` when there is nothing to say.
pub fn tooltip(look: &Look<'_>, title: Option<&str>, reason: Option<&str>) -> Option<String> {
	if let Some(reason) = reason.filter(|r| !r.is_empty()) {
		return Some(reason.to_owned());
	}
	if let Some(title) = title {
		return Some(title.to_owned());
	}
	if look.keys.is_empty() {
		return None;
	}
	Some(format!("{}  {}", look.text, stencil_kit::named_chord(&look.keys)))
}

/// The tooltip of `button` node `node` ([`tooltip`]).
pub fn node_tooltip(node: &Node) -> Option<String> {
	let p = Props(node.props());
	tooltip(&Look::from_props(p), p.str("title"), disabled(p))
}

/// The act a click on `button` node `node` sends: its `actions.click`, else
/// `click`; `None` while disabled or busy.
pub fn sends(node: &Node) -> Option<String> {
	let p = Props(node.props());
	if Look::from_props(p).inert() {
		return None;
	}
	Some(
		p.obj("actions")
			.and_then(|a| a.str("click"))
			.unwrap_or("click")
			.to_owned(),
	)
}

/// What a drawn button keeps between passes: the keys drawn into its slot
/// and the busy ring's node.
#[derive(Default)]
pub(super) struct Btn {
	/// The key names drawn.
	keys:         Vec<String>,
	/// Whether [`Kbds`] has been attached to the keys slot.
	kbd_attached: bool,
	/// The busy ring holder, while busy.
	orbit:        Option<NodeId>,
}

/// The kit props of a button showing `look`, with `title` as its tooltip.
fn props(look: &Look<'_>, title: Option<String>) -> Button {
	let button = Button::default()
		.label(look.text)
		.label_slot(true)
		.keys_slot(true)
		.bare(true)
		.icon(if look.busy { None } else { look.icon })
		.accent(look.variant == "primary")
		.quiet(look.variant == "quiet")
		.danger(look.variant == "danger")
		.sm(look.size == "sm")
		.on(look.on)
		.disabled(look.disabled)
		.busy(look.busy);
	match title {
		Some(title) => button.title(title),
		None => button,
	}
}

/// Builds or patches a `button` node on the kit's retained [`Button`].
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	let el = m.el;
	if pass.first {
		// Pointer-only: the press leaves focus where it is.
		cx.on(el, EventKind::PointerDown, |_: &mut State, _ui, ev| {
			if ev.button == PointerButton::Primary {
				ev.keep_focus();
			}
		});
		// An inert button's click goes nowhere: not to a row or head around it.
		cx.on(el, EventKind::Click, move |_: &mut State, ui, ev| {
			if ui.has_class(el, "disabled") || ui.has_class(el, "busy") {
				ev.stop();
			}
		});
	}
	let p = Props(node.props());
	let mut look = Look::from_props(p);
	let title = if cx.env.plain_ask
		&& let Some(label) = crate::ask_deck::button_label(cx.doc(), node)
	{
		look.text = label;
		look.icon = None;
		None
	} else {
		tooltip(&look, p.str("title"), disabled(p))
	};
	sync(cx.ui, el, &look, title, m.state::<Btn>(), pass.first);
}

/// Draws `look` into button element `el` (see the module docs for the DOM;
/// `el`'s title and handlers are the caller's). Shared with table button
/// cells, which build the element fresh.
pub fn draw(ui: &mut Document, el: NodeId, look: &Look<'_>) {
	// Drawn again (a kept bar button whose action changed): patch, with the
	// slots it drew last time.
	let first = ui.component_state::<Button>(el).is_none();
	let mut b = ui.take_state::<Btn>(el).unwrap_or_default();
	sync(ui, el, look, None, &mut b, first);
	ui.set_state(el, b);
}

/// Mounts or patches the kit button and the surface-owned slots. Mounting
/// names `el` `sf-button`, as the sheets expect: a node's button has it from
/// the walk already, but one drawn into a kind's own element (a table cell, a
/// bar, a menu's trigger) has only this.
pub(super) fn sync(
	ui: &mut Document,
	el: NodeId,
	look: &Look<'_>,
	title: Option<String>,
	b: &mut Btn,
	first: bool,
) {
	let button = props(look, title);
	if first {
		ui.add_class(el, "sf-button");
		button.mount_into(ui, el);
	} else {
		ui.patch_component::<Button>(el, button);
	}
	ui.set_attr(el, "data-variant", look.variant);
	ui.set_attr(el, "data-size", look.size);
	ui.toggle_class(el, "disabled", look.disabled);
	ui.toggle_class(el, "only-ic", look.text.is_empty() && look.keys.is_empty());
	let part = |ui: &Document, n: NodeId| {
		ui.attr(n, "part")
			.and_then(|v| v.text())
			.map(|v| v.into_owned())
	};
	let children = ui.children(el).to_vec();
	let parts: Vec<Option<String>> = children.iter().map(|&n| part(ui, n)).collect();
	let named = |name: &str| parts.iter().position(|p| p.as_deref() == Some(name));
	for (i, &child) in children.iter().enumerate() {
		if parts[i].as_deref() == Some("icon") {
			chips::fit_icon(ui, child);
		}
	}
	let label = named("label").map(|i| children[i]);
	if let Some(label) = label {
		ui.add_class(label, "sf-btn-label");
		if !first {
			ui.set_text(label, look.text);
		}
	}
	if let Some(slot) = named("keys").map(|i| children[i]) {
		let want: Vec<String> = look.keys.iter().map(|&k| k.to_owned()).collect();
		if b.keys != want {
			if !look.keys.is_empty() || b.kbd_attached {
				if !b.kbd_attached {
					ui.attach_component::<Kbds>(slot, Kbds::default());
					b.kbd_attached = true;
				}
				ui.patch_component::<Kbds>(slot, Kbds::default().named_keys(&look.keys));
			}
			b.keys = want;
		}
		ui.toggle_class(slot, "sf-kbd", !look.keys.is_empty());
	}
	// The ring shows in the icon's place while busy.
	if look.busy {
		if b.orbit.is_none_or(|n| !ui.contains(n)) {
			let holder = ui.create(Tag::Span);
			ui.add_class(holder, "sf-btn-ic");
			ui.set_attr(holder, "aria-hidden", "true");
			let ring = ui.create(Tag::Span);
			ui.add_class(ring, "sf-orbit");
			let dot = ui.create(Tag::I);
			ui.append(ring, dot);
			ui.append(holder, ring);
			ui.insert_before(el, holder, label);
			b.orbit = Some(holder);
		}
	} else if let Some(node) = b.orbit.take()
		&& ui.contains(node)
	{
		ui.remove(node);
	}
}
