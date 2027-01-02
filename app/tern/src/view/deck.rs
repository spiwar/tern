//! The Deck icon: a tab's icon as a small stack of app-icon cards, one per
//! pane.
//!
//! Each card is its program's full-color app icon, or a blank tile wearing
//! its session's icon when the program titles it in the card form (an omp
//! session's `🧪 FLAKY: …`, [`crate::session::mark`]); text set beside a
//! deck leaves that icon out ([`Deck::beside`]).
//!
//! Reusable: the tab bar, the vertical tab list, the palette's pane rows (one
//! tile each, [`Deck::pane`]), the peek thumbnails and a parked pane's card
//! with no picture all mount decks through [`mount`]; a text-only tab leads
//! its title with one icon per block, flat ([`face`]), as a parked pane's
//! card heads its index.
//!
//! **Catalog.** [`Program::icon`] gives every program its app icon: an
//! Apple-style squircle with its own colors, artwork and lighting
//! (`app/tern-icons/svg/tile-*`, made by `tools/icons/tiles.ts`); the card
//! adds the shadow it sits on and its state badges (`styles/deck.css`). A
//! plugin (`tern.chrome.program_icon`) or the `program_icons` setting may
//! choose another icon for a program ([`Card::icon`]); every icon carries
//! its program's key as `data-program` for plugin CSS ([`marked`]).
//!
//! **Composition.** One pane: a single centered tile. Two or more: the
//! focused leaf's tile ([`Tab::focused_leaf`]) in front and up to two more
//! behind it, stepping
//! away and shrinking ([`MAX_CARDS`] show). The stack follows the tab's
//! top split: side-by-side panes peek out to the right (`.row`), stacked
//! panes peek out above (`.col`).
//!
//! **Motion and state.** Tiles are keyed by pane. A card for a new pane
//! (a split) slides in from the split's
//! side, a closed pane's card slides out, and cards whose depth changed
//! glide to their new place. Every tile and face carries its own pane's
//! [`Mark`], one state at a time: what its program says it is doing, else
//! what happened there out of sight. A finish shows until the pane is seen,
//! however long its program goes on reporting it. A flat face is a
//! monochrome symbol that a mark recolors (a color emoji drawn in one ink
//! by CSS `filter: monochrome()`, which Tern registers
//! ([`super::monochrome`]), as a monochrome font would); a full-color tile
//! wears the mark as a badge on its corner. A mark that changes on a mounted
//! icon eases in; newly mounted icons show theirs at rest.

use stencil_i18n::tr;
use stencil_term::status::State;
use stencil_ui::{
	AttrValue, Document, ExitTransition, NodeId, PatchChild, Sheet, Tag,
	css::{Keyword, Length, Property},
	sheet, ui,
};
use tern_icons::Icon;

use super::Tern;
use crate::{
	layout::{Axis, Node},
	program::Program,
	session::{Alert, Pane, Session, Tab, mark::Glyph},
};

pub(in crate::view) const DECK: Sheet = sheet!("../../styles/deck.css", filter = "monochrome");

/// Cards drawn; a tab with more panes shows its first three.
pub const MAX_CARDS: usize = 3;

/// How much of a text face its session icon's ink spans (the longer side;
/// [`fit_faces`]): what a program's symbol inks of its face, so every icon
/// in a tab stands as large as the others.
const FACE_INK: f32 = 0.78;

/// What a pane's icon says about it, most pressing first: an icon shows
/// one at a time ([`Mark::of`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mark {
	/// It waits on you: its program says it is blocked, or asked for input
	/// out of sight.
	Waiting,
	/// Its program says it failed, or something failed out of sight: a
	/// command, an exit.
	Failed,
	/// It works: its program says so (OSC 7501, or `OSC 9;4` progress
	/// standing in), or runs a command that reports neither
	/// ([`Pane::busy`]).
	Working,
	/// Its program says it finished a piece of work, or something finished
	/// out of sight: a long command.
	Done,
	/// It rang the bell out of sight.
	Bell,
}

impl Mark {
	/// Pane `p`'s mark: what it is doing now (what its program says, else
	/// whether a command runs), and what happened there that nobody has seen
	/// yet ([`Pane::alert`]), the more pressing of the two. A finish or a
	/// failure its program reports holds while it says so, in sight or not;
	/// one left from before the last shell prompt is old news, which the
	/// alert carries until seen.
	pub fn of(p: &Pane) -> Option<Self> {
		Self::reported(p).into_iter().chain(Self::alert(p)).min()
	}

	/// Pane `p`'s mark on its card: [`Self::of`], but a finish marks it only
	/// while nobody has seen it ([`Pane::alert`]). One its program merely still
	/// reports is old news, and hides no bell.
	fn for_card(p: &Pane) -> Option<Self> {
		Self::reported(p)
			.filter(|&m| m != Self::Done)
			.into_iter()
			.chain(Self::alert(p))
			.min()
	}

	/// The folded composer keeps a reported success and dismisses a seen
	/// failure.
	pub(super) fn for_composer(p: &Pane) -> Option<Self> {
		Self::reported(p)
			.filter(|&m| m != Self::Failed || !p.signals.failure_seen)
			.into_iter()
			.chain(Self::alert(p))
			.min()
	}

	fn reported(p: &Pane) -> Option<Self> {
		p.with_screen_summary(|s| match s.status.map(|(state, _)| state) {
			Some(State::Blocked) => Some(Self::Waiting),
			Some(State::Error) if s.status_reported => Some(Self::Failed),
			Some(State::Done) if s.status_reported => Some(Self::Done),
			_ => None,
		})
		.or_else(|| p.busy().then_some(Self::Working))
	}

	fn alert(p: &Pane) -> Option<Self> {
		p.signals.alert.map(|alert| match alert {
			Alert::Waiting => Self::Waiting,
			Alert::Failed | Alert::Exited(_) => Self::Failed,
			Alert::Done(status) if status != 0 => Self::Failed,
			Alert::Done(_) | Alert::Finished => Self::Done,
			Alert::Bell => Self::Bell,
		})
	}

	/// Its `data-st` value (`deck.css`).
	pub const fn key(self) -> &'static str {
		match self {
			Self::Waiting => "waiting",
			Self::Failed => "failed",
			Self::Working => "working",
			Self::Done => "done",
			Self::Bell => "bell",
		}
	}

	/// Its words with a capital, for a line of its own (a tooltip, a card).
	pub fn sentence(self) -> String {
		let label = self.label();
		let mut chars = label.chars();
		chars
			.next()
			.map_or_default(|c| c.to_uppercase().chain(chars).collect())
	}

	/// Its words, as an accessible name adds them.
	pub fn label(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Waiting => tr!("stage.deck.waiting_for_you"),
			Self::Failed => tr!("stage.deck.failed"),
			Self::Working => tr!("stage.deck.working"),
			Self::Done => tr!("stage.deck.finished"),
			Self::Bell => tr!("stage.deck.rang_the_bell"),
		}
	}
}

/// One card: a pane and what runs in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Card {
	/// The pane.
	pub pane:    u64,
	/// Its program, whose app icon the card is.
	pub program: Program,
	/// The icon a plugin or the `program_icons` setting chose for its
	/// program ([`Session::program_icon`]), worn in place of the program's
	/// own.
	pub icon:    Option<Icon>,
	/// Its session's icon ([`Pane::mark`]), worn in place of its program's
	/// (and of [`Self::icon`]).
	pub glyph:   Option<Glyph>,
	/// What its icon says about the pane ([`Mark::of`]), a finish only until
	/// it is seen. `None` where the surface around it says that already.
	pub mark:    Option<Mark>,
	/// Its [`Mark::Working`] is a command that runs without its program
	/// saying it works ([`Pane::busy`] alone: an editor, a shell over SSH,
	/// a server): the mark shows still (`data-still`, `deck.css`), as
	/// nothing about it changes while it runs.
	pub still:   bool,
}

impl Card {
	/// Pane `p`'s card in session `s`.
	pub fn of(s: &Session, p: &Pane) -> Self {
		let program = Program::of(p);
		Self {
			pane: p.id,
			program,
			icon: s.program_icon(p, program),
			glyph: p.mark().map(|m| m.icon),
			mark: Mark::for_card(p),
			still: !p.working(),
		}
	}

	/// `text` set beside this card: without the session icon heading it,
	/// which the card already wears (`🧪 FLAKY: …` reads `FLAKY: …`).
	pub fn beside(&self, mut text: String) -> String {
		let rest = self
			.glyph
			.and_then(|g| text.strip_prefix(g.as_str())?.strip_prefix(' '))
			.map(str::len);
		if let Some(rest) = rest {
			text.drain(..text.len() - rest);
		}
		text
	}
}

/// A tab's cards, the focused pane first, and how its panes are split.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Deck {
	/// Cards front to back.
	pub cards: Vec<Card>,
	/// The axis of the tab's top split (`None`: a single pane).
	pub axis:  Option<Axis>,
	/// How many pictures in picture float over it (a corner mark).
	pub pips:  usize,
}

impl Deck {
	/// Tab `tab`'s deck: its [focused leaf](Tab::focused_leaf), then the
	/// other leaves in reading order (its `PiPs` are the corner mark).
	pub fn of(s: &Session, tab: &Tab) -> Self {
		let lead = tab.focused_leaf();
		let rest = tab.root.leaves().into_iter().filter(|&id| id != lead);
		let cards = std::iter::once(lead)
			.chain(rest)
			.filter_map(|id| s.pane(id))
			.map(|p| Card::of(s, p))
			.collect();
		let axis = match &tab.root {
			Node::Split(split) => Some(split.axis),
			Node::Leaf(_) => None,
		};
		Self { cards, axis, pips: tab.pips.len() }
	}

	/// The most pressing mark among its cards ([`Card::mark`]), when any.
	pub fn mark(&self) -> Option<Mark> {
		self.cards.iter().filter_map(|c| c.mark).min()
	}

	/// Pane `p` of session `s` alone: one centered tile (the palette's pane
	/// rows).
	pub fn pane(s: &Session, p: &Pane) -> Self {
		Self { cards: vec![Card::of(s, p)], axis: None, pips: 0 }
	}

	/// Where pane `pane`'s card sits (0: in front), when it shows.
	fn depth(&self, pane: u64) -> Option<usize> {
		self
			.cards
			.iter()
			.take(MAX_CARDS)
			.position(|c| c.pane == pane)
	}

	/// Whether its front card's program says it works ([`Mark::Working`],
	/// not [`Card::still`]): the focused leaf, which a tab's title names, so
	/// the tab lists shimmer the title (`.working`, tabs.css).
	pub fn working(&self) -> bool {
		self
			.cards
			.first()
			.is_some_and(|c| c.mark == Some(Mark::Working) && !c.still)
	}

	/// `text` set beside this deck: [`Card::beside`] its front card.
	pub fn beside(&self, text: String) -> String {
		match self.cards.first() {
			Some(card) => card.beside(text),
			None => text,
		}
	}

	/// The programs, front to back (`Vim, Shell`): the `decks` state.
	pub fn describe(&self) -> String {
		let labels: Vec<&str> = self.cards.iter().map(|c| c.program.label()).collect();
		labels.join(", ")
	}
}

/// The most pressing of `cards`' marks in words, as a list's accessible name
/// adds it (` · working`), or nothing.
pub fn spoken(cards: &[Card]) -> String {
	cards
		.iter()
		.filter_map(|c| c.mark)
		.min()
		.map_or_default(|mark| tr!("stage.deck.mark_suffix", mark = mark.label()))
}

/// The class of a card `depth` cards back.
const fn depth_class(depth: usize) -> &'static str {
	match depth {
		0 => "d0",
		1 => "d1",
		_ => "d2",
	}
}

/// The class of a card that was `depth` cards back before.
const fn from_class(depth: usize) -> &'static str {
	match depth {
		0 => "from-d0",
		1 => "from-d1",
		_ => "from-d2",
	}
}

/// A tile's picture can change while its pane stays in the deck. Patch
/// just the picture and mark, leaving its travel and badge transitions live.
fn tile(doc: &mut Document, node: NodeId, card: &Card, depth: usize, from: Option<Option<usize>>) {
	let custom = card.icon.filter(|icon| !icon.name().starts_with("tile-"));
	let icon = if card.glyph.is_some() || custom.is_some() {
		Icon::TileBlank
	} else {
		card.icon.unwrap_or_else(|| card.program.icon())
	};
	let mut logo = None;
	ui!(patch doc, node =>
		<span class="tn-dk-c" class:d0={depth == 0} class:d1={depth == 1} class:d2={depth == 2}>
			<i:{icon}/>
			if let Some(glyph) = card.glyph {
				<span class="tn-dk-g">{glyph.as_str()}</span>
			} else if let Some(icon) = custom {
				<span class="tn-dk-g"><i:{icon} ref={&mut logo}/></span>
			}
		</span>
	);
	if let Some(svg) = logo {
		doc.style(svg)
			.clear(Property::Width)
			.clear(Property::Height);
	}
	fit(doc, node);
	marked(doc, node, card);
	if from != Some(Some(depth)) {
		doc.toggle_class(node, "in", from == Some(None));
		for d in 0..MAX_CARDS {
			doc.toggle_class(node, from_class(d), from == Some(Some(d)));
		}
	}
}

/// The pane key belongs to the icon, not an array of mounted elements.
#[derive(Clone, Copy)]
struct PaneKey(u64);

fn marked(doc: &mut Document, node: NodeId, card: &Card) {
	if doc
		.state::<PaneKey>(node)
		.is_none_or(|key| key.0 != card.pane)
	{
		doc.set_state(node, PaneKey(card.pane));
		doc.set_attr(node, "data-pane", card.pane.to_string());
	}
	doc.patch_attr(node, "data-program", card.program.key());
	doc.patch_attr(node, "data-icon", card.icon.map(|i| i.name()));
	doc.patch_attr(node, "data-st", card.mark.map(Mark::key));
	let still = card.still && card.mark == Some(Mark::Working);
	doc.patch_attr(node, "data-still", still.then_some(""));
}

/// Makes the icon `node` holds the whole of it, whatever size its context
/// gives icons.
fn fit(doc: &mut Document, node: NodeId) {
	if let Some(&icon) = doc.children(node).first() {
		doc.style(icon)
			.set(Property::Width, Length::Percent(100.0))
			.set(Property::Height, Length::Percent(100.0));
	}
}

/// The text faces ([`face`]) waiting for [`fit_faces`], kept on the
/// document's root.
///
/// Each face's size observer queues it once it lays out and again whenever its
/// box changes (a new zoom resizes it: a park pile's; the interface's tells
/// every observer again, `zoom::sync`). A face removed meanwhile is skipped.
#[derive(Default)]
struct Faces(Vec<NodeId>);

/// Text face `node`'s size observer ([`Document::observe_size`]): queues it
/// for [`fit_faces`].
fn face_resized(doc: &mut Document, node: NodeId, _: stencil_ui::gfx::Size) {
	if !doc.has_class(node, "g") {
		return;
	}
	let root = doc.root();
	match doc.state_mut::<Faces>(root) {
		Some(faces) => faces.0.push(node),
		None => doc.set_state(root, Faces(vec![node])),
	}
}

/// A text face [`fit_faces`] fits this frame.
struct Due {
	/// The face (`span.tn-face.g`).
	node:   NodeId,
	/// The span holding its glyph, which the fit sizes and moves.
	glyph:  NodeId,
	/// The face's box (window px).
	size:   stencil_ui::gfx::Size,
	/// The face's zoom
	/// ([`Document::zoom_of`](stencil_ui::Document::zoom_of)).
	zoom:   stencil_ui::Zoom,
	/// The glyph's size (em of the face's).
	scale:  f32,
	/// The glyph's offset from where it lays out (the face's px).
	offset: stencil_ui::gfx::Vec2,
}

/// Sizes and centers the session icon of each text face ([`face`]) its size
/// observer queued ([`Faces`]) by its ink.
///
/// Fits a face once it lays out, and again whenever its zoom changes (the
/// interface's size, a park pile's): a fit made at one zoom sits off center
/// at another. Whatever its font draws (a Nerd Fonts glyph small or large in
/// its cell, an emoji with a margin), its ink's longer side spans
/// [`FACE_INK`] of the face, centered on it. Reads the frame's layout, and
/// lays it out twice more when some face needs a fit: the window's
/// post-layout pass (`Doc::fit`) runs it every frame, once for every queued
/// face (nothing to do while none is).
pub fn fit_faces(app: &mut Tern) {
	let ui = &mut app.ui;
	let root = Document::root(ui);
	let queued = match ui.state_mut::<Faces>(root) {
		Some(faces) if !faces.0.is_empty() => std::mem::take(&mut faces.0),
		_ => return,
	};
	let mut due: Vec<Due> = Vec::new();
	for node in queued {
		if !ui.contains(node) || !ui.has_class(node, "g") || due.iter().any(|d| d.node == node) {
			continue;
		}
		let Some(&glyph) = ui.children(node).first() else {
			continue;
		};
		let zoom = ui.zoom_of(node);
		let fitted = matches!(
			ui.attr(node, "data-fit"),
			Some(&AttrValue::Num(at)) if at == f64::from(zoom.factor())
		);
		let size = ui.box_size(node);
		// Laid out at no size (a hidden strip): fitted once it shows.
		if fitted || size.w <= 0.0 || size.h <= 0.0 {
			continue;
		}
		due.push(Due { node, glyph, size, zoom, scale: 1.0, offset: stencil_ui::gfx::Vec2::ZERO });
	}
	if due.is_empty() {
		return;
	}
	// Measured at its own size and place, without another zoom's fit.
	for d in &due {
		ui.set_attr(d.node, "data-fit", d.zoom.factor());
		ui.style(d.glyph)
			.clear(Property::FontSize)
			.clear(Property::Left)
			.clear(Property::Top);
	}
	// Each pass measures every face before it writes, so the document lays
	// out once per pass. Boxes and ink are window px; offsets written into a
	// style are multiplied by its zoom.
	due.retain_mut(|d| {
		let Some(ink) = ui
			.glyph_ink(d.node)
			.filter(|ink| ink.w > 0.0 && ink.h > 0.0)
		else {
			return false;
		};
		d.scale = FACE_INK * d.size.w.min(d.size.h) / ink.w.max(ink.h);
		true
	});
	for d in &due {
		ui.style(d.glyph)
			.set(Property::FontSize, Length::Em(d.scale));
	}
	// The ink scales with the glyph's size; centering waits for the size to
	// land, the line box moving with it.
	due.retain_mut(|d| {
		let Some(ink) = ui.glyph_ink(d.node) else {
			return false;
		};
		let (w, h) = (d.size.w, d.size.h);
		d.offset = stencil_ui::gfx::Vec2::new(
			d.zoom.local((w - ink.w) / 2.0 - ink.x),
			d.zoom.local((h - ink.h) / 2.0 - ink.y),
		);
		true
	});
	for d in &due {
		ui.style(d.glyph)
			.set(Property::Position, Keyword::Relative)
			.set(Property::Left, d.offset.x)
			.set(Property::Top, d.offset.y);
	}
}

/// Appends `card`'s icon to `parent` flat, outside any deck, as a monochrome
/// symbol in the face's color, with its mark ([`marked`]), and returns it.
///
/// Its session's icon as text (`span.tn-face.g`, the glyph in a span of its
/// own: CSS draws a color emoji in one ink, as a monochrome font would),
/// else the icon chosen for its program ([`Card::icon`]) or its program's
/// symbol ([`Program::glyph`]) filling a `span.tn-face` (CSS sizes it).
pub fn face(doc: &mut Document, parent: NodeId, card: &Card) -> NodeId {
	let node = doc.create(Tag::Span);
	doc.append(parent, node);
	paint_face(doc, node, card, true);
	node
}

/// Inline retained face for a compact tab or park index.
pub(in crate::view) struct Face<'a>(pub &'a Card);

impl PatchChild for Face<'_> {
	fn patch_child(self, doc: &mut Document, old: Option<NodeId>) -> Option<NodeId> {
		let node = old.unwrap_or_else(|| doc.create(Tag::Span));
		paint_face(doc, node, self.0, old.is_none());
		Some(node)
	}
}

pub(super) fn paint_face(doc: &mut Document, node: NodeId, card: &Card, fresh: bool) {
	if fresh {
		doc.attach_component_sheets(node, "tn-face", &[DECK]);
	}
	let glyph = card.glyph;
	ui!(patch doc, node =>
		<span class="tn-face" class:g={glyph.is_some()}>
			if let Some(text) = glyph {
				<span>{text.as_str()}</span>
			} else {
				<i:{card.icon.unwrap_or_else(|| card.program.glyph())}/>
			}
		</span>
	);
	// A replacement glyph can have different ink in an unchanged box.
	struct Ink;
	doc.memo::<Ink, _>(node, glyph, |doc, node| {
		doc.remove_attr(node, "data-fit");
		if glyph.is_some() {
			// Re-observing queues a measurement even for an unchanged box.
			doc.observe_size(node, face_resized);
		} else if !fresh {
			doc.unobserve_size(node);
		}
	});
	if glyph.is_none() {
		fit(doc, node);
	}
	marked(doc, node, card);
}

/// Inline deck, owned by its markup slot (including compact phone hosts).
pub(in crate::view) struct IconStack<'a>(pub &'a Deck);

impl PatchChild for IconStack<'_> {
	fn patch_child(self, doc: &mut Document, old: Option<NodeId>) -> Option<NodeId> {
		let node = old.unwrap_or_else(|| doc.create(Tag::Span));
		if old.is_none() {
			init(doc, node);
		}
		draw(doc, node, self.0, None, old.is_none());
		Some(node)
	}
}

fn init(doc: &mut Document, root: NodeId) {
	doc.attach_component_sheets(root, "tn-deck", &[DECK, super::pip::PIP]);
}

/// Mount a decorative deck. `before` supplies origins for callers handing
/// a deck between surfaces; retained callers patch the mounted stack.
pub fn mount(doc: &mut Document, parent: NodeId, deck: &Deck, before: Option<&Deck>) -> NodeId {
	let root = doc.create(Tag::Span);
	doc.append(parent, root);
	init(doc, root);
	draw(doc, root, deck, before, true);
	root
}

/// Patch an existing `.tn-dk`, preserving tiles by pane even across splits.
pub(in crate::view) fn patch(doc: &mut Document, root: NodeId, deck: &Deck) {
	draw(doc, root, deck, None, false);
}

fn draw(doc: &mut Document, root: NodeId, deck: &Deck, before: Option<&Deck>, fresh: bool) {
	let count = deck.cards.len().min(MAX_CARDS);
	let column = deck.axis == Some(Axis::Column);
	ui!(patch doc, root =>
		<span class="tn-dk" aria-hidden="true" class:col={column} class:row={!column}
			class:n1={count <= 1} class:n2={count == 2} class:n3={count == 3}/>
	);
	if let Some(before) = before {
		for (depth, card) in before.cards.iter().take(MAX_CARDS).enumerate().rev() {
			if !deck.cards.iter().any(|c| c.pane == card.pane) {
				let node = doc.create(Tag::Span);
				doc.append(root, node);
				tile(doc, node, card, depth, None);
				doc.add_class(node, "out");
			}
		}
	} else if !fresh {
		for i in (0..doc.children(root).len()).rev() {
			let node = doc.children(root)[i];
			if let Some(key) = doc.state::<PaneKey>(node)
				&& !deck.cards.iter().any(|card| card.pane == key.0)
			{
				doc.exit_node(node, ExitTransition::class("out"));
			}
		}
	}
	// Back-to-front paint order, then the PiP corner mark. The previous
	// depth on a retained tile is its animation origin.
	let tiles = deck
		.cards
		.iter()
		.take(MAX_CARDS)
		.enumerate()
		.rev()
		.map(|(depth, card)| (root, Some(card.pane), Some((depth, card))));
	let pip = (deck.pips > 0).then_some((root, None, None));
	doc.reconcile_children(
		root,
		tiles.chain(pip),
		|doc, parent, _, item| {
			let node = doc.create(Tag::Span);
			doc.append(parent, node);
			if let Some((depth, card)) = *item {
				let from = if fresh {
					before.map(|b| b.depth(card.pane))
				} else {
					Some(None)
				};
				tile(doc, node, card, depth, from);
			} else {
				ui!(patch doc, node =>
					<span class="tn-dk-pip" class:in={!fresh || before.is_some_and(|b| b.pips == 0)}/>
				);
			}
			node
		},
		|doc, node, _, item| {
			if let Some((depth, card)) = *item {
				let from = (0..MAX_CARDS).find(|&d| doc.has_class(node, depth_class(d)));
				tile(doc, node, card, depth, Some(from));
			}
		},
	);
}

#[cfg(all(test, native))]
mod tests {
	use std::path::PathBuf;

	use super::*;
	use crate::{session::tests::Played, settings::Settings};

	#[test]
	fn deck_reads_remote_status_without_stalling_the_parser() {
		use std::time::Duration;

		use bytes::Bytes;
		use stencil_term::{Inbox, Screen, Terminal};
		use stencil_thread::Wake;

		let (sent, received) = flume::bounded(1);
		let inbox = Inbox::with_on_consumed(move |bytes, _| {
			if bytes != 0 {
				let _ = sent.try_send(bytes);
			}
		});
		let mut s = Session::new(Settings::default(), PathBuf::from("/tmp"), true);
		let id = s.focus_id().unwrap();
		let mut screen = Screen::new(80, 24);
		screen.feed(b"\x1b]7501;state=working:app=omp\x07\x1b]7501;id=child:state=error\x07");
		let mut term = Terminal::remote(screen, Played, &inbox);
		term.parse_in_background(Wake::Noop);
		s.pane_mut(id).unwrap().term = Some(term);

		let tab = s.tab().unwrap();
		let deck = Deck::of(&s, tab);
		assert_eq!(deck.cards[0].program, Program::Omp);
		assert_eq!(deck.mark(), Some(Mark::Failed));

		// The parser must be able to publish new status before the window
		// releases its screens. A tab redraw doesn't need to borrow one.
		for (output, program, mark) in [
			(&b"\x1b]7501;state=working:app=codex\x07"[..], Program::Codex, Some(Mark::Failed)),
			(&b"\x1b]133;A\x07\x1b]9;4;2\x07"[..], Program::Shell, None),
		] {
			inbox.push_output(Bytes::from_static(output), 1);
			assert_eq!(
				received.recv_timeout(Duration::from_secs(2)),
				Ok(1),
				"building the deck prevented the background parser from consuming output",
			);
			let deck = Deck::of(&s, tab);
			assert_eq!(deck.cards[0].program, program);
			assert_eq!(deck.mark(), mark);
		}
	}

	/// A finish or a failure its program reports marks the focused pane,
	/// which no alert does, while the program says so; one left from before
	/// the next shell prompt marks nothing.
	#[test]
	fn a_reported_finish_marks_the_focused_pane_until_the_next_prompt() {
		let mark = |output: &[u8]| {
			let mut s = Session::new(Settings::default(), PathBuf::from("/tmp"), true);
			let id = s.focus_id().expect("a pane");
			let mut screen = stencil_term::Screen::new(80, 24);
			screen.feed(output);
			let inbox = stencil_term::Inbox::new();
			let pane = s.pane_mut(id).expect("the pane");
			pane.term = Some(stencil_term::Terminal::remote(screen, Played, &inbox));
			Mark::of(pane)
		};
		let done = b"\x1b]7501;state=done:app=omp\x07";
		assert_eq!(mark(done), Some(Mark::Done));
		assert_eq!(mark(b"\x1b]7501;state=error:app=omp\x07"), Some(Mark::Failed));
		assert_eq!(mark(&[&done[..], b"\x1b]133;A\x07$ "].concat()), None);
	}

	/// The mark on the card of a pane that printed `output` and holds `alert`.
	fn card_mark(output: &[u8], alert: Option<Alert>) -> Option<Mark> {
		let mut s = Session::new(Settings::default(), PathBuf::from("/tmp"), true);
		let id = s.focus_id().expect("a pane");
		let mut screen = stencil_term::Screen::new(80, 24);
		screen.feed(output);
		let inbox = stencil_term::Inbox::new();
		let pane = s.pane_mut(id).expect("the pane");
		pane.term = Some(stencil_term::Terminal::remote(screen, Played, &inbox));
		pane.signals.alert = alert;
		Card::of(&s, s.pane(id).expect("the pane")).mark
	}

	/// A finish marks a card until it is seen, not for as long as its program
	/// reports it. Once seen it hides no bell, and new work outranks it.
	#[test]
	fn a_card_marks_a_finish_only_while_unseen() {
		let done = b"\x1b]7501;state=done:app=omp\x07";
		let working = b"\x1b]7501;state=working:app=omp\x07";
		assert_eq!(card_mark(done, Some(Alert::Finished)), Some(Mark::Done), "unseen");
		assert_eq!(card_mark(done, None), None, "seen, still reported");
		assert_eq!(card_mark(done, Some(Alert::Bell)), Some(Mark::Bell), "seen, then a bell");
		assert_eq!(
			card_mark(&[&done[..], working].concat(), Some(Alert::Finished)),
			Some(Mark::Working),
			"working again before it was seen"
		);
		assert_eq!(card_mark(b"", Some(Alert::Done(0))), Some(Mark::Done), "a shell command");
	}

	/// The `data-icon` of every icon of the shell's pane on screen, after
	/// checking that some carry `data-program`.
	fn shell_icons(app: &mut Tern) -> Vec<Option<String>> {
		app.render();
		let icons = app.ui.query_all("[data-program='shell']").unwrap();
		assert!(!icons.is_empty(), "the tab's icons name their program");
		icons
			.into_iter()
			.map(|node| {
				app.ui
					.attr(node, "data-icon")
					.and_then(|v| v.text().map(std::borrow::Cow::into_owned))
			})
			.collect()
	}

	/// A tab's icons carry their program's key for plugin CSS, and wear the
	/// icon a plugin chose over the `program_icons` setting's, the setting's
	/// over their program's own.
	#[test]
	fn tab_icons_name_their_program_and_wear_the_chosen_icon() {
		let mut settings = Settings::default();
		settings
			.program_icons
			.insert(String::from("shell"), String::from("provider-openai"));
		let mut app = Tern::new(Session::new(settings, PathBuf::from("/tmp"), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let openai = Some(String::from("provider-openai"));
		assert!(shell_icons(&mut app).iter().all(|i| *i == openai), "the setting's icon");

		app.session
			.set_plugin_icons(vec![(String::from("shell"), Icon::Sparkle)]);
		let sparkle = Some(String::from("sparkle"));
		assert!(shell_icons(&mut app).iter().all(|i| *i == sparkle), "a plugin's beats it");

		app.session.set_plugin_icons(Vec::new());
		assert!(shell_icons(&mut app).iter().all(|i| *i == openai), "the setting's again");

		app.session.settings.program_icons.clear();
		assert!(shell_icons(&mut app).iter().all(Option::is_none), "its own icon");
	}
}
