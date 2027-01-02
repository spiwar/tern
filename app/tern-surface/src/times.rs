//! When a message's footer shows: the line under a prompt or a finished
//! reply with its actions, the time and what the turn took
//! (`omp.user.tools`, `omp.turn.usage`).
//!
//! A mouse hovers the message for it. A finger, which hovers nothing, taps
//! the message: its footer shows until another tap on it or elsewhere in the
//! transcript ([`tap`]). [`MessageTimes`], the host's setting, keeps the last
//! exchange's or every footer on screen besides.
//!
//! DOM: `.sf-told` on the messages tapped or last ([`sync`]), `.sf-times` on
//! the regions for every message; `omp-transcript.css` draws both.

use stencil_i18n::tr;
use stencil_term::{
	Document,
	surface::part::{self, Chat},
};
use stencil_ui::{Document as UiDocument, Event, NodeId};

use crate::{
	fold, select,
	view::{Cx, State, click_selected},
};

/// Which messages show their footer without being pointed at
/// ([`crate::Env::times`]).
#[derive(
	Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum MessageTimes {
	/// None: a hover or a tap shows a message's.
	#[default]
	OnDemand,
	/// The last prompt and the reply that answered it.
	Latest,
	/// Every message.
	Always,
}

impl MessageTimes {
	/// Every choice, in the picker's order.
	pub const ALL: [Self; 3] = [Self::OnDemand, Self::Latest, Self::Always];

	/// The name users see.
	pub fn label(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::OnDemand => tr!("times.on_demand"),
			Self::Latest => tr!("times.latest"),
			Self::Always => tr!("times.always"),
		}
	}

	/// The class the regions carry for it.
	pub(crate) const fn class(self) -> Option<&'static str> {
		match self {
			Self::OnDemand | Self::Latest => None,
			Self::Always => Some("sf-times"),
		}
	}
}

/// The messages whose footer shows ([`State`]'s `chrome.told`).
#[derive(Default)]
pub struct Told {
	/// The message a finger tapped.
	tapped: Option<String>,
	/// The elements carrying `.sf-told`.
	els:    Vec<NodeId>,
}

/// A click in `main` that nothing in it took. A finger's shows the footer of
/// the message it landed on in place of the one tapped before, and hides it
/// when that is the same one or it landed on none.
pub fn tap(st: &mut State, ui: &UiDocument, ev: &Event) {
	if !ui.direct(ev.pointer) || click_selected(ui) || ui.closest(ev.target, "button").is_some() {
		return;
	}
	let hit = select::message(ui, ev.target)
		.and_then(|el| Some(ui.attr(el, "data-id")?.text()?.into_owned()));
	let told = &mut st.chrome.told;
	let next = hit.filter(|id| told.tapped.as_ref() != Some(id));
	if told.tapped != next {
		told.tapped = next;
		st.dirty = true;
	}
}

/// Marks the mounted messages whose footer shows. Returns whether the DOM
/// changed.
pub fn sync(cx: &mut Cx<'_>) -> bool {
	let latest = match cx.env.times {
		MessageTimes::Latest => latest(cx.doc()),
		MessageTimes::OnDemand | MessageTimes::Always => [None; 2],
	};
	let told = &cx.st.chrome.told;
	let mut els = Vec::new();
	for id in latest.into_iter().chain([told.tapped.as_deref()]).flatten() {
		if let Some(m) = cx.st.nodes.get(id)
			&& !els.contains(&m.el)
		{
			els.push(m.el);
		}
	}
	if els == told.els {
		return false;
	}
	for &el in &told.els {
		if !els.contains(&el) && cx.ui.contains(el) {
			cx.ui.remove_class(el, "sf-told");
		}
	}
	for &el in &els {
		cx.ui.add_class(el, "sf-told");
	}
	cx.st.chrome.told.els = els;
	true
}

/// The last prompt and the last reply after it with a footer.
fn latest(doc: &Document) -> [Option<&str>; 2] {
	let Some(main) = doc.get("main") else {
		return [None; 2];
	};
	let mut reply = None;
	for node in main.children().iter().rev().filter_map(|id| doc.get(id)) {
		match part::chat(node) {
			Some(Chat::Prompt) => return [Some(node.id()), reply],
			Some(Chat::Reply) if reply.is_none() && doc.children(node).any(fold::footer) => {
				reply = Some(node.id());
			},
			_ => {},
		}
	}
	[None, reply]
}
