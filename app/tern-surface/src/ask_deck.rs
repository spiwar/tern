//! Plain presentation of omp's swipe-card asks. omp still owns the current
//! question, its answer buttons, and the replies those buttons send.

use stencil_term::{Document, Node};

use crate::props::Props;

/// The one question omp accepts a verdict for.
pub(crate) const CARD: &str = "omp.swipe.card";

/// The role the viewer styles instead of omp's deck chrome.
pub(crate) fn plain_role(role: &str) -> Option<&str> {
	match role {
		"omp.swipe.deck" => Some("omp.ask.deck"),
		CARD => Some("omp.ask.open"),
		"omp.swipe.title" => Some("omp.ask.legend"),
		"omp.swipe.done" => Some("omp.ask.deck.done"),
		"omp.swipe.done.tally" => Some("omp.ask.summary"),
		"omp.swipe.buttons" => Some("omp.ask.deck.buttons"),
		"omp.swipe.media" => Some("omp.ask.deck.media"),
		"omp.swipe.copy" => None,
		_ => Some(role),
	}
}

/// Deck-only decorations that take no space in a plain ask.
pub(crate) fn plain_hidden(role: &str) -> bool {
	matches!(
		role,
		"omp.swipe.next"
			| "omp.swipe.gone"
			| "omp.swipe.stamp"
			| "omp.swipe.done.title"
			| "omp.swipe.done.keys"
	)
}

/// The action's readable label, which omp puts before the shortcut in its
/// tooltip.
pub(crate) fn button_label<'a>(doc: &Document, node: &'a Node) -> Option<&'a str> {
	let parent = doc.get(node.parent()?)?;
	if Props(parent.props()).str("role") != Some("omp.swipe.buttons") {
		return None;
	}
	Props(node.props())
		.str("title")
		.map(stencil_kit::title_name)
}
