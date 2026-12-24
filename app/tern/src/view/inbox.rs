//! The Notification Center: what panes did out of sight and what works now.
//!
//! ⇧⌘I, the bell badge and the palette ("Show needs-attention inbox") open a
//! full-height blurred sheet of platters at the window's right edge, over the
//! stage (it never pushes it), listing what panes did out of sight
//! ([`crate::inbox`]) and what works now, across every tab and session.
//!
//! The badge sits at the end of the `#tabbar` tools ([`badge`]); it
//! carries the count in
//! a pen-orange pip and toggles the column. Rail's column draws it as a
//! row like New tab and Files above it: the bell, Inbox, the count and the
//! shortcut. Studio with vertical tabs, whose bar is the column's head row,
//! keeps a second badge at the column's foot ([`foot_badge`]) and shows that
//! one.
//!
//! The column has four sections, top to bottom, each shown only while it
//! has something:
//! - **Needs you**: every live needs-you item, put off and snoozed ones
//!   included, as the stage's stacks show them: the needs-you surface mounts
//!   them into [`needs_host`] ([`super::needs`]).
//! - **Working**, like Live Activities: one compact row per pane whose program
//!   works (it says so, or reports progress, or works on Carly's prompt): its
//!   app icon, tab, what it says it is doing (if anything) and a progress bar
//!   (indeterminate without a percentage). Enter or a click goes there. Two or
//!   more fold into one stack, as the history's do, until a click (or Space, →)
//!   unfolds them; the section's Show less folds them back.
//! - **Notification Center**, with × to clear it: a tab that rang the bell
//!   [`crate::inbox::CHATTY`] times gets a card asking to Keep it or Mute this
//!   tab; then the history: the inbox entries that are not needs-you items
//!   (finishes, bells), grouped per tab as stacks, newest first. A stack shows
//!   its newest card with up to two edges behind it and a count; a click (or
//!   Space, →) unfolds it under a header with Show less and ×.
//! - **Carly’s schedule**: a timeline of what Carly will run next, followed by
//!   watched and paused tasks. Picking one opens its history in Settings.
//!
//! The footer opens Settings › Agents (its notifications) and closes the
//! column. Esc, × or a press outside closes it too, giving the keyboard back.
//!
//! ⇧⌘I first moves the keyboard to the stage's stacks when they show; there,
//! it opens the column keeping their selection; open, it closes it
//! ([`shortcut`]).
//!
//! Keys, while the list has focus: in Needs you the needs-you surface takes
//! them ([`super::needs::key`]) until they leave it above or below; elsewhere
//! ↑↓ (j/k, ⌃P/⌃N) move the selection
//! across rows and sections, a folded stack being one stop, Home/End; Space
//! or → unfolds a stack, Space or ← on an unfolded stack's row folds it;
//! Enter picks a pane or task, or keeps a chatty tab; ⌫ dismisses the
//! selected card (or a folded history stack's every card), ⌘⌫ its whole
//! group; Esc folds an unfolded stack, then closes. Nothing is modal: the
//! terminals keep running underneath and the column follows the log while
//! open. Every row is a stable element keyed by what it shows (cards by pane
//! and kind of entry, groups by tab), so a change moves and fills rows
//! instead of rebuilding them.
//!
//! On the desktop a banner announces only completed work
//! ([`super::banners`]); the badge counts an entry once its banner has
//! landed in the bell ([`land`]), and opening the column puts every banner
//! away. The phone keeps its Attention sheet ([`super::attention`]).
//!
//! The needs-you ladder runs here too ([`sync_ladder`]): a wait that turns
//! [`RING_MS`] old rings its pane (`stage.rs`), and one that turns
//! [`BUMP_AT_MS`] bumps the bell once.
//!
//! Motion: the column slides in from the window's edge and back out, its
//! sections setting off one after another (`inbox.css`; closed, it stays
//! drawn for its exit, [`needs_host`] included). A change of what it lists
//! is carried from where rows showed ([`settle`]): a stack unfolds and folds
//! card by card on the needs-you stacks' spring ([`SPRING`], staggered
//! [`STAGGER_MS`]), rows glide as others come and go, new ones arrive from
//! the right ([`arrive`]), dismissed ones slide away to the right one after
//! another and what went by itself fades ([`depart`]); the sections under
//! Needs you follow its height ([`shift_sections`]). The keys' selection
//! shades its row (`inbox.css`). Every travel starts from where things show,
//! on the document's clock, and no key waits for one.
//!
//! A pane counts as read once it has stayed in sight (focused, its window in
//! front) for [`READ_MS`] ([`sync_sight`]): tabs and sessions passed through
//! on the way elsewhere (⇧⌘], a session switch) keep their alerts and
//! entries.

use std::time::Duration;

use stencil_effects::glyph::DocumentGlyphEffects as _;
use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use stencil_kit::{
	Kbds, Popover, PopoverDismiss, PopoverFocus, PopoverHandle,
	motion::{self, Keyframe, fling::SpringParams, spring_frames, timing},
};
use stencil_term::{ProgressState, status::State};
use stencil_ui::{
	Document, EventKind, ExitTransition, Key, Modifiers, NodeId, PointerButton, ScrollBlock, Sheet,
	TimerId, VarValue,
	anim::{AnimId, Fill, Timing},
	css::{Length, Property as P, TimingFunction, Transform},
	gfx::Rect,
	sheet, ui,
};
use stencil_window::grammar::Grammar;
use tern_carly::schedule::TaskId;
use tern_icons::Icon;

use super::{
	Tern, banners,
	carly::tasks::{self, Plan},
	commands::Command,
	deck::Card,
	menus,
	needs::{self, At, Edge},
	palette, picker, prefs,
	reactive::{self, Change, Phase, Reaction},
	stage, summon, vtabs,
};
use crate::{
	inbox::{Entry, Kind, done_detail, exited_detail, line, needs_you, phrase},
	needs::{Key as NeedKey, Shelf},
	session::{Alert, Session},
	settings::Layout,
};

const SHEET: Sheet = sheet!("../../styles/inbox.css", effects);
const BADGE_HOST: &str = "tn-inbox-badge";

pub(in crate::view) fn install(app: &mut Tern) {
	let owner = badge_button(app).expect("the tab bar mounts the inbox bell");
	reactive::install::<Inbox>(&mut app.ui, owner, ());
	app.ui.on_action(owner, |doc, action: &Clock| {
		let action = *action;
		super::defer(doc, move |app| match action {
			Clock::Read(pane) => read(app, pane),
			Clock::Ladder => {
				app.inbox.ladder = None;
				app.render();
			},
		});
		true
	});
}

impl Reaction for Inbox {
	type Props = ();

	const PHASE: Phase = Phase::Overlays;
	const SHEET: Option<(&'static str, &'static Sheet)> = Some((BADGE_HOST, &SHEET));
	const SKINS: &'static [Sheet] = &[super::phone::PHONE, super::attention::ATTENTION];

	fn react(app: &mut Tern, _: NodeId, _: &(), _: Change) {
		sync_sight(app);
		badges(app);
		sync_ladder(app);
		if app.inbox.open {
			column(app);
		}
	}
}

/// How long the bell swings when a banner lands in it (ms).
const SWING_MS: f64 = 720.0;
/// How long the count pip bumps when a banner lands (ms).
const BUMP_MS: f64 = 360.0;
/// How long a pane stays in sight before what it did counts as read (ms).
const READ_MS: f64 = 1_000.0;
/// Most edges a folded stack shows behind its front card.
const EDGES: usize = 2;
/// How long a pane waits on you before it wears the attention ring while it
/// shows unfocused (ms; stage.css `.attn-waiting`).
pub(super) const RING_MS: f64 = 30_000.0;
/// How long a pane waits on you before the bell bumps once (ms).
const BUMP_AT_MS: f64 = 120_000.0;
/// The spring the column's rows travel on, the needs-you stacks' own: its
/// perceptual duration (s) and bounce. `inbox.css` spells it
/// `spring(420ms, 0.12)`.
const SPRING: (f64, f64) = (0.42, 0.12);
/// How long after the card before it a stack's card sets off as the stack
/// unfolds or folds, and a swept row after the one above it (ms).
const STAGGER_MS: f64 = 30.0;
/// Most stagger steps: the tail of a long stack sets off together.
const STAGGER_MAX: usize = 6;
/// How far under the card before it a folded stack's edge rests, a level
/// (px; `inbox.css` `.e1`, `.e2`).
const EDGE_PX: f64 = 8.0;
/// How dim a folded stack's edges rest, by level (`inbox.css` `.e1`, `.e2`).
const EDGE_DIM: [f64; EDGES] = [0.84, 0.62];
/// How far right of its place a new row sets off (px).
const ARRIVE_PX: f64 = 28.0;
/// How much a folded stack's count swells as a card joins the stack.
const COUNT_BUMP: f64 = 1.18;

/// One entry as the Notification Center and its banner
/// ([`super::banners`]) show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
	/// The entry's sequence number.
	pub(super) seq:    u64,
	/// Its pane.
	pub(super) pane:   u64,
	/// What happened.
	pub(super) alert:  Alert,
	/// What the pane is called: the name you gave its tab when it is alone
	/// there, else its own label (never another pane's title through its
	/// tab's).
	pub(super) label:  String,
	/// One line of detail.
	pub(super) detail: String,
	/// Repeats since the pane was seen.
	pub(super) count:  u32,
	/// How long ago (live sessions only).
	pub(super) ago:    Option<String>,
	/// Its pane waits in a session's parked deck, out of every tab: the
	/// row says so and going there deals the pane out.
	pub(super) parked: bool,
}

impl Row {
	/// Entry `e` as shown; `None` once its pane is gone.
	pub(super) fn of(s: &Session, e: &Entry) -> Option<Self> {
		Some(Self {
			seq:    e.seq,
			pane:   e.pane,
			alert:  e.alert,
			label:  label(s, e.pane)?,
			detail: e.detail.clone(),
			count:  e.count,
			parked: s.parked(e.pane),
			ago:    e.at.map(|at| {
				stencil_time::ago(
					i64::try_from(at.elapsed().as_secs()).unwrap_or(i64::MAX),
					0,
					stencil_time::Format {
						max: stencil_time::Unit::Day,
						..stencil_time::Format::COMPACT
					},
				)
			}),
		})
	}

	/// The line beside the label and whether it is a machine string
	/// ([`crate::inbox::line`]).
	pub(super) fn line(&self) -> (String, bool) {
		line(self.alert, &self.label, &self.detail)
	}

	/// Its card's key.
	const fn key(&self) -> CardKey {
		(self.pane, Kind::of(self.alert))
	}
}

/// What pane `pane` is called: the name you gave its tab when it is alone
/// there, else its own label; `None` once it is gone.
pub(super) fn label(s: &Session, pane: u64) -> Option<String> {
	let own = s.pane(pane)?.label();
	Some(
		s.pane_tab(pane)
			.filter(|tab| tab.root.leaves().len() == 1)
			.and_then(|tab| tab.name.clone())
			.unwrap_or(own),
	)
}

/// Where history cards group: their pane's tab, or the pane alone while it
/// is parked out of every tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Owner {
	/// A tab.
	Tab(u64),
	/// A parked pane.
	Parked(u64),
}

impl Owner {
	fn of(s: &Session, pane: u64) -> Self {
		s.pane_tab(pane)
			.map_or(Self::Parked(pane), |tab| Self::Tab(tab.id))
	}
}

/// What folds into one stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Pile {
	/// The Working section's rows.
	Working,
	/// A history group.
	Group(Owner),
}

/// A history card's key: its pane and the kind of its entry (a repeat takes
/// the entry's place and keeps the card).
type CardKey = (u64, Kind);

/// One tab's history stack.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Group {
	/// Its tab (or parked pane).
	owner:   Owner,
	/// The tab's title.
	title:   String,
	/// The tab's session's name when it is not the current one, else empty.
	session: String,
	/// Its cards, newest first.
	cards:   Vec<Row>,
	/// Unfolded.
	open:    bool,
}

impl Group {
	/// Whether it shows as one folded stack.
	const fn folded(&self) -> bool {
		self.cards.len() > 1 && !self.open
	}
}

/// One working pane's row as shown.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Work {
	/// The pane.
	pane:     u64,
	/// What the pane is called ([`label`]).
	label:    String,
	/// What it is doing now (its status message), or empty.
	step:     String,
	/// How far it got (%); `None`: indeterminate.
	progress: Option<u8>,
	/// Its app icon.
	face:     Card,
}

/// A chatty tab's prompt as shown.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Chat {
	/// The tab.
	tab:   u64,
	/// Its title.
	label: String,
	/// The bells it rang.
	bells: u32,
	/// Its focused pane's app icon.
	face:  Option<Card>,
}

/// What the column shows besides the needs-you section.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct View {
	/// Working panes, in tab order.
	working:      Vec<Work>,
	/// The working rows unfolded.
	working_open: bool,
	/// Chatty tabs.
	chatty:       Vec<Chat>,
	/// The history, newest group first.
	groups:       Vec<Group>,
	/// Carly's scheduled actions, soonest first.
	plans:        Vec<Plan>,
}

impl View {
	/// Whether the working rows show as one folded stack.
	const fn working_folded(&self) -> bool {
		self.working.len() > 1 && !self.working_open
	}

	/// The group card `key` is in.
	fn group_of(&self, key: CardKey) -> Option<&Group> {
		self
			.groups
			.iter()
			.find(|g| g.cards.iter().any(|c| c.key() == key))
	}

	/// The group of `owner`.
	fn group(&self, owner: Owner) -> Option<&Group> {
		self.groups.iter().find(|g| g.owner == owner)
	}

	/// Source identities in layout order. A group boundary matters even
	/// when unfolded: a parked pane can return to a different tab.
	fn shape(&self) -> impl Iterator<Item = (Stop, bool)> + '_ {
		std::iter::once((Stop::Stack(Pile::Working), self.working_folded()))
			.chain(self.working.iter().map(|w| (Stop::Working(w.pane), false)))
			.chain(self.chatty.iter().map(|c| (Stop::Chatty(c.tab), false)))
			.chain(self.groups.iter().flat_map(|g| {
				std::iter::once((Stop::Stack(Pile::Group(g.owner)), g.folded()))
					.chain(g.cards.iter().map(|c| (Stop::Card(c.key()), false)))
			}))
	}

	/// Its keyboard stops in order, from live work through history to
	/// Carly's schedule.
	fn stops(&self) -> Vec<Stop> {
		let mut stops: Vec<Stop> = if self.working_folded() {
			vec![Stop::Stack(Pile::Working)]
		} else {
			self.working.iter().map(|w| Stop::Working(w.pane)).collect()
		};
		stops.extend(self.chatty.iter().map(|c| Stop::Chatty(c.tab)));
		for g in &self.groups {
			if g.folded() {
				stops.push(Stop::Stack(Pile::Group(g.owner)));
			} else {
				stops.extend(g.cards.iter().map(|c| Stop::Card(c.key())));
			}
		}
		stops.extend(self.plans.iter().map(|plan| Stop::Task(plan.id)));
		stops
	}
}

/// A place the selection can rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Stop {
	/// The Needs you section: the needs-you surface holds the selection.
	Needs,
	/// A working pane's row.
	Working(u64),
	/// A chatty tab's prompt.
	Chatty(u64),
	/// A folded stack.
	Stack(Pile),
	/// A history card (alone, or in an unfolded group).
	Card(CardKey),
	/// A Carly task.
	Task(TaskId),
}

/// Where the selection starts as the column opens ([`open`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Select {
	/// The first row.
	First,
	/// The needs-you section, keeping the selection the stage's stacks had.
	Needs,
}

/// The mounted badges and Notification Center, and their state.
#[derive(Debug, Default)]
pub struct Inbox {
	/// The open column.
	popover:  Option<PopoverHandle>,
	/// The column.
	root:     NodeId,
	/// Showing.
	open:     bool,
	/// The selection.
	sel:      Option<Stop>,
	/// Its index in `stops`, kept for when it goes.
	at:       usize,
	/// The last selection came from the keys: its row is shaded.
	keyed:    bool,
	/// The keyboard stops in order.
	stops:    Vec<Stop>,
	/// The unfolded stacks.
	unfolded: HashSet<Pile>,
	/// The pane in sight and, until it has stayed [`READ_MS`], the timer
	/// that marks it read ([`sync_sight`]).
	sight:    Option<(u64, Option<TimerId>)>,
	/// The pane Peek next waiting went to last.
	peeked:   Option<u64>,
	/// The Needs you section holds anything.
	needy:    bool,
	/// Waits past [`BUMP_AT_MS`] that bumped the bell.
	overdue:  Vec<NeedKey>,
	/// The timer for the ladder's next step, with its document time.
	ladder:   Option<(f64, TimerId)>,
	/// What leaves next was dismissed by hand: it slides away to the right.
	swept:    bool,
	/// Height after the previous layout, before the next needs reaction.
	needs_h:  Option<f32>,
	/// The glide the sections under Needs you ride since its height last
	/// changed: when it set off (document ms) and from how far (px).
	shift:    Option<(f64, f64)>,
}

/// Active travel animation stored on the node it moves ([`glide`],
/// [`arrive`], [`finish_shift`]).
struct Glide(AnimId);

#[derive(Clone, Copy)]
enum Clock {
	Read(u64),
	Ladder,
}

#[derive(Clone, Copy)]
enum Bell {
	Toggle,
	Hold,
}

#[derive(Clone, Copy)]
enum InboxAction {
	FinishShift,
	Key(Key, Modifiers),
	Hover(Stop),
	Pick(Stop),
	Dismiss(Stop),
	Fold(Pile),
	Keep(u64),
	Mute(u64),
	Clear,
	Settings,
	Close,
}

#[derive(Clone, Copy, Default)]
struct InboxKeyState {
	in_needs:        bool,
	can_fold_escape: bool,
}

/// An action can outlive a close/reopen in the same event. Only the
/// column that owns the command may change the selection or the session.
fn dispatch(app: &mut Tern, root: NodeId, action: InboxAction) {
	if !app.inbox.open || app.inbox.root != root {
		return;
	}
	match action {
		InboxAction::FinishShift => finish_shift(app),
		InboxAction::Key(key, mods) => keydown(app, key, mods),
		InboxAction::Hover(stop) => hover(app, stop),
		InboxAction::Pick(stop) => pick(app, stop),
		InboxAction::Dismiss(stop) => dismiss(app, stop),
		InboxAction::Fold(pile) => fold(app, pile, false),
		InboxAction::Keep(tab) => keep(app, tab),
		InboxAction::Mute(tab) => mute(app, tab),
		InboxAction::Clear => clear_history(app),
		InboxAction::Settings => settings(app),
		InboxAction::Close => close(app),
	}
}

/// Fixed slots in the column's frame, not a second tree of widget handles.
pub(super) fn child(ui: &Document, parent: NodeId, class: &str) -> NodeId {
	ui.children(parent)
		.iter()
		.copied()
		.find(|&node| ui.has_class(node, class))
		.expect("a mounted notification frame owns its slots")
}

fn list_node(app: &Tern) -> NodeId {
	child(&app.ui, app.inbox.root, "tn-ib-list")
}

fn section(app: &Tern, class: &str) -> NodeId {
	child(&app.ui, list_node(app), class)
}

fn option_nodes(app: &Tern) -> impl Iterator<Item = NodeId> + '_ {
	let ui = &app.ui;
	let work = child(ui, section(app, "working"), "tn-ib-work");
	let hist = section(app, "history");
	let chats = child(ui, hist, "tn-ib-chats");
	let groups = child(ui, hist, "tn-ib-hist");
	ui.children(work)
		.iter()
		.copied()
		.chain(ui.children(chats).iter().copied())
		.chain(
			ui.children(groups)
				.iter()
				.flat_map(|&g| ui.children(child(ui, g, "tn-ib-cards")).iter().copied()),
		)
		.chain(ui.children(plan_list(app)).iter().copied())
}

fn plan_list(app: &Tern) -> NodeId {
	child(&app.ui, section(app, "schedule"), "tn-ib-agenda")
}

fn stop_node(app: &Tern, stop: Stop) -> Option<NodeId> {
	let ui = &app.ui;
	match stop {
		Stop::Needs => None,
		Stop::Task(_) => ui
			.children(plan_list(app))
			.iter()
			.copied()
			.find(|&n| ui.state::<Stop>(n) == Some(&stop)),
		Stop::Working(_) => {
			let work = child(ui, section(app, "working"), "tn-ib-work");
			ui.children(work)
				.iter()
				.copied()
				.find(|&n| ui.state::<Stop>(n) == Some(&stop))
		},
		Stop::Chatty(_) => {
			let chats = child(ui, section(app, "history"), "tn-ib-chats");
			ui.children(chats)
				.iter()
				.copied()
				.find(|&n| ui.state::<Stop>(n) == Some(&stop))
		},
		Stop::Stack(Pile::Working) => {
			let work = child(ui, section(app, "working"), "tn-ib-work");
			ui.children(work).first().copied()
		},
		Stop::Stack(Pile::Group(_)) => {
			let groups = child(ui, section(app, "history"), "tn-ib-hist");
			let group = ui
				.children(groups)
				.iter()
				.copied()
				.find(|&n| ui.state::<Stop>(n) == Some(&stop))?;
			ui.children(child(ui, group, "tn-ib-cards"))
				.first()
				.copied()
		},
		Stop::Card(_) => {
			let groups = child(ui, section(app, "history"), "tn-ib-hist");
			ui.children(groups).iter().find_map(|&g| {
				ui.children(child(ui, g, "tn-ib-cards"))
					.iter()
					.copied()
					.find(|&n| ui.state::<Stop>(n) == Some(&stop))
			})
		},
	}
}

fn marked_node(app: &Tern) -> Option<NodeId> {
	option_nodes(app).find(|&n| {
		app.ui
			.attr(n, "aria-selected")
			.and_then(|v| v.text())
			.as_deref()
			== Some("true")
	})
}

/// A row taken out of the list, on its way out ([`depart`]).
#[derive(Debug)]
struct Leaver {
	/// What was lifted out of the flow.
	root:  NodeId,
	/// Where it showed ([`Places`]).
	at:    Rect,
	/// What fades of it, each from how dim it showed: itself, or a group's
	/// header and cards (a platter under a fading parent loses its backdrop).
	parts: Vec<(NodeId, f64)>,
	/// Its parts go one after another (an unfolded group's cards) rather
	/// than as one (a row, a folded stack).
	apart: bool,
}

/// Where rows showed before a change, by node: window px with the list's
/// scroll taken out, so a scroll in between moves nothing.
type Places = HashMap<NodeId, Rect>;

/// How a new row comes in ([`arrive`]).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Arrival {
	/// It just shows (a group's header, a stack's unseen cards).
	None,
	/// From the right.
	Slide,
	/// Out from under the front card of the folded stack it joins, down to
	/// its level.
	Tuck,
}

/// Mounts the tab bar's count badge into `parent` (before `before`, else
/// last).
pub fn badge(app: &mut Tern, parent: NodeId, before: Option<NodeId>) {
	let button = build(app, parent);
	app.ui.set_attr(button, "id", "tn-ib-badge-bar");
	if before.is_some() {
		app.ui.insert_before(parent, button, before);
	}
}

/// Mounts the count badge at the foot of the vertical tab column
/// (`#sidebar`), which Studio shows in place of the tab bar's while its
/// tabs are vertical (`studio.css`).
pub fn foot_badge(app: &mut Tern, sidebar: NodeId) {
	let button = build(app, sidebar);
	app.ui.set_attr(button, "id", "tn-ib-badge-foot");
	app.ui.add_class(button, "tn-ib-foot");
	app.ui.attach_component_sheets(button, BADGE_HOST, &[
		SHEET,
		super::phone::PHONE,
		super::attention::ATTENTION,
	]);
}

/// Builds a count badge as `parent`'s last child.
fn build(app: &mut Tern, parent: NodeId) -> NodeId {
	let ui = &mut app.ui;
	let button = ui!(retain ui, parent =>
		<button class="icon-btn tb-row tn-ib-badge" aria-label={tr!("phone.inbox.inbox")} aria-haspopup="dialog"
			aria-expanded="false"
			on:click={Bell::Toggle}
			on:pointerdown={|doc, ev| {
				if ev.button == PointerButton::Secondary && doc.has_class(doc.root(), "tn-phone") {
					ev.prevent();
					ev.stop();
					doc.emit(ev.current, Bell::Hold);
				}
			}}>
			<i:bell/>
			<span class="lbl">{tr!("phone.inbox.inbox")}</span>
			<span class="tn-ib-pip" aria-hidden="true" hidden/>
			<Kbds keys={&Command::Inbox.keys()}/>
		</button>
	);
	ui.on_action(button, |doc, action: &Bell| {
		let action = *action;
		super::defer(doc, move |app| match action {
			Bell::Toggle => pressed(app),
			Bell::Hold => super::attention::hold(app),
		});
		true
	});
	button
}

/// A press on a badge toggles the Notification Center; opened so, its
/// selection shows no shade until the keys move it.
fn pressed(app: &mut Tern) {
	toggle(app);
	if app.inbox.open && app.inbox.keyed {
		app.inbox.keyed = false;
		select(app);
	}
}

/// The tab bar's badge, once mounted (the update pill sits before it).
pub fn badge_button(app: &Tern) -> Option<NodeId> {
	app.ui.get_element_by_id("tn-ib-badge-bar")
}

fn foot_button(app: &Tern) -> Option<NodeId> {
	app.ui.get_element_by_id("tn-ib-badge-foot")
}

/// The badge the chrome shows: the column's foot in Studio with vertical
/// tabs (`studio.css`), else the tab bar's.
fn current(app: &Tern) -> Option<NodeId> {
	let foot = super::shell::layout(app) == Some(Layout::Studio) && vtabs::vertical(app);
	foot_button(app)
		.filter(|_| foot)
		.or_else(|| badge_button(app))
}

/// The shown badge's bell, once mounted: banners fly into it and it swings
/// as they land ([`land`]), wherever the badge's label puts it.
pub(super) fn bell(app: &Tern) -> Option<NodeId> {
	current(app).and_then(|button| app.ui.children(button).first().copied())
}

/// How many entries need you: the bell's count (what banners still announce
/// joins it once they land).
pub fn needs(app: &Tern) -> usize {
	app.session.inbox.len().saturating_sub(banners::held(app))
}

/// Whether the Notification Center shows.
pub const fn is_open(app: &Tern) -> bool {
	app.inbox.open
}

/// The node the needs-you surface mounts its stacks into.
///
/// It is the Notification Center's "Needs you" section (shown while it holds
/// anything) while the column shows, its exit included: a column sliding out
/// keeps its cards. `None` once it is gone.
pub fn needs_host(app: &Tern) -> Option<NodeId> {
	let inbox = &app.inbox;
	let shows = inbox.open || (app.ui.contains(inbox.root) && app.ui.is_exiting(inbox.root));
	shows.then(|| child(&app.ui, section(app, "needs"), "tn-ib-needs"))
}

/// Opens the Notification Center, or closes it when open; on the phone, the
/// Attention sheet ([`super::attention`]).
pub fn toggle(app: &mut Tern) {
	if super::phone::on(app) {
		super::attention::toggle(app);
		return;
	}
	if app.inbox.open {
		close(app);
	} else {
		open(app, Select::First);
	}
}

/// ⇧⌘I (palette "Show needs-attention inbox"): steps the keys toward the
/// Center.
///
/// Open, the Notification Center closes, the keyboard going back where it
/// was; with the keys in the stage's needs-you stacks, it opens keeping their
/// selection; else the keys move to the stacks when they show, and the Center
/// opens when they don't. On the phone, the Attention sheet.
pub fn shortcut(app: &mut Tern) {
	if super::phone::on(app) {
		super::attention::toggle(app);
	} else if app.inbox.open {
		close(app);
	} else if needs::focused(app) {
		open(app, Select::Needs);
	} else if !needs::focus(app) {
		open(app, Select::First);
	}
}

/// Opens the Notification Center with the keyboard in it.
///
/// The selection lands where `from` says; on the phone, the Attention sheet
/// opens instead. Input outside it and its badge (whose click toggles it)
/// closes it, and closing gives the keyboard back to what had it.
pub fn open(app: &mut Tern, from: Select) {
	if super::phone::on(app) {
		super::attention::open(app, false);
		return;
	}
	// The stage's selection, before the keys leave the stacks.
	let carried = match from {
		Select::Needs => needs::selected(app, Shelf::Stage),
		Select::First => None,
	};
	if app.inbox.open {
		close(app);
	}
	menus::close(app);
	palette::close(app);
	if picker::is_open(app) {
		picker::cancel(app);
	}
	// The history shows what the banners announce.
	banners::stow(app);
	let badge = current(app);
	let popover = Popover::new()
		.dismiss(PopoverDismiss::Light { invoker: badge })
		.focus(PopoverFocus::Restore)
		.role("dialog", tr!("phone.inbox.notification_center"))
		.open_window_with(&mut app.ui, |doc| crate::view::defer(doc, closed));
	let root = popover.root;
	mount(app, root);
	app.inbox.popover = Some(popover);
	app.inbox.open = true;
	app.inbox.sel = None;
	app.inbox.at = 0;
	app.inbox.keyed = true;
	app.inbox.stops.clear();
	app.inbox.unfolded.clear();
	app.inbox.needy = false;
	// Give the new column its selection synchronously. Subsequent
	// reactions run needs before the column, including during its exit.
	needs::sync_center(app);
	badges(app);
	column(app);
	// The first row past the panes still working: what finished or waits
	// is what the keys are usually after.
	if from == Select::First
		&& let Some((at, &stop)) =
			app.inbox.stops.iter().enumerate().find(|(_, s)| {
				matches!(s, Stop::Chatty(_) | Stop::Card(_) | Stop::Stack(Pile::Group(_)))
			}) {
		app.inbox.sel = Some(stop);
		app.inbox.at = at;
	}
	let list = list_node(app);
	app.ui.focus(list);
	// The first row is Needs you's first card while it shows.
	let at = carried.map_or(At::First, At::Key);
	if (from == Select::Needs || app.inbox.needy) && needs::enter(app, Shelf::Center, at) {
		enter_needs(app);
	} else {
		// Opened from the keys, the first row wears the selection at once,
		// laid out where the column now stands.
		select(app);
	}
	// The stage's stacks leave for the column (they would show through it).
	app.render();
}

/// The selection moved into Needs you: the needs-you surface holds it.
fn enter_needs(app: &mut Tern) {
	app.inbox.sel = Some(Stop::Needs);
	app.inbox.keyed = true;
	select(app);
}

/// Where a key that reached the edge of Needs you takes the selection.
///
/// Past its foot to the next section's first row (above it there is
/// nothing: it stays on the first card), or out, closing the column; handled
/// there, the list takes the keys back, the selection staying in Needs you.
/// The needs-you surface calls it for keys that reach a card's button or
/// field.
pub fn needs_edge(app: &mut Tern, edge: Edge) {
	match edge {
		Edge::Handled => {
			if app.inbox.sel != Some(Stop::Needs) {
				enter_needs(app);
			}
			focus_list(app);
		},
		Edge::Above => {
			if needs::enter(app, Shelf::Center, At::First) {
				enter_needs(app);
			}
		},
		Edge::Below => {
			let next = app
				.inbox
				.stops
				.iter()
				.position(|&s| s == Stop::Needs)
				.map_or(0, |i| i + 1);
			if next < app.inbox.stops.len() {
				to_stop(app, next);
			} else if needs::enter(app, Shelf::Center, At::Last) {
				enter_needs(app);
			}
			focus_list(app);
		},
		Edge::Out => close(app),
		Edge::Ignored => {},
	}
}

/// Mounts the column's frame into the popover's `root`: the list with its
/// sections and empty state, then the footer.
fn mount(app: &mut Tern, root: NodeId) {
	let ui = &mut app.ui;
	ui.attach_component_sheets(root, "tn-inbox", &[SHEET, banners::SHEET, needs::SHEET]);
	ui.on_action(root, move |doc, action: &InboxAction| {
		let action = *action;
		super::defer(doc, move |app| dispatch(app, root, action));
		true
	});
	ui.set_attr(root, "id", "inbox");
	ui.add_class(root, "tn-ib");
	let list = ui!(retain ui, root =>
		<div class="tn-ib-list" role="listbox" aria-label={tr!("phone.inbox.notification_center")} tabindex="0"/>
	);
	ui.on(list, EventKind::KeyDown, |doc, ev| {
		let current = ev.current;
		let Some(key) = ev.key else {
			return;
		};
		let st = doc
			.state::<InboxKeyState>(current)
			.copied()
			.unwrap_or_default();
		let m = ev.mods;
		let handle = if ev.target == current {
			if st.in_needs && !(m.alt || m.secondary) {
				needs::takes_card_key(key, m, false, false)
			} else if !m.alt && (!m.primary || key == Key::Backspace) {
				match key {
					Key::Down
					| Key::Up
					| Key::Home
					| Key::End
					| Key::Space
					| Key::Right
					| Key::Left
					| Key::Enter
					| Key::Backspace
					| Key::Delete => true,
					Key::Char('j' | 'k') if !m.secondary => true,
					Key::Char('n' | 'p') if m.secondary => true,
					Key::Escape => st.can_fold_escape,
					_ => false,
				}
			} else {
				false
			}
		} else {
			false
		};
		if handle {
			ev.prevent();
			ev.stop();
			doc.emit(current, InboxAction::Key(key, m));
		}
	});
	ui!(retain ui, list =>
		<div class="tn-ib-sec needs" role="group" aria-label={tr!("phone.inbox.needs_you")} hidden>
			<div class="tn-ib-sh">
				<span class="tn-ib-st">{tr!("phone.inbox.needs_you")}</span>
			</div>
			<div class="tn-ib-needs"/>
		</div>
	);
	ui!(retain ui, list =>
		<div class="tn-ib-sec working" role="group" aria-label={tr!("phone.inbox.working")} hidden>
			<div class="tn-ib-sh">
				<span class="tn-ib-st">{tr!("phone.inbox.working")}</span>
				<span class="tn-ib-sn">{tr!("phone.inbox.live")}</span>
				<button class="tn-ib-less" tabindex="-1" hidden
					on:click={InboxAction::Fold(Pile::Working)}>{tr!("phone.inbox.show_less")}</button>
			</div>
			<div class="tn-ib-work"/>
		</div>
	);
	ui!(retain ui, list =>
		<div class="tn-ib-sec history" role="group" aria-label={tr!("phone.inbox.notification_center")} hidden>
			<div class="tn-ib-sh">
				<span class="tn-ib-st">{tr!("phone.inbox.notification_center")}</span>
				<button class="tn-ib-clr" tabindex="-1" aria-label={tr!("phone.inbox.clear_notifications")}
					title={tr!("phone.inbox.clear_notifications")}
					on:click={InboxAction::Clear}><i:x/></button>
			</div>
			<div class="tn-ib-chats"/>
			<div class="tn-ib-hist"/>
		</div>
	);
	let empty = ui!(retain ui, list => <div class="tn-ib-none" hidden/>);
	ui.mount_component::<stencil_kit::Empty>(
		empty,
		stencil_kit::Empty::default()
			.kind(stencil_kit::EmptyKind::Presentation)
			.icon(Icon::Check)
			.title(tr!("phone.inbox.nothing_needs_you"))
			.body(tr!("phone.inbox.bells_long_commands_failed_exits_and_agents_waiting"))
			.skin(stencil_kit::EmptySkin { root: "tn-ib-empty", ..Default::default() }),
	);
	ui!(retain ui, list =>
		<div class="tn-ib-sec schedule" role="group" aria-label={tr!("phone.inbox.carly_schedule")} hidden>
			<div class="tn-ib-sh">
				<span class="tn-ib-st">{tr!("phone.inbox.carly_schedule")}</span>
			</div>
			<div class="tn-ib-agenda"/>
		</div>
	);
	ui!(retain ui, root =>
		<div class="tn-ib-ft">
			<button class="tn-ib-set" on:click={InboxAction::Settings}>{tr!("phone.inbox.notification_settings")}</button>
			<button class="tn-ib-close" aria-label={tr!("phone.inbox.close_center")} title={tr!("phone.inbox.close_center")}
				on:click={InboxAction::Close}><i:x/></button>
		</div>
	);
	ui.set_focus_boundary(root, true);
	let inbox = &mut app.inbox;
	inbox.root = root;
	inbox.swept = false;
	inbox.needs_h = None;
	inbox.shift = None;
}

/// Closes the Notification Center and gives the keyboard back to what had
/// it before.
pub fn close(app: &mut Tern) {
	if let Some(popover) = app.inbox.popover.take() {
		popover.close(&mut app.ui);
		closed(app);
	}
}

/// Updates the inbox after the column is dismissed. The column stays drawn
/// for its exit (`inbox.css` `--leave`), no longer `#inbox`: one opened
/// meanwhile is.
fn closed(app: &mut Tern) {
	app.inbox.popover = None;
	app.inbox.open = false;
	let root = app.inbox.root;
	if app.ui.contains(root) {
		app.ui.remove_attr(root, "id");
	}
	app.render();
}

/// Opens Settings › Agents, where the notifications are set, in place of
/// the column.
fn settings(app: &mut Tern) {
	close(app);
	prefs::open(app, Some(prefs::Page::Agents));
}

/// Patch the live column. The previous presentation only matters to
/// motion, so read its geometry from the mounted rows before they move.
fn column(app: &mut Tern) {
	let _span = tracing::trace_span!("inbox_column").entered();
	let swept = std::mem::take(&mut app.inbox.swept);
	let view = view(app);
	let needs = app.needs.model.items().iter().any(|i| i.on(Shelf::Center));
	let needy = section(app, "needs");
	let work = section(app, "working");
	let hist = section(app, "history");
	let empty = section(app, "tn-ib-none");
	let working = child(&app.ui, work, "tn-ib-work");
	let chats = child(&app.ui, hist, "tn-ib-chats");
	let history = child(&app.ui, hist, "tn-ib-hist");
	let list = list_node(app);
	let focus = app
		.ui
		.focused()
		.is_some_and(|node| app.ui.inclusive_ancestors(node).any(|p| p == list));
	let motion = before_change(app, &view, working, chats, history, swept);
	app.inbox.needy = needs;
	let quiet = view.chatty.is_empty() && view.groups.is_empty();
	app.ui.set_attr(needy, "hidden", !needs);
	app.ui.set_attr(work, "hidden", view.working.is_empty());
	app.ui.set_attr(hist, "hidden", quiet);
	app.ui
		.set_attr(empty, "hidden", !(quiet && !needs && view.working.is_empty()));
	let nodes = patch_rows(app, &view, working, chats, history);
	patch_plans(app, &view.plans);
	if needs && needs::selected(app, Shelf::Center).is_some() && app.inbox.sel != Some(Stop::Needs) {
		app.inbox.sel = Some(Stop::Needs);
		app.inbox.keyed = false;
	}
	sync_stops(app, &view);
	if focus && app.ui.focused().is_none() {
		focus_list(app);
	}
	place(app);
	if let Some((before, was)) = motion {
		settle(app, &before, &was, &view, &nodes);
	}
	shift_sections(app);
}

/// Follows the pane in sight (focused, its window in front): one that came
/// into sight is read once it stays [`READ_MS`] on the document clock, so a
/// hop through it on the way elsewhere leaves its alert and entries be.
/// Renders and app frames call it, and the window as its focus changes.
pub(super) fn sync_sight(app: &mut Tern) {
	let now = in_sight(app);
	if app.inbox.sight.map(|(pane, _)| pane) == now {
		return;
	}
	let Some(owner) = badge_button(app) else {
		return;
	};
	if let Some((_, Some(timer))) = app.inbox.sight.take() {
		app.ui.cancel_timer_for(owner, timer);
	}
	app.inbox.sight = now.map(|pane| {
		let timer = app.ui.after_for(owner, READ_MS, move |doc| {
			doc.emit(owner, Clock::Read(pane));
		});
		(pane, Some(timer))
	});
}

/// The pane in sight: the focused one, while its window has focus (as the
/// window heard it, and as its document did: a headless one hears it there
/// alone). A summoned pane is not read by being in sight: put off, its
/// entries stay; answered, they go ([`super::summon`]).
fn in_sight(app: &Tern) -> Option<u64> {
	let s = &app.session;
	(s.window_focused && app.ui.window_focused())
		.then(|| s.focus_id())
		.flatten()
		.filter(|&id| !s.is_summoned(id))
}

/// A failure arriving after the focused pane's dwell is already in sight.
pub(super) fn acknowledge_in_sight(app: &mut Tern) {
	if let Some((id, None)) = app.inbox.sight
		&& in_sight(app) == Some(id)
		&& let Some(pane) = app.session.pane_mut(id)
	{
		pane.signals.failure_seen = true;
	}
}

/// Pane `pane` stayed in sight [`READ_MS`]: its alert and entries go.
fn read(app: &mut Tern, pane: u64) {
	if app.inbox.sight.map(|(p, _)| p) != Some(pane) {
		return;
	}
	if in_sight(app) == Some(pane) {
		if let Some(sight) = app.inbox.sight.as_mut() {
			sight.1 = None;
		}
		app.session.seen();
		app.render();
	} else {
		// Out of sight since, with no render to notice: the next one starts
		// the wait for whatever is in sight then.
		app.inbox.sight = None;
	}
}

/// What the `alert` world command records on the focused pane happened out
/// of sight: the wait for the pane in sight to be read ends unread.
fn settle_sight(app: &mut Tern) {
	if let Some(owner) = badge_button(app)
		&& let Some((_, timer)) = app.inbox.sight.as_mut()
		&& let Some(timer) = timer.take()
	{
		app.ui.cancel_timer_for(owner, timer);
	}
}

fn badges(app: &mut Tern) {
	let count = needs(app);
	let open = app.inbox.open || super::attention::is_open(app);
	for button in [badge_button(app), foot_button(app)].into_iter().flatten() {
		let ui = &mut app.ui;
		ui.toggle_class(button, "on", open);
		ui.patch_attr(button, "aria-expanded", if open { "true" } else { "false" });
		struct Count;
		ui.memo::<Count, _>(button, (count, stencil_i18n::revision()), |doc, button| {
			patch_count(doc, button, count);
		});
	}
}

/// A pip first appearing pops in; the same node then rolls its digits.
fn patch_count(ui: &mut Document, button: NodeId, count: usize) {
	let keys = Command::Inbox.shortcut();
	let (title, label) = match count {
		0 => (
			tr!("phone.inbox.nothing_needs_you_shortcut", keys = &keys),
			tr!("phone.inbox.inbox").into_owned(),
		),
		n => (
			tr!("phone.inbox.need_attention_shortcut", count = n, keys = &keys,),
			tr!("phone.inbox.inbox_attention", count = n),
		),
	};
	let text = if count > 99 {
		String::from("99+")
	} else {
		count.to_string()
	};
	let pip = child(ui, button, "tn-ib-pip");
	let appears = ui.attr(pip, "hidden").is_some();
	let mounted = ui.attr(button, "title").is_some();
	ui.toggle_class(button, "has", count > 0);
	ui.patch_attr(button, "title", title);
	ui.patch_attr(button, "aria-label", label);
	ui!(patch ui, pip =>
		<span hidden={count == 0}>{(count != 0).then_some(text)}</span>
	);
	if count == 0 {
		ui.remove_class(pip, "pop");
	} else if appears {
		ui.clear_glyph_effects(pip);
		ui.toggle_class(pip, "pop", mounted);
	}
}

fn pip_visible(app: &Tern) -> bool {
	current(app).is_some_and(|button| {
		app.ui
			.attr(child(&app.ui, button, "tn-ib-pip"), "hidden")
			.is_none()
	})
}

/// Takes in what a banner announced as it lands in the bell
/// ([`super::banners`]): the count grows (its pip pops in, or rolls its
/// digits and bumps) and the bell swings.
pub(super) fn land(app: &mut Tern) {
	let shown = pip_visible(app);
	badges(app);
	ring(app, shown);
}

/// The needs-you ladder: a wait turning [`BUMP_AT_MS`] old bumps the bell
/// once; one timer renders at the next step any wait reaches (its pane's
/// ring at [`RING_MS`], the bump), none while nothing waits.
fn sync_ladder(app: &mut Tern) {
	let now = app.ui.now;
	let model = &app.needs.model;
	let waits: Vec<(NeedKey, f64)> = model
		.items()
		.iter()
		.filter(|i| matches!(i.key, NeedKey::Waits(pane) if model.waits(pane)))
		.map(|i| (i.key, i.since))
		.collect();
	app.inbox
		.overdue
		.retain(|k| waits.iter().any(|(w, _)| w == k));
	let mut crossed = false;
	let mut next: Option<f64> = None;
	for &(key, since) in &waits {
		for at in [since + RING_MS, since + BUMP_AT_MS] {
			if at > now {
				next = Some(next.map_or(at, |n| n.min(at)));
			}
		}
		if now - since >= BUMP_AT_MS && !app.inbox.overdue.contains(&key) {
			app.inbox.overdue.push(key);
			crossed = true;
		}
	}
	if app.inbox.ladder.map(|(at, _)| at) != next {
		let owner = badge_button(app).expect("the bell owns its ladder");
		if let Some((_, timer)) = app.inbox.ladder.take() {
			app.ui.cancel_timer_for(owner, timer);
		}
		app.inbox.ladder = next.map(|at| {
			let timer = app.ui.after_for(owner, at - now, move |doc| {
				doc.emit(owner, Clock::Ladder);
			});
			(at, timer)
		});
	}
	if crossed {
		ring(app, pip_visible(app));
	}
}

/// Swings the shown badge's bell and, when its pip was `shown` already,
/// bumps the pip (a pip appearing pops in by itself).
fn ring(app: &mut Tern, shown: bool) {
	let Some(badge) = current(app) else {
		return;
	};
	let sway = TimingFunction::CubicBezier(0.37, 0.0, 0.63, 1.0);
	let tilt = |deg: f32| {
		Keyframe::new()
			.set(P::Transform, Transform::rotate(deg))
			.ease(sway)
	};
	if let Some(bell) = bell(app) {
		let keys = Vec::from([0.0, 16.0, -13.0, 8.0, -4.0, 1.5, 0.0].map(tilt));
		app.ui
			.animate(bell, keys, timing(SWING_MS, TimingFunction::Linear, Fill::None));
	}
	// A pip appearing pops in by itself (`.pop`).
	if shown {
		let keys = Vec::from([1.0, 1.32, 1.0].map(|s| {
			Keyframe::new()
				.set(P::Transform, Transform::scale(s as f32))
				.ease(sway)
		}));
		let pip = child(&app.ui, badge, "tn-ib-pip");
		app.ui
			.animate(pip, keys, timing(BUMP_MS, TimingFunction::Linear, Fill::None));
	}
}

/// What the column shows below Needs you.
fn view(app: &Tern) -> View {
	let s = &app.session;
	let unfolded = &app.inbox.unfolded;
	View {
		working:      working(s),
		working_open: unfolded.contains(&Pile::Working),
		chatty:       chatty(s),
		groups:       history(s, unfolded),
		plans:        tasks::plans(app),
	}
}

/// The panes whose program works, in tab order: it says it works, reports
/// progress, or works on the prompt Carly handed it.
fn working(s: &Session) -> Vec<Work> {
	let mut rows = Vec::new();
	for tab in &s.tabs {
		for id in tab.root.leaves() {
			let Some(p) = s.pane(id) else {
				continue;
			};
			let progress = p.progress();
			let busy = p.state() == Some(State::Working)
				|| p.carly_working()
				|| matches!(progress, Some((ProgressState::Set | ProgressState::Indeterminate, _)));
			if !busy {
				continue;
			}
			let step = p
				.status()
				.and_then(|r| r.msg.clone().or_else(|| r.title.clone()))
				.unwrap_or_default();
			rows.push(Work {
				pane: id,
				label: label(s, id).unwrap_or_default(),
				step,
				progress: match progress {
					Some((ProgressState::Set, pct)) => Some(pct.min(100)),
					_ => None,
				},
				face: Card { mark: None, ..Card::of(s, p) },
			});
		}
	}
	rows
}

/// The chatty tabs' prompts ([`crate::inbox::Inbox::chatty`]).
fn chatty(s: &Session) -> Vec<Chat> {
	s.inbox
		.chatty()
		.filter_map(|(id, bells)| {
			let tab = s.tabs.iter().find(|t| t.id == id)?;
			let face = s
				.pane(tab.focus)
				.map(|p| Card { mark: None, ..Card::of(s, p) });
			Some(Chat { tab: id, label: s.tab_title(tab), bells, face })
		})
		.collect()
}

/// The history: inbox entries that are no needs-you items (finishes,
/// bells), grouped per tab (a parked pane alone), the group with the newest
/// entry first, newest first within each.
fn history(s: &Session, unfolded: &HashSet<Pile>) -> Vec<Group> {
	let mut groups: Vec<Group> = Vec::new();
	for e in s.inbox.entries().iter().filter(|e| !needs_you(e.alert)) {
		let tab = s.pane_tab(e.pane);
		let owner = Owner::of(s, e.pane);
		let Some(row) = Row::of(s, e) else {
			continue;
		};
		if let Some(g) = groups.iter_mut().find(|g| g.owner == owner) {
			g.cards.push(row);
		} else {
			let session = tab
				.map(|t| t.space)
				.or_else(|| s.parked_in(e.pane))
				.filter(|&id| id != s.space)
				.and_then(|id| s.space_of(id))
				.map_or_default(|sp| sp.name.clone());
			groups.push(Group {
				owner,
				title: tab.map_or_else(|| row.label.clone(), |t| s.tab_title(t)),
				session,
				open: unfolded.contains(&Pile::Group(owner)),
				cards: vec![row],
			});
		}
	}
	groups
}

/// Scratch references from a single patch. The document owns the keyed
/// rows; only keyboard stops and running travels cross render boundaries.
type Rows = HashMap<Stop, NodeId>;
/// How each stack showed before a change: folded, and how many rows.
type Stacks = HashMap<Pile, (bool, usize)>;
/// How a row travels into place ([`settle`]): the row, whether it is a card
/// (it grows or shrinks), its depth under a folded stack's front, its delay
/// (ms) and how it comes in when new.
type Travel = (NodeId, bool, usize, f64, Arrival);

fn before_change(
	app: &mut Tern,
	view: &View,
	working: NodeId,
	chats: NodeId,
	history: NodeId,
	swept: bool,
) -> Option<(Places, Stacks)> {
	if app.inbox.needs_h.is_none() {
		return None;
	}
	let ui = &app.ui;
	let old = std::iter::once((Stop::Stack(Pile::Working), working)).chain(
		ui.children(working)
			.iter()
			.chain(ui.children(chats))
			.chain(ui.children(history).iter().flat_map(|group| {
				let host = child(ui, *group, "tn-ib-cards");
				std::iter::once(group).chain(ui.children(host))
			}))
			.filter_map(|&node| ui.state::<Stop>(node).map(|&stop| (stop, node))),
	);
	if old
		.clone()
		.map(|(key, n)| (key, ui.has_class(n, "folded")))
		.eq(view.shape())
	{
		return None;
	}
	let old: Vec<_> = old.collect();
	let keep: HashSet<_> = view.shape().map(|(key, _)| key).collect();
	let mut was = Stacks::default();
	let mut nodes = Vec::with_capacity(old.len() + 3);
	nodes.push(section(app, "schedule"));
	for sec in [section(app, "working"), section(app, "history")] {
		nodes.push(child(ui, sec, "tn-ib-sh"));
	}
	let mut leaving = Vec::new();
	let mut whole = false;
	for (key, root) in old {
		if key == Stop::Stack(Pile::Working) {
			was.insert(Pile::Working, (ui.has_class(root, "folded"), ui.children(root).len()));
			continue;
		}
		nodes.push(root);
		if let Stop::Stack(pile @ Pile::Group(_)) = key {
			let head = child(ui, root, "tn-ib-gh");
			let cards = ui.children(child(ui, root, "tn-ib-cards"));
			let folded = ui.has_class(root, "folded");
			nodes.push(head);
			was.insert(pile, (folded, cards.len()));
			// A group that loses its last pane to a different tab must
			// let the shared key scope reparent that card before pruning.
			whole = !keep.contains(&key)
				&& !cards
					.iter()
					.any(|&n| ui.state::<Stop>(n).is_some_and(|k| keep.contains(k)));
			if whole {
				let mut parts = Vec::new();
				if ui.attr(head, "hidden").is_none() {
					parts.extend(ui.children(head).iter().map(|&n| (n, 1.0)));
				}
				for (i, &card) in cards.iter().enumerate() {
					if !folded || i == 0 {
						parts.push((card, 1.0));
					} else if i <= EDGES {
						parts.push((card, EDGE_DIM[i - 1]));
					}
				}
				leaving.push((root, parts, !folded));
			}
		} else if !whole && !keep.contains(&key) && ui.attr(root, "aria-hidden").is_none() {
			leaving.push((root, vec![(root, 1.0)], false));
		}
	}
	let before = places(app, nodes);
	for &node in before.keys() {
		halt(app, node);
	}
	let mut leavers: Vec<_> = leaving
		.into_iter()
		.filter_map(|(root, parts, apart)| {
			Some(Leaver { root, at: *before.get(&root)?, parts, apart })
		})
		.collect();
	if !leavers.is_empty() {
		leavers.sort_by(|a, b| a.at.y.total_cmp(&b.at.y));
		depart(app, leavers, swept);
	}
	Some((before, was))
}

/// Where `node` shows now ([`Places`]), a travel under way included; `None`
/// while it shows nothing (hidden, or laid out at no size).
fn shown_at(app: &mut Tern, node: NodeId) -> Option<Rect> {
	let scroll = app.ui.node(list_node(app)).scroll;
	let r = app.ui.rect(node).raw();
	(r.w > 0.0 && r.h > 0.0).then(|| Rect::new(r.x + scroll[0], r.y + scroll[1], r.w, r.h))
}

/// Where `nodes` show now.
fn places(app: &mut Tern, nodes: Vec<NodeId>) -> Places {
	nodes
		.into_iter()
		.filter_map(|node| shown_at(app, node).map(|at| (node, at)))
		.collect()
}

/// The spring the rows travel on ([`SPRING`]).
fn spring() -> SpringParams {
	SpringParams::from_duration(SPRING.0, SPRING.1)
}

/// Stops `node`'s travel where it rests.
fn halt(app: &mut Tern, node: NodeId) {
	if let Some(Glide(anim)) = app.ui.take_state(node) {
		app.ui.anim_cancel(anim);
	}
}

/// Has `node`, which showed at `from` and now rests at `to` ([`Places`]),
/// travel there on the rows' spring after `delay` ms, growing or shrinking
/// from the size it showed at when it is a `card` (one turning into a folded
/// stack's edge, or back; other rows only move). It rides `translate` and
/// `scale`, which stand before the row's own `transform`: a folded stack's
/// edge, `depth` levels under its front card (0: a row laid out in the
/// flow), keeps its pose, and the point a card turns about (its foot,
/// `inbox.css`) lands where it rests. Nothing starts for a row that shows
/// where it rests.
fn glide(app: &mut Tern, node: NodeId, from: Rect, to: Rect, card: bool, depth: usize, delay: f64) {
	let zoom = f64::from(app.ui.zoom_of(list_node(app)).factor()).max(f64::EPSILON);
	// A card by its foot, where it turns; any other row by its corner.
	let hold = |r: Rect| {
		if card {
			(f64::from(r.x) + f64::from(r.w) * 0.5, f64::from(r.y) + f64::from(r.h))
		} else {
			(f64::from(r.x), f64::from(r.y))
		}
	};
	let (a, b) = (hold(from), hold(to));
	let d = ((a.0 - b.0) / zoom, (a.1 - b.1) / zoom);
	let grow = (f64::from(from.w / to.w) - 1.0, f64::from(from.h / to.h) - 1.0);
	let scales = card && (grow.0.abs() >= 0.002 || grow.1.abs() >= 0.002);
	if !scales && d.0.abs() < 0.5 && d.1.abs() < 0.5 {
		return;
	}
	// A scale about the row's foot scales its pose's drop too: that comes
	// back out of the travel.
	let pose = EDGE_PX * depth as f64;
	let p = spring();
	let (keys, ms) = spring_frames(p.k, p.c, |x, _, _| {
		let m = 1.0 - x;
		let (sx, sy) = (1.0 + grow.0 * m, 1.0 + grow.1 * m);
		let frame = Keyframe::new()
			.set(P::Translate, Transform::translate(d.0 * m, d.1 * m + (1.0 - sy) * pose));
		if scales {
			frame.set(P::Scale, Transform::scale3d(sx as f32, sy as f32, 1.0))
		} else {
			frame
		}
	});
	let run = Timing { delay, ..timing(ms, TimingFunction::Linear, Fill::Backwards) };
	let anim = app.ui.animate(node, keys, run);
	app.ui.set_state(node, Glide(anim));
}

/// Brings new row `node` in on the rows' spring, fading in over the first
/// part of it to how dim it rests (`depth` levels under a folded stack's
/// front; 0: a row in the flow): from the right, or (a card joining a folded
/// stack behind its front) out from under the card before it.
fn arrive(app: &mut Tern, node: NodeId, how: Arrival, depth: usize) {
	let from = match how {
		Arrival::None => return,
		Arrival::Slide => (ARRIVE_PX, 0.0),
		Arrival::Tuck => (0.0, -EDGE_PX * depth as f64),
	};
	let dim = match depth {
		0 => 1.0,
		depth => EDGE_DIM[depth.min(EDGES) - 1],
	};
	let p = spring();
	let (keys, ms) = spring_frames(p.k, p.c, |x, _, _| {
		let m = 1.0 - x;
		Keyframe::new()
			.set(P::Translate, Transform::translate(from.0 * m, from.1 * m))
			.set(P::Opacity, dim * (x * 1.8).clamp(0.0, 1.0))
	});
	let anim = app
		.ui
		.animate(node, keys, timing(ms, TimingFunction::Linear, Fill::None));
	app.ui.set_state(node, Glide(anim));
}

/// Move outgoing rows out of flow before the keyed patch. The document
/// keeps a subtree with an active exit until its last platter has left.
fn depart(app: &mut Tern, leavers: Vec<Leaver>, swept: bool) {
	let list = list_node(app);
	let ui = &mut app.ui;
	let zoom = ui.zoom_of(list);
	let origin = ui.rect(list).raw();
	let mut nth = 0_usize;
	for Leaver { root, at, parts, apart } in leavers {
		ui.insert_before(list, root, None);
		ui.set_attr(root, "aria-hidden", true);
		ui.remove_attr(root, "id");
		ui.toggle_class(root, "swept", swept);
		ui.style(root)
			.set(P::Left, zoom.local(at.x - origin.x))
			.set(P::Top, zoom.local(at.y - origin.y))
			.set(P::Width, zoom.local(at.w));
		for (part, dim) in parts {
			let delay = if swept {
				nth.min(STAGGER_MAX) as f64 * STAGGER_MS
			} else {
				0.0
			};
			ui.remove_attr(part, "id");
			if ui.attr(part, "aria-selected").is_some() {
				ui.set_attr(part, "aria-selected", "false");
			}
			ui.add_class(part, "tn-ib-leave");
			ui.style(part)
				.var("--ib-delay", VarValue::Milliseconds(delay))
				.var("--ib-alpha", dim as f32);
			nth += usize::from(apart);
		}
		nth += usize::from(!apart);
		ui.exit_node(root, ExitTransition::class("gone"));
	}
}

/// Carry retained rows from their previous geometry. Unfold front to
/// back and fold back to front, bumping a stack as an entry joins it.
fn settle(app: &mut Tern, before: &Places, was: &Stacks, view: &View, nodes: &Rows) {
	let mut steps: Vec<Travel> = Vec::new();
	let mut bumps = Vec::new();
	steps.push((section(app, "schedule"), false, 0, 0.0, Arrival::None));
	{
		let ui = &app.ui;
		for sec in [section(app, "working"), section(app, "history")] {
			steps.push((child(ui, sec, "tn-ib-sh"), false, 0, 0.0, Arrival::None));
		}
		// An empty section's stack is a new one.
		let old = was.get(&Pile::Working).copied().filter(|&(_, n)| n > 0);
		let rows = view.working.iter().map(|w| nodes[&Stop::Working(w.pane)]);
		travel(ui, &mut steps, &mut bumps, rows, view.working_folded(), old, "tn-ib-wic");
		for c in &view.chatty {
			steps.push((nodes[&Stop::Chatty(c.tab)], false, 0, 0.0, Arrival::Slide));
		}
		for g in &view.groups {
			let group = nodes[&Stop::Stack(Pile::Group(g.owner))];
			steps.push((child(ui, group, "tn-ib-gh"), false, 0, 0.0, Arrival::None));
			let cards = g.cards.iter().map(|c| nodes[&Stop::Card(c.key())]);
			let old = was.get(&Pile::Group(g.owner)).copied();
			travel(ui, &mut steps, &mut bumps, cards, g.folded(), old, "tn-ib-icw");
		}
	}
	for (node, card, depth, delay, arrival) in steps {
		match (before.get(&node).copied(), shown_at(app, node)) {
			(Some(from), Some(to)) => glide(app, node, from, to, card, depth, delay),
			(None, Some(_)) => arrive(app, node, arrival, depth),
			_ => {},
		}
	}
	for count in bumps {
		let keys = Vec::from([1.0, COUNT_BUMP, 1.0].map(|s| {
			Keyframe::new()
				.set(P::Scale, Transform::scale(s as f32))
				.ease(TimingFunction::CubicBezier(0.37, 0.0, 0.63, 1.0))
		}));
		app.ui
			.animate(count, keys, timing(BUMP_MS, TimingFunction::Linear, Fill::None));
	}
}

/// Plans how a stack's `rows` (front first) travel onto `steps`, as it
/// shows now (`folded`) from how it showed before (`old`, [`Stacks`];
/// `None`: it is new). The front's count, in its `icon` slot, swells onto
/// `bumps` when a row joined the folded stack.
fn travel(
	ui: &Document,
	steps: &mut Vec<Travel>,
	bumps: &mut Vec<NodeId>,
	rows: impl ExactSizeIterator<Item = NodeId>,
	folded: bool,
	old: Option<(bool, usize)>,
	icon: &str,
) {
	let n = rows.len();
	let turned = old.is_some_and(|(was_folded, _)| was_folded != folded);
	let last = n.saturating_sub(1).min(STAGGER_MAX);
	for (i, row) in rows.enumerate() {
		let depth = if folded { i.min(EDGES) } else { 0 };
		let step = i.min(STAGGER_MAX);
		let delay = match (turned && i > 0, folded) {
			(false, _) => 0.0,
			(true, false) => step as f64 * STAGGER_MS,
			(true, true) => (last - step) as f64 * STAGGER_MS,
		};
		let arrival = match depth {
			_ if i > EDGES && folded => Arrival::None,
			0 => Arrival::Slide,
			// A stack that is new comes in whole.
			_ if old.is_none() => Arrival::Slide,
			_ => Arrival::Tuck,
		};
		steps.push((row, true, depth, delay, arrival));
		if i == 0 && folded && old.is_some_and(|(_, count)| count < n) {
			bumps.push(child(ui, child(ui, row, icon), "tn-ib-cnt"));
		}
	}
}

/// Glides the sections under Needs you to where its new height puts them
/// once layout lands (`finish_shift`).
fn shift_sections(app: &mut Tern) {
	let list = list_node(app);
	app.ui.after_layout(list, move |doc| {
		doc.emit(list, InboxAction::FinishShift);
	});
}

fn finish_shift(app: &mut Tern) {
	let h = if app.inbox.needy {
		let needs = section(app, "needs");
		app.ui.box_size(needs).h
	} else {
		0.0
	};
	let Some(was) = app.inbox.needs_h.replace(h) else {
		return;
	};
	if (h - was).abs() < 0.5 {
		return;
	}
	let zoom = f64::from(app.ui.zoom_of(list_node(app)).factor()).max(f64::EPSILON);
	let p = spring();
	let now = app.ui.now;
	// What is left of the glide under way carries on.
	let left = app
		.inbox
		.shift
		.map_or(0.0, |(at, d)| -d * p.eval(-1.0, 0.0, (now - at) / 1000.0).0);
	let d = left + f64::from(was - h) / zoom;
	app.inbox.shift = Some((now, d));
	let (keys, ms) = spring_frames(p.k, p.c, |x, _, _| {
		Keyframe::new().set(P::Translate, Transform::translate(0.0, d * (1.0 - x)))
	});
	for class in ["working", "history", "tn-ib-none"] {
		let sec = section(app, class);
		halt(app, sec);
		let anim = app
			.ui
			.animate(sec, keys.clone(), timing(ms, TimingFunction::Linear, Fill::None));
		app.ui.set_state(sec, Glide(anim));
	}
}

/// One key domain for all history cards, including cards that moved to
/// another tab. The framework moves, patches or retires each row once.
fn patch_rows(
	app: &mut Tern,
	view: &View,
	working: NodeId,
	chats: NodeId,
	history: NodeId,
) -> Rows {
	let less = child(&app.ui, child(&app.ui, section(app, "working"), "tn-ib-sh"), "tn-ib-less");
	let ui = &mut app.ui;
	let mut roots = Rows::default();
	ui!(patch ui, working =>
		<div>
			for w in &view.working, key = w.pane {
				<div ref={roots.entry(Stop::Working(w.pane)).or_default()}
					class="tn-ib-wr" role="option" aria-selected="false"
					id={format!("tn-ib-w-{}", w.pane)}/>
			}
		</div>
	);
	let folded = view.working_folded();
	ui.toggle_class(working, "folded", folded);
	let edges = if folded {
		(view.working.len() - 1).min(EDGES)
	} else {
		0
	};
	ui.style(working).var("--edges", edges);
	ui.set_attr(less, "hidden", !(view.working_open && view.working.len() > 1));
	for (i, w) in view.working.iter().enumerate() {
		work_row(ui, roots[&Stop::Working(w.pane)], view, i);
	}
	ui!(patch ui, chats =>
		<div>
			for c in &view.chatty, key = c.tab {
				<div ref={roots.entry(Stop::Chatty(c.tab)).or_default()}
					class="tn-ib-card tn-ib-chat" role="option" aria-selected="false"
					id={format!("tn-ib-k-{}", c.tab)}
					on:pointermove={InboxAction::Hover(Stop::Chatty(c.tab))}/>
			}
		</div>
	);
	for chat in &view.chatty {
		chat_row(ui, roots[&Stop::Chatty(chat.tab)], chat);
	}
	ui!(patch ui, history =>
		<div>
			for group in &view.groups, key = group.owner {
				<div ref={roots.entry(Stop::Stack(Pile::Group(group.owner))).or_default()}
					class="tn-ib-grp" role="group" aria-label={&group.title}
					class:folded={group.folded()}>
					<div class="tn-ib-gh" hidden>
						<span class="tn-ib-gt">{&group.title}</span>
						<span class="tn-ib-gs">{&group.session}</span>
						<button class="tn-ib-less" tabindex="-1"
							on:click={InboxAction::Fold(Pile::Group(group.owner))}>{tr!("phone.inbox.show_less")}</button>
						<button class="tn-ib-gx" tabindex="-1" aria-label={tr!("phone.inbox.clear_group")}
							title={tr!("phone.inbox.clear_group")}
							on:click={InboxAction::Dismiss(Stop::Stack(Pile::Group(group.owner)))}><i:x/></button>
					</div>
					<div class="tn-ib-cards">
						for row in &group.cards, key = row.key() {
							<div key-scope=entries ref={roots.entry(Stop::Card(row.key())).or_default()}
								class="tn-ib-card" role="option" aria-selected="false"/>
						}
					</div>
				</div>
			}
		</div>
	);
	for group in &view.groups {
		let root = roots[&Stop::Stack(Pile::Group(group.owner))];
		let open = group.open && group.cards.len() > 1;
		if ui.has_class(root, "open") != open {
			ui.toggle_class(root, "open", open);
			let head = child(ui, root, "tn-ib-gh");
			if open {
				ui.cancel_exit(head);
				ui.set_attr(head, "hidden", false);
			} else {
				motion::leave(ui, head, move |doc| doc.set_attr(head, "hidden", true));
			}
		}
		let edges = if group.folded() {
			(group.cards.len() - 1).min(EDGES)
		} else {
			0
		};
		ui.style(root).var("--edges", edges);
		for (i, row) in group.cards.iter().enumerate() {
			let node = roots[&Stop::Card(row.key())];
			history_row(ui, node, &app.session, group, i, row);
		}
	}
	for (&source, &node) in &roots {
		if ui.state::<Stop>(node).is_none() {
			ui.set_state(node, source);
		}
	}
	roots
}

/// Patches the agenda as one platter, with task rows keyed independently
/// from notification entries so clearing the inbox cannot sweep them.
fn patch_plans(app: &mut Tern, plans: &[Plan]) {
	let section = section(app, "schedule");
	let root = plan_list(app);
	let ui = &mut app.ui;
	ui.set_attr(section, "hidden", plans.is_empty());
	let next = plans.iter().find(|p| p.next.is_some()).map(|p| p.id);
	ui!(patch ui, root =>
		<div>
			for (plan, detail) in plans.iter().map(|p| (p, p.detail())), key = plan.id {
				<div class="tn-ib-plan" class:next={Some(plan.id) == next} class:running={plan.running}
					class:failed={plan.failing.is_some() && !plan.running}
					role="option" id={format!("tn-ib-task-{}", plan.id.0)}
					title={plan.last.as_ref().map(|last| tr!("phone.attention.last_run", time = last))}
					on:pointermove={InboxAction::Hover(Stop::Task(plan.id))}
					on:click={InboxAction::Pick(Stop::Task(plan.id))}>
					<span class="tn-ib-tick" aria-hidden="true"><i:{plan_icon(plan)}/></span>
					<div class="tn-ib-tx">
						<div class="tn-ib-t">{&plan.title}</div>
						if !detail.is_empty() {
							<div class="tn-ib-plan-note">{detail.as_ref()}</div>
						}
					</div>
					if let Some(time) = &plan.next {
						<span class="tn-ib-plan-time">{time}</span>
					}
					<span class="tn-ib-plan-chev" aria-hidden="true"><i:chev-r/></span>
				</div>
			}
		</div>
	);
	for (i, plan) in plans.iter().enumerate() {
		let row = ui.children(root)[i];
		ui.set_state(row, Stop::Task(plan.id));
	}
}

/// The agenda glyph for a task's current state.
pub(super) fn plan_icon(plan: &Plan) -> Icon {
	if plan.running {
		Icon::Sparkle
	} else if plan.failing.is_some() {
		Icon::Warn
	} else if plan.paused {
		Icon::Pause
	} else if plan.watch {
		Icon::Eye
	} else {
		Icon::Clock
	}
}

/// Patches working row `i` of `view` into `root`: folded, the front row
/// wears the stack's count and the rows behind it show as its edges.
fn work_row(ui: &mut Document, root: NodeId, view: &View, i: usize) {
	let work = &view.working[i];
	let folded = view.working_folded();
	let count = folded && i == 0;
	let edge = folded && i > 0;
	let expanded =
		(i == 0 && view.working.len() > 1).then_some(if folded { "false" } else { "true" });
	let stop = if folded {
		Stop::Stack(Pile::Working)
	} else {
		Stop::Working(work.pane)
	};
	let label = work.face.beside(work.label.clone());
	let step = (!work.step.is_empty()).then_some(work.step.as_str());
	let description = if count {
		tr!("phone.inbox.working_stack", count = view.working.len())
	} else if let Some(step) = step {
		format!("{label} · {step}")
	} else {
		label.clone()
	};
	let mut fill = NodeId::default();
	ui!(patch ui, root =>
		<div class:ind={work.progress.is_none()}
			class:e1={edge && i == 1} class:e2={edge && i == 2} class:far={edge && i > EDGES}
			aria-hidden={edge} aria-expanded={expanded} aria-label={description}
			on:pointermove={InboxAction::Hover(stop)} on:click={InboxAction::Pick(stop)}>
			<span class="tn-ib-wic" aria-hidden="true">
				<span class="tn-ib-wdk" memo={work.face}>
					{|doc, parent| super::deck::mount(doc, parent,
						&super::deck::Deck { cards: vec![work.face], ..Default::default() }, None)}
				</span>
				<span class="tn-ib-cnt" hidden={!count}>{count.then(|| view.working.len().to_string())}</span>
			</span>
			<div class="tn-ib-wtx">
				<div class="tn-ib-wl">
					<span class="tn-ib-wn">{label}</span>
					if let Some(step) = step {
						<span class="tn-ib-ws">{step}</span>
					}
					<span class="tn-ib-wp">{work.progress.map(|p| format!("{p}%"))}</span>
				</div>
				<div class="tn-ib-bar" aria-hidden="true"><span ref={&mut fill} class="tn-ib-fill"/></div>
			</div>
		</div>
	);
	ui.style(fill)
		.var("--v", work.progress.map_or(0.0, f32::from) / 100.0);
}

fn chat_row(ui: &mut Document, root: NodeId, chat: &Chat) {
	let title = chat
		.face
		.map_or_else(|| chat.label.clone(), |f| f.beside(chat.label.clone()));
	let body = tr!("phone.inbox.rang_the_bell_times", count = chat.bells);
	let mut icon = NodeId::default();
	ui!(patch ui, root =>
		<div aria-label={format!("{title} · {body}")}>
			<span class="tn-ib-icw" aria-hidden="true"><span ref={&mut icon} class="tn-bn-ic tn-ib-ic"/></span>
			<div class="tn-ib-tx">
				<div class="tn-ib-hd"><span class="tn-ib-t">{title}</span></div>
				<div class="tn-ib-b">{body}</div>
				<div class="tn-ib-acts">
					<button class="tn-ib-act" tabindex="-1" on:click={InboxAction::Keep(chat.tab)}>{tr!("phone.inbox.keep")}</button>
					<button class="tn-ib-act" tabindex="-1" on:click={InboxAction::Mute(chat.tab)}>{tr!("phone.banners.mute_this_tab")}</button>
				</div>
			</div>
		</div>
	);
	banners::icon(ui, icon, chat.face, Alert::Bell);
}

fn history_row(ui: &mut Document, root: NodeId, s: &Session, group: &Group, i: usize, row: &Row) {
	let face = s
		.pane(row.pane)
		.map(|p| Card { mark: None, ..Card::of(s, p) });
	let label = face.map_or_else(|| row.label.clone(), |f| f.beside(row.label.clone()));
	let (line, machine) = row.line();
	let folded = group.folded();
	let count = folded && i == 0;
	let edge = folded && i > 0;
	let expanded =
		(i == 0 && group.cards.len() > 1).then_some(if folded { "false" } else { "true" });
	let description = if count {
		tr!("phone.inbox.stack_label", label = &group.title, count = group.cards.len())
	} else {
		format!("{} · {line}", row.label)
	};
	let key = row.key();
	let stop = if folded {
		Stop::Stack(Pile::Group(group.owner))
	} else {
		Stop::Card(key)
	};
	let mut icon = NodeId::default();
	let mut body = NodeId::default();
	ui!(patch ui, root =>
		<div id={format!("tn-ib-c-{}-{:?}", key.0, key.1)}
			class:e1={edge && i == 1} class:e2={edge && i == 2} class:far={edge && i > EDGES}
			class:counted={count} aria-hidden={edge} aria-expanded={expanded} aria-label={description}
			title={tr!("phone.inbox.item_title", what = phrase(row.alert), label = &label, detail = &line,)}
			on:pointermove={InboxAction::Hover(stop)} on:click={InboxAction::Pick(stop)}>
			<span class="tn-ib-icw" aria-hidden="true">
				<span ref={&mut icon} class="tn-bn-ic tn-ib-ic"/>
				<span class="tn-ib-cnt" hidden={!count}>{count.then(|| group.cards.len().to_string())}</span>
			</span>
			<div class="tn-ib-tx">
				<div class="tn-ib-hd">
					<span class="tn-ib-t">{label}</span>
					<span class="tn-ib-s">{&group.session}</span>
					<span class="tn-ib-meta">
						if row.count > 1 {
							<span class="tn-ib-rep" title={tr!("phone.inbox.repeat_hint")}>{tr!("phone.inbox.repeated", count = row.count)}</span>
						}
						if row.parked {
							<span class="tn-ib-pk" title={tr!("phone.inbox.parked_hint")}><span aria-hidden="true"><i:cards/></span>{tr!("phone.inbox.parked")}</span>
						}
						if let Some(ago) = &row.ago {
							<span class="tn-ib-ago">{ago}</span>
						}
					</span>
				</div>
				<div ref={&mut body} class="tn-ib-b"/>
			</div>
			<button class="tn-ib-x" tabindex="-1" aria-label={tr!("phone.inbox.dismiss_2")} title={tr!("phone.inbox.dismiss_3", shortcut = stencil_kit::named_chord(&["backspace"]))}
				on:click={move |doc, ev| {
					ev.stop();
					doc.emit(ev.current, InboxAction::Dismiss(stop));
				}}><i:x/></button>
		</div>
	);
	banners::icon(ui, icon, face, row.alert);
	detail(ui, body, &line, machine);
}

/// A machine line gives way in its longest part, keeping the facts beside
/// it whole. A repeat can switch between this shape and plain prose.
pub(super) fn detail(ui: &mut Document, host: NodeId, line: &str, machine: bool) {
	let give = if machine {
		line
			.split(" · ")
			.enumerate()
			.max_by_key(|(i, part)| (part.len(), std::cmp::Reverse(*i)))
			.map(|(i, _)| i)
	} else {
		None
	};
	ui!(patch ui, host =>
		<div>
			if machine {
				for (i, part) in line.split(" · ").enumerate(), key = i {
					<span class:give={Some(i) == give}>{(i != 0).then_some(" · ")}{part}</span>
				}
			} else {
				{line}
			}
		</div>
	);
}

/// An alert's icon and tone class.
pub(super) const fn look(alert: Alert) -> (Icon, &'static str) {
	match alert {
		Alert::Bell => (Icon::Bell, "bell"),
		Alert::Done(0) => (Icon::Check, "done"),
		Alert::Done(_) => (Icon::Warn, "failed"),
		Alert::Exited(_) => (Icon::Stop, "failed"),
		Alert::Waiting => (Icon::Message, "waiting"),
		Alert::Finished => (Icon::Check, "done"),
		Alert::Failed => (Icon::Warn, "failed"),
	}
}

/// Keep the selection on its source. A stack hands it to its front card,
/// a card back to its folded group, a lost source to the next visible row.
fn sync_stops(app: &mut Tern, view: &View) {
	let stops: Vec<Stop> = view.stops();
	let sel = app.inbox.sel.and_then(|sel| {
		if stops.contains(&sel) {
			return Some(sel);
		}
		match sel {
			Stop::Stack(Pile::Working) => view.working.first().map(|w| Stop::Working(w.pane)),
			Stop::Stack(Pile::Group(owner)) => view
				.group(owner)
				.and_then(|g| g.cards.first())
				.map(|c| Stop::Card(c.key())),
			Stop::Working(pane) => (view.working_folded()
				&& view.working.iter().any(|w| w.pane == pane))
			.then_some(Stop::Stack(Pile::Working)),
			Stop::Card(key) => view
				.group_of(key)
				.filter(|g| g.folded())
				.map(|g| Stop::Stack(Pile::Group(g.owner))),
			Stop::Needs | Stop::Chatty(_) | Stop::Task(_) => None,
		}
	});
	let needy = app.inbox.needy;
	// Needs you is a stop only while it shows; the selection lands there by
	// entering it ([`enter_needs`]), never by falling back.
	let sel = sel
		.or_else(|| (needy && app.inbox.sel == Some(Stop::Needs)).then_some(Stop::Needs))
		.or_else(|| {
			let had_needs = app.inbox.stops.first().is_some_and(|&s| s == Stop::Needs);
			let index = app.inbox.at.saturating_sub(usize::from(had_needs));
			stops.get(index.min(stops.len().saturating_sub(1))).copied()
		});
	app.inbox.stops.clear();
	if needy && needs_host(app).is_some() {
		app.inbox.stops.push(Stop::Needs);
	}
	app.inbox.stops.extend(stops);
	if app.inbox.sel == Some(Stop::Needs) && sel != Some(Stop::Needs) {
		needs::leave(app, Shelf::Center);
	}
	app.inbox.sel = sel;
	select(app);
}

/// Marks the selected stop (shaded while the keys moved it, `inbox.css`)
/// and, when the keys moved it, scrolls it into view.
fn select(app: &mut Tern) {
	let list = list_node(app);
	let at = app
		.inbox
		.sel
		.and_then(|sel| app.inbox.stops.iter().position(|&s| s == sel));
	// Needs you marks its own selection.
	let node = at
		.map(|i| app.inbox.stops[i])
		.filter(|&s| s != Stop::Needs)
		.and_then(|s| stop_node(app, s));
	if let Some(i) = at {
		app.inbox.at = i;
	}
	let can_fold_escape = app.inbox.sel.and_then(|sel| open_stack(app, sel)).is_some();
	let old = marked_node(app);
	app.ui.set_state(list, InboxKeyState {
		in_needs: app.inbox.sel == Some(Stop::Needs),
		can_fold_escape,
	});
	let ui = &mut app.ui;
	let reveal = app.inbox.keyed && (old != node || !ui.has_class(list, "kb"));
	if let Some(old) = old
		&& Some(old) != node
	{
		ui.set_attr(old, "aria-selected", "false");
	}
	ui.toggle_class(list, "kb", app.inbox.keyed);
	let Some(node) = node else {
		ui.remove_attr(list, "aria-activedescendant");
		return;
	};
	ui.set_attr(node, "aria-selected", "true");
	if let Some(id) = ui.attr(node, "id").and_then(|v| v.text().map(String::from)) {
		ui.set_attr(list, "aria-activedescendant", id);
	}
	if reveal {
		ui.scroll_into_view(node, ScrollBlock::Nearest);
	}
}

/// The pointer rests on `stop`: it is selected, without the keys' shade.
fn hover(app: &mut Tern, stop: Stop) {
	if app.inbox.sel == Some(stop) && !app.inbox.keyed {
		return;
	}
	if app.inbox.sel == Some(Stop::Needs) {
		needs::leave(app, Shelf::Center);
	}
	app.inbox.sel = Some(stop);
	app.inbox.keyed = false;
	select(app);
}

/// Moves the selection `by` stops (negative: up), stopping at the ends.
fn step(app: &mut Tern, by: isize) {
	let n = app.inbox.stops.len();
	if n == 0 {
		return;
	}
	let at = app
		.inbox
		.sel
		.and_then(|sel| app.inbox.stops.iter().position(|&s| s == sel));
	let to = match at {
		Some(i) => i.saturating_add_signed(by).min(n - 1),
		None if by < 0 => n - 1,
		None => 0,
	};
	// Into Needs you from below: its last card.
	if app.inbox.stops.get(to).copied() == Some(Stop::Needs) && by < 0 {
		if needs::enter(app, Shelf::Center, At::Last) {
			enter_needs(app);
		}
		return;
	}
	to_stop(app, to);
}

/// Selects stop number `i` from the keys (Needs you: its first card).
fn to_stop(app: &mut Tern, i: usize) {
	let stop = app.inbox.stops.get(i).copied();
	if stop == Some(Stop::Needs) {
		if needs::enter(app, Shelf::Center, At::First) {
			enter_needs(app);
		}
		return;
	}
	if app.inbox.sel == Some(Stop::Needs) {
		needs::leave(app, Shelf::Center);
	}
	app.inbox.sel = stop;
	app.inbox.keyed = true;
	select(app);
}

/// Unfolds (`open`) or folds `pile`, the selection following it (to its
/// front row once unfolded, [`sync_stops`], or to the stack).
fn fold(app: &mut Tern, pile: Pile, open: bool) {
	if open {
		app.inbox.unfolded.insert(pile);
	} else {
		app.inbox.unfolded.remove(&pile);
	}
	app.inbox.sel = Some(Stop::Stack(pile));
	app.render();
	focus_list(app);
}

/// The stack row `stop` is in, while it shows unfolded.
fn open_stack(app: &Tern, stop: Stop) -> Option<Pile> {
	match stop {
		// Working rows are stops of their own only unfolded: two of them
		// make an unfolded stack.
		Stop::Working(_) => app
			.inbox
			.stops
			.iter()
			.filter(|s| matches!(s, Stop::Working(_)))
			.nth(1)
			.map(|_| Pile::Working),
		Stop::Card(key) => {
			let owner = Owner::of(&app.session, key.0);
			let pile = Pile::Group(owner);
			(app.inbox.unfolded.contains(&pile) && entries(&app.session, owner).nth(1).is_some())
				.then_some(pile)
		},
		Stop::Needs | Stop::Chatty(_) | Stop::Stack(_) | Stop::Task(_) => None,
	}
}

/// Resolve commands against the live log: a repeat has the same card key
/// but a different sequence number.
fn entries(session: &Session, owner: Owner) -> impl Iterator<Item = &Entry> {
	session
		.inbox
		.entries()
		.iter()
		.filter(move |e| !needs_you(e.alert) && Owner::of(session, e.pane) == owner)
}

fn sequence(session: &Session, key: CardKey) -> Option<u64> {
	session
		.inbox
		.entries()
		.iter()
		.find(|e| !needs_you(e.alert) && (e.pane, Kind::of(e.alert)) == key)
		.map(|e| e.seq)
}

/// Picks `stop` (Enter, a click): a folded stack unfolds, a card or working
/// row goes to its pane, a chatty prompt keeps its tab.
fn pick(app: &mut Tern, stop: Stop) {
	match stop {
		Stop::Needs => {},
		Stop::Working(pane) => peek(app, pane),
		Stop::Chatty(tab) => keep(app, tab),
		Stop::Stack(pile) => fold(app, pile, true),
		Stop::Card((pane, _)) => jump(app, pane),
		Stop::Task(task) => {
			close(app);
			prefs::open_carly_tasks(app, Some(task));
		},
	}
}

/// Dismisses `stop` (⌫, its ×): a card's entry, a folded history stack's
/// every entry; a chatty prompt is kept.
fn dismiss(app: &mut Tern, stop: Stop) {
	match stop {
		Stop::Needs | Stop::Working(_) | Stop::Stack(Pile::Working) | Stop::Task(_) => return,
		Stop::Chatty(tab) => {
			keep(app, tab);
			return;
		},
		Stop::Stack(Pile::Group(owner)) => {
			dismiss_group(app, owner);
			return;
		},
		Stop::Card(key) => {
			if let Some(seq) = sequence(&app.session, key) {
				app.session.dismiss_entry(seq);
			}
		},
	}
	sweep(app);
}

/// Shows what a dismissal just took from the session: its rows slide away
/// to the right ([`depart`]), and the list keeps the keys.
fn sweep(app: &mut Tern) {
	app.inbox.swept = true;
	app.render();
	focus_list(app);
}

/// Dismisses every entry in the group of `owner`.
fn dismiss_group(app: &mut Tern, owner: Owner) {
	let seqs: Vec<_> = entries(&app.session, owner).map(|e| e.seq).collect();
	app.session.take_entries(&seqs);
	app.inbox.unfolded.remove(&Pile::Group(owner));
	sweep(app);
}

/// Clears the history (the section's ×): every entry that is no needs-you
/// item.
fn clear_history(app: &mut Tern) {
	let seqs: Vec<u64> = app
		.session
		.inbox
		.entries()
		.iter()
		.filter(|e| !needs_you(e.alert))
		.map(|e| e.seq)
		.collect();
	app.session.take_entries(&seqs);
	sweep(app);
}

/// Keeps hearing chatty tab `tab`: its prompt goes.
fn keep(app: &mut Tern, tab: u64) {
	app.session.inbox.keep(tab);
	sweep(app);
}

/// Mutes chatty tab `tab`: nothing it does is recorded, its entries go.
fn mute(app: &mut Tern, tab: u64) {
	app.session.mute_tab(tab, true);
	sweep(app);
}

/// Gives the list the keyboard back after a button in it took a press.
pub(super) fn focus_list(app: &mut Tern) {
	if app.inbox.open {
		let list = list_node(app);
		app.ui.focus(list);
	}
}

/// Peeks at pane `pane` ([`summon::peek`]: over the stage, or focused in the
/// tab shown) and closes the column.
fn peek(app: &mut Tern, pane: u64) {
	close(app);
	summon::peek(app, pane);
}

/// Goes to pane `pane` (switching tab and session; seeing it clears its
/// entries) and closes the column.
fn jump(app: &mut Tern, pane: u64) {
	app.session.focus(pane);
	close(app);
	app.ui.blur();
	stage::focus_grid(app);
}

/// Clears every entry (Clear needs-attention inbox); the column stays open.
pub fn clear_all(app: &mut Tern) {
	app.session.clear_inbox();
	sweep(app);
}

/// Picks the selection, as ↵ does; false when the column is closed or has
/// no selection.
pub fn go(app: &mut Tern) -> bool {
	let Some(sel) = app.inbox.sel.filter(|_| app.inbox.open) else {
		return false;
	};
	pick(app, sel);
	true
}

/// The selected history entry's sequence number (a folded stack's front
/// one) while the column is open.
pub fn selected(app: &Tern) -> Option<u64> {
	match app.inbox.sel.filter(|_| app.inbox.open)? {
		Stop::Card(key) => sequence(&app.session, key),
		Stop::Stack(Pile::Group(owner)) => entries(&app.session, owner).next().map(|e| e.seq),
		Stop::Needs
		| Stop::Working(_)
		| Stop::Chatty(_)
		| Stop::Stack(Pile::Working)
		| Stop::Task(_) => None,
	}
}

/// Peek next waiting (⇧⌘U): peeks at the pane that has waited on you
/// longest out of sight ([`summon::peek`]); again, at the next one, round.
pub fn peek_next_waiting(app: &mut Tern) {
	let model = &app.needs.model;
	let mut waiting: Vec<(f64, u64)> = model
		.items()
		.iter()
		.filter(|i| !i.in_sight)
		.filter_map(|i| match i.key {
			NeedKey::Waits(pane) if model.waits(pane) => Some((i.since, pane)),
			_ => None,
		})
		.collect();
	waiting.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
	let panes: Vec<u64> = waiting.into_iter().map(|(_, pane)| pane).collect();
	let next = app
		.inbox
		.peeked
		.and_then(|last| panes.iter().position(|&p| p == last))
		.map_or(0, |i| i + 1);
	let Some(&pane) = panes.get(next).or_else(|| panes.first()) else {
		return;
	};
	app.inbox.peeked = Some(pane);
	peek(app, pane);
}

/// The column's keys, while its list has focus (a button in it takes its
/// own): ↑↓ (j/k, ⌃P/⌃N), Home/End select; Space and →/← unfold and fold;
/// ↵ picks; ⌫ dismisses, ⌘⌫ the selection's whole group; Esc folds an
/// unfolded stack before it closes the column.
fn keydown(app: &mut Tern, key: Key, m: Modifiers) {
	if app.inbox.sel == Some(Stop::Needs) && !m.alt && !m.secondary {
		let list = list_node(app);
		match needs::key(app, Shelf::Center, key, m, list) {
			Edge::Ignored => {},
			edge => {
				needs_edge(app, edge);
				return;
			},
		}
	}
	if m.alt || (m.primary && key != Key::Backspace) {
		return;
	}
	let sel = app.inbox.sel;
	match key {
		Key::Down => step(app, 1),
		Key::Char('j') if !m.secondary => step(app, 1),
		Key::Char('n') if m.secondary => step(app, 1),
		Key::Up => step(app, -1),
		Key::Char('k') if !m.secondary => step(app, -1),
		Key::Char('p') if m.secondary => step(app, -1),
		Key::Home => to_stop(app, 0),
		Key::End => to_stop(app, app.inbox.stops.len().saturating_sub(1)),
		Key::Space | Key::Right | Key::Left => {
			let Some(sel) = sel else {
				return;
			};
			match (sel, key) {
				(Stop::Stack(pile), Key::Space | Key::Right) => fold(app, pile, true),
				(Stop::Card(_) | Stop::Working(_), Key::Space | Key::Left) => {
					match open_stack(app, sel) {
						Some(pile) => fold(app, pile, false),
						None => return,
					}
				},
				_ => return,
			}
		},
		Key::Enter => match sel {
			Some(sel) => pick(app, sel),
			None => return,
		},
		Key::Backspace if m.primary => match sel {
			Some(Stop::Stack(Pile::Group(owner))) => dismiss_group(app, owner),
			Some(stop @ Stop::Card(_)) => match open_stack(app, stop) {
				Some(Pile::Group(owner)) => dismiss_group(app, owner),
				_ => dismiss(app, stop),
			},
			_ => return,
		},
		Key::Backspace | Key::Delete => match sel {
			Some(sel) => dismiss(app, sel),
			None => return,
		},
		// Esc steps back one level: an unfolded stack folds; else the
		// column's layer closes it.
		Key::Escape => match sel.and_then(|sel| open_stack(app, sel)) {
			Some(pile) => fold(app, pile, false),
			None => return,
		},
		_ => return,
	}
}

/// Fits the column to the window: the stylesheet stands it at the right
/// edge from under the bar to the foot; the dock layout ends it at the
/// dock's top instead. Where it reaches over the dock it stands on it
/// (`.docked`), rising out of the bell; in a window too wide for that it
/// slides in from the edge.
fn place(app: &mut Tern) {
	let root = app.inbox.root;
	use stencil_ui::top_layer::{Anchor, AnchorGeometry, AnchorPlacement, AnchorSizing};
	if super::shell::layout(app) != Some(crate::settings::Layout::Dock) {
		app.ui.set_layer_anchor(root, None);
		return;
	}
	let edge = super::tabbar::strip(app);
	let control = current(app).unwrap_or(edge);
	app.ui
		.observe_layer_anchor(root, |doc, node, p: AnchorGeometry| {
			doc.toggle_class(node, "docked", p.joined);
			doc.style(node)
				.var(
					"--dock-anchor",
					super::dock::anchor(p.reference.center().x, p.bounds.x, p.bounds.w),
				)
				.var("--dock-control-width", Length::Px(p.reference.w / p.zoom));
		});
	app.ui.set_layer_anchor_sizing(
		root,
		Some(AnchorPlacement {
			anchor: Anchor::Node(control),
			prefer: stencil_ui::placement::Side::Above,
			gap:    0.0,
			margin: 0.0,
		}),
		AnchorSizing::EndAt(edge),
	);
}

/// The `alert` world command: an entry on the focused pane, as if it happened
/// out of sight (headless scenarios have no clocks or real agents).
///
/// The details are what the inbox would show: a bell's (none or empty: the
/// pane's label), a finished command's line with its status and duration, the
/// waiting message.
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Seed {
	/// Records a bell rung on the focused pane, with its detail.
	#[op("alert bell [{detail}]")]
	Bell(Option<String>),
	/// Records a command on the focused pane finishing with a status, after
	/// running that many seconds.
	#[op("alert done {status} {command} [{seconds}]")]
	Done {
		/// Its exit status.
		status:  i32,
		/// Its command line.
		command: String,
		/// How long it ran (s).
		seconds: Option<u64>,
	},
	/// Records the focused pane's program exiting with a status.
	#[op("alert exited {status}")]
	Exited(i32),
	/// Records the focused pane waiting for you, with its message.
	#[op("alert waiting {message}")]
	Waiting(String),
	/// Records the focused pane's program saying it finished, with its
	/// message (none: the pane's label).
	#[op("alert finished [{message}]")]
	Finished(Option<String>),
	/// Records the focused pane's program saying it failed, with its message
	/// (none: the pane's label).
	#[op("alert failed [{message}]")]
	Failed(Option<String>),
}

impl Seed {
	/// Records the entry on the focused pane, out of sight: staying on the
	/// pane does not read it ([`settle_sight`]).
	pub fn apply(&self, app: &mut Tern) -> Result<(), String> {
		sync_sight(app);
		settle_sight(app);
		let s = &mut app.session;
		let pane = s
			.focused()
			.ok_or_else(|| tr!("phone.inbox.no_pane_has_focus").into_owned())?;
		let (alert, detail) = match self {
			Self::Bell(detail) => (
				Alert::Bell,
				detail
					.clone()
					.filter(|d| !d.is_empty())
					.unwrap_or_else(|| pane.label()),
			),
			Self::Done { status, command, seconds } => {
				(Alert::Done(*status), done_detail(command, *status, seconds.map(Duration::from_secs)))
			},
			Self::Exited(status) => {
				(Alert::Exited(*status), exited_detail(*status, &s.place(pane).label))
			},
			Self::Waiting(message) => (Alert::Waiting, message.clone()),
			Self::Finished(message) => {
				(Alert::Finished, message.clone().unwrap_or_else(|| pane.label()))
			},
			Self::Failed(message) => (Alert::Failed, message.clone().unwrap_or_else(|| pane.label())),
		};
		let id = pane.id;
		s.record(id, alert, detail);
		Ok(())
	}
}

/// The `inbox` world command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub enum Op {
	/// Opens the Notification Center.
	#[op("inbox")]
	Open,
	/// Picks the Notification Center's selection, as Enter does.
	#[op("inbox go")]
	Go,
	/// Clears the inbox.
	#[op("inbox clear")]
	Clear,
	/// Closes the Notification Center.
	#[op("inbox close")]
	Close,
}

impl Op {
	/// Runs it; `inbox go` fails without an open column and a selection.
	pub fn run(self, app: &mut Tern) -> Result<(), String> {
		match self {
			Self::Open => {
				if !app.inbox.open {
					open(app, Select::First);
				}
			},
			Self::Go => {
				if !go(app) {
					return Err(tr!("phone.inbox.the_inbox_is_closed_or_empty").into_owned());
				}
			},
			Self::Clear => clear_all(app),
			Self::Close => close(app),
		}
		Ok(())
	}
}

/// What `stop` is, for `state`.
fn stop_state(stop: Stop) -> serde_json::Value {
	match stop {
		Stop::Needs => serde_json::json!("needs"),
		Stop::Working(pane) => serde_json::json!({ "working": pane }),
		Stop::Chatty(tab) => serde_json::json!({ "chatty": tab }),
		Stop::Stack(Pile::Working) => serde_json::json!("working_stack"),
		Stop::Stack(Pile::Group(Owner::Tab(tab))) => serde_json::json!({ "stack": tab }),
		Stop::Stack(Pile::Group(Owner::Parked(pane))) => {
			serde_json::json!({ "stack_parked": pane })
		},
		Stop::Card((pane, kind)) => serde_json::json!({ "card": pane, "kind": format!("{kind:?}") }),
		Stop::Task(id) => serde_json::json!({ "task": id.0 }),
	}
}

/// The inbox for `state`, as JSON.
///
/// Open, the selected entry, every entry (newest first) with its session,
/// the banners announcing them, and while open the Notification Center's
/// sections (needs you shown, working rows, chatty tabs, history groups) and
/// selection.
pub fn state(app: &Tern) -> serde_json::Value {
	let s = &app.session;
	let entries: Vec<serde_json::Value> = s
		.inbox
		.entries()
		.iter()
		.map(|e| {
			let space = s.pane_tab(e.pane).map(|t| t.space);
			let (kind, status) = match e.alert {
				Alert::Bell => ("bell", None),
				Alert::Done(status) => ("done", Some(status)),
				Alert::Exited(status) => ("exited", Some(status)),
				Alert::Waiting => ("waiting", None),
				Alert::Finished => ("finished", None),
				Alert::Failed => ("failed", None),
			};
			serde_json::json!({
				"seq": e.seq,
				"pane": e.pane,
				"space": space,
				"session": space.and_then(|id| s.space_of(id)).map(|sp| sp.name.clone()),
				"kind": kind,
				"status": status,
				"detail": e.detail,
				"count": e.count,
			})
		})
		.collect();
	let center = app.inbox.open.then(|| {
		let v = view(app);
		serde_json::json!({
			"needs": app.inbox.needy,
			"working_folded": v.working_folded(),
			"working": v.working.iter().map(|w| serde_json::json!({
				"pane": w.pane,
				"label": w.label,
				"step": w.step,
				"progress": w.progress,
			})).collect::<Vec<_>>(),
			"chatty": v.chatty.iter().map(|c| serde_json::json!({
				"tab": c.tab,
				"bells": c.bells,
			})).collect::<Vec<_>>(),
			"history": v.groups.iter().map(|g| serde_json::json!({
				"title": g.title,
				"folded": g.folded(),
				"entries": g.cards.iter().map(|c| c.seq).collect::<Vec<_>>(),
			})).collect::<Vec<_>>(),
			"schedule": v.plans.iter().map(|p| p.id.0).collect::<Vec<_>>(),
			"selection": app.inbox.sel.map(stop_state),
		})
	});
	serde_json::json!({
		"open": app.inbox.open,
		"count": entries.len(),
		"selected": selected(app),
		"entries": entries,
		"center": center,
		"banners": banners::state(app),
		"summoned": s.summoned(),
	})
}

#[cfg(all(test, native))]
mod tests {
	use std::path::PathBuf;

	use super::*;
	use crate::settings::{Settings, TabOrientation};

	fn app(layout: Layout, tabs: TabOrientation) -> Tern {
		let settings = Settings { layout, tabs, ..Settings::default() };
		Tern::new(Session::new(settings, PathBuf::from("/tmp"), true))
	}

	#[test]
	fn studio_with_vertical_tabs_keeps_the_bell_at_the_columns_foot() {
		let mut app = app(Layout::Studio, TabOrientation::Vertical);
		let foot = foot_button(&app).expect("a foot badge");
		let bar = badge_button(&app).expect("a bar badge");
		assert_eq!(app.ui.parent(foot), Some(app.regions.sidebar));
		assert_eq!(bell(&app), app.ui.children(foot).first().copied());
		assert_ne!(foot, bar);

		let pane = app.session.focus_id().expect("a pane");
		for alert in [Alert::Bell, Alert::Waiting, Alert::Failed] {
			app.session.record(pane, alert, String::from("attention"));
		}
		app.render();
		for badge in [foot, bar] {
			let pip = child(&app.ui, badge, "tn-ib-pip");
			assert_eq!(app.ui.text_content(pip), "3");
			assert!(app.ui.attr(pip, "hidden").is_none());
			let label = app.ui.attr(badge, "aria-label").and_then(|v| v.text());
			assert_eq!(label.as_deref(), Some("Inbox, 3 need attention"));
		}
	}

	#[test]
	fn other_chromes_keep_the_bell_in_the_tab_bar() {
		for (layout, tabs) in [
			(Layout::Studio, TabOrientation::Horizontal),
			(Layout::Rail, TabOrientation::Vertical),
			(Layout::Float, TabOrientation::Horizontal),
		] {
			let app = app(layout, tabs);
			let bar = badge_button(&app).expect("a bar badge");
			assert!(
				app.ui
					.inclusive_ancestors(bar)
					.all(|n| n != app.regions.sidebar)
			);
			assert_eq!(bell(&app), app.ui.children(bar).first().copied(), "{layout:?} {tabs:?}");
		}
	}

	fn docked(width: f32) -> Tern {
		let mut app = app(Layout::Dock, TabOrientation::Vertical);
		app.ui.set_viewport(width, 900.0, 1.0);
		app.render();
		stencil_window::update(&mut app, 1000.0);
		open(&mut app, Select::First);
		stencil_window::update(&mut app, 1000.0);
		app
	}

	/// On the dock the column only rises out of the bell and sinks back into
	/// it. In a window so wide that it clears the dock's end it slides from
	/// and to the window's edge.
	#[test]
	fn dock_moves_the_column_from_the_bell_or_from_the_edge_never_both() {
		for (width, over_dock) in [(1100.0, true), (1440.0, false)] {
			let mut app = docked(width);
			let root = app.inbox.root;
			stencil_window::update(&mut app, 1080.0);
			let opening = app.ui.rect_now(root).raw();
			stencil_window::update(&mut app, 2400.0);
			let rest = app.ui.rect_now(root).raw();
			let dock = app.ui.rect_now(super::super::tabbar::strip(&app)).raw();
			assert_eq!(rest.x < dock.right(), over_dock, "{width}: {rest:?} over {dock:?}");

			close(&mut app);
			stencil_window::update(&mut app, 2400.0);
			// Late enough that the sections have faded and only the column moves.
			for ms in [2460.0, 2520.0, 2580.0] {
				stencil_window::update(&mut app, ms);
			}
			assert!(app.ui.contains(root), "{width}: the column left before its motion ended");
			let closing = app.ui.rect_now(root).raw();
			for (at, r) in [("opening", opening), ("closing", closing)] {
				if over_dock {
					assert!(
						r.right() <= rest.right() + 0.5 && r.h < rest.h - 1.0,
						"{width} {at}: moves over the bell, {r:?} of {rest:?}"
					);
				} else {
					assert!(
						r.x > rest.x + 1.0 && (r.h - rest.h).abs() < 0.5,
						"{width} {at}: slides at full height, {r:?} of {rest:?}"
					);
				}
			}
			stencil_window::update(&mut app, 3400.0);
			assert!(!app.ui.contains(root), "{width}: the closed column stays");
		}
	}

	/// Widening the window past the dock's reach leaves an open column at the
	/// edge; it does not slide in again.
	#[test]
	fn an_open_column_does_not_slide_again_when_the_window_outgrows_the_dock() {
		let mut app = docked(1100.0);
		stencil_window::update(&mut app, 2400.0);
		app.ui.set_viewport(1440.0, 900.0, 1.0);
		stencil_window::update(&mut app, 2400.0);
		stencil_window::update(&mut app, 2480.0);
		let moved = app.ui.rect_now(app.inbox.root).raw();
		stencil_window::update(&mut app, 3800.0);
		assert_eq!(moved, app.ui.rect_now(app.inbox.root).raw());
	}

	#[test]
	fn the_agenda_follows_history_and_keeps_its_tasks_when_notifications_clear() {
		let mut app = app(Layout::Tiles, TabOrientation::Horizontal);
		let mut add = |title, when, paused| {
			tasks::add(
				&mut app,
				serde_json::json!({"title": title, "when": when, "paused": paused, "prompt": "Check the build"}),
				tern_carly::schedule::By::User,
			)
			.unwrap()
		};
		let later = add("Later", "in 2h", false);
		let next = add("Next", "in 30m", false);
		let paused = add("Paused", "in 10m", true);
		let pane = app.session.focus_id().unwrap();
		app.session
			.record(pane, Alert::Bell, String::from("Build ready"));
		open(&mut app, Select::First);

		assert_eq!(app.inbox.stops, [
			Stop::Card((pane, Kind::Bell)),
			Stop::Task(next),
			Stop::Task(later),
			Stop::Task(paused),
		]);
		clear_all(&mut app);
		keydown(&mut app, Key::End, Modifiers::default());
		keydown(&mut app, Key::Backspace, Modifiers::default());
		assert_eq!(app.inbox.stops, [Stop::Task(next), Stop::Task(later), Stop::Task(paused)]);
		assert_eq!(app.inbox.sel, Some(Stop::Task(paused)));

		keydown(&mut app, Key::Enter, Modifiers::default());
		assert!(!is_open(&app));
		assert!(prefs::is_open(&app));
		let selector = format!("#carly-scheduled [data-task=\"{}\"] .tn-ct-title", paused.0);
		let title = app.ui.query_all(&selector).unwrap()[0];
		assert_eq!(
			app.ui
				.attr(title, "aria-expanded")
				.and_then(|v| v.text())
				.as_deref(),
			Some("true")
		);
	}

	#[test]
	fn the_history_folds_per_tab_and_keeps_needs_you_entries_out() {
		let mut app = app(Layout::Tiles, TabOrientation::Horizontal);
		let s = &mut app.session;
		let first = s.focus_id().expect("a pane");
		s.record(first, Alert::Bell, String::from("vim"));
		s.record(first, Alert::Done(0), String::from("make"));
		s.record(first, Alert::Waiting, String::from("allow?"));
		s.new_tab();
		let second = s.focus_id().expect("a pane");
		s.record(second, Alert::Failed, String::from("Build failed"));
		s.record(second, Alert::Finished, String::from("done"));

		let mut open = HashSet::default();
		let groups = history(&app.session, &open);
		let cards: Vec<Vec<CardKey>> = groups
			.iter()
			.map(|g| g.cards.iter().map(Row::key).collect())
			.collect();
		assert_eq!(cards, [vec![(second, Kind::Finished)], vec![
			(first, Kind::Done),
			(first, Kind::Bell)
		]]);
		let view = View { groups, ..View::default() };
		let stack = Stop::Stack(Pile::Group(view.groups[1].owner));
		assert_eq!(view.stops(), [Stop::Card((second, Kind::Finished)), stack]);

		open.insert(Pile::Group(view.groups[1].owner));
		let view = View { groups: history(&app.session, &open), ..View::default() };
		assert_eq!(view.stops(), [
			Stop::Card((second, Kind::Finished)),
			Stop::Card((first, Kind::Done)),
			Stop::Card((first, Kind::Bell)),
		]);
	}
}
