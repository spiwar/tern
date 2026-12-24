//! The tabs of every layout, and the tab bar (see [`Layout`]).
//!
//! [`tab_rows`] is what a tab shows in the tab bar and the phone's drawer:
//! its Deck icon (`deck`; where tabs are text alone, one flat icon per
//! block before the title instead, the focused leaf's last), each icon
//! wearing its own pane's state ([`deck::Mark`]), title, the focused leaf's
//! directory, pane count, a gauge while the tab has resource limits
//! ([`limits_text`]), then the tab's shortcut where a layout shows it
//! and its color label ([`meta`], [`color`]); once ⌥ alone has stayed down
//! a moment, its number instead, the digit ⌥N
//! picks it by ([`number`], [`hold_numbers`]); the pointer resting on it
//! shows its card ([`super::tabcard`]), and its `title` says the same in
//! words ([`tooltip`]). While the pane its title names works, a glint
//! sweeps the title
//! (`.working`, [`Deck::working`]). One `#tabbar` serves
//! every layout (`vtabs` has the orientation rule; rail with vertical tabs
//! makes it the tab column's head): its tabs, a new-tab button and the pane
//! tools (Files, the splits, Find, the palette and Settings, pressed while
//! its window shows: [`sync_prefs`]), which `layouts.css` (studio:
//! `studio.css`, Settings alone) places and styles per layout (`html.lay-*`)
//! and hides where a layout leaves them out. Tabs take
//! dropped panes
//! (`panedrag::attach_tab`), the new-tab button takes one into a tab of its
//! own (`panedrag::attach_space`) and opens dropped files in new tabs
//! (`files::drag::attach_new_tab`), and tabs are dragged to new places
//! ([`tabdrag`]). Shift-clicks and ⌘-clicks (Ctrl on PCs) pick tabs
//! together (`.picked`), which closing closes together ([`pick`],
//! [`close_picked`]). Buttons keep their identity across edits and moves.
//!
//! In the float layout the tab pill fades while you type into a grid
//! ([`typed`]) and returns when the pointer moves. In the dock layout the
//! strip is a capsule at the window's foot that stays up: its command field
//! (`.tb-cmd`, shown there alone) opens the palette, which rises from where
//! the dock stands, and the pane tools wait in a tray over it (`dock.css`).
//!
//! **Motion.** When tabs open, close or move, each tab that stays slides
//! from where it shows
//! (a dragged tab: where it was let go)
//! to its new place (FLIP on `transform`) and, where the active tab is a
//! floating fill (float, tiles, studio), the fill flows from the tab
//! that was active to the new one as a liquid `.tb-pill` ([`ride`]): its
//! leading end is a box the layout pass carries to the active tab on
//! [`TAB_SPRING`] with the tabs (critically damped,
//! ~280 ms, no overshoot), its trailing end follows on the softer
//! [`TRAIL_SPRING`], so the fill stretches toward the new tab like a
//! teardrop, its tail tapering off behind it to a tip that shrinks the
//! further it trails ([`outline`]), and draws back into one pill there,
//! turning from the old tab's fill into the new one's as its leading end
//! goes (their
//! color labels crossfade; the tabs' own fill hides meanwhile,
//! `.tb-tabs.flying`), and each label it passes takes the open tab's ink
//! as its leading end covers it, frame for frame, the close button of the
//! tab it leaves and reaches with it ([`ink`]). A new tab's contents drift
//! in from the right as they fade in ([`ARRIVE_MS`]); a closed tab's last
//! frame fades out ([`LEAVE_MS`]) while its neighbors close the gap, and
//! the open tab's, closed with no tab after it, goes after its fill as that
//! flows to the tab taking over ([`carry`]). The strip gives a closed tab's
//! room up on the tabs' spring, never ahead of the fill. Another session's
//! tabs swap in sequence: the old fade out, a beat, the new fade in
//! ([`SWAP_OUT_MS`]). Selecting another tab flows the fill the same way.
//! Either way the fill follows its tab when a title or a status change
//! moves or resizes it on the way, turning from where it shows, its tail
//! picked up where it trails ([`retrace`]); a title or a status change
//! with no fill on its way snaps. The fill holds still
//! over the frame that shows the tab it glides to ([`hold_motion`]); a
//! press on a tab lets it set off before then ([`select`]).

use std::{
	f64::consts::{FRAC_PI_2, PI},
	slice,
	sync::LazyLock,
};

use smallvec::SmallVec;
use stencil_effects::shape::{self, RoundRect, ShapeUnion};
use stencil_hash::{HashMap, HashSet};
use stencil_kit::{
	Kbds,
	motion::{FlipMotion, OUT, SAMPLE_HZ, Spring, spring_frames, timing},
};
use stencil_math::{DRect, DVec4, Vec2};
use stencil_ui::{
	Document, Event, EventKind, Flip, FlipTravel, GlideFrom, InlineStyle, Key, Modifiers, NodeId,
	PointerButton, Retention, Sheet, Tag, TimerId, Zoom,
	anim::{AnimId, Fill, Keyframe},
	color::css::{AbsColor, HueMethod, Space, mix},
	css::{FilterFn, Keyword, Length, Property, TimingFunction, Transform},
	gfx::Rect,
	sheet, ui,
};
use tern_icons::Icon;

use super::{
	Tern,
	commands::Command,
	deck::{self, Card, Deck},
	keymap, menus, palette, panedrag,
	reactive::{self, Change, Phase, Reaction},
	tabdrag::{self, List},
	tabrow,
	touch::{self, Haptic},
};
use crate::{
	layout::Node,
	limits::Limits,
	session::{Pane, Session, TabColor},
	settings::Layout,
};

pub(in crate::view) const TABS: Sheet = sheet!("../../styles/tabs.css");
/// Cross-window orientation policy, loaded before the studio and dock
/// overrides in `shell::mount`.
pub(in crate::view) const LAYOUT: Sheet = sheet!("../../styles/tabs-layout.css");

pub(in crate::view) fn install(app: &mut Tern) {
	reactive::install::<Tabbar>(&mut app.ui, app.tabbar.bar, ());
}

impl Reaction for Tabbar {
	type Props = ();

	const PHASE: Phase = Phase::Details;
	const SCREENS: bool = true;
	const SHEET: Option<(&'static str, &'static Sheet)> = Some(("tn-tabbar", &TABS));
	const SKINS: &'static [Sheet] = &[super::hosts::HOSTS];

	fn react(app: &mut Tern, _: NodeId, _: &(), _: Change) {
		sync(app);
	}
}

/// The tabs' slides and the active fill's leading end: a critically damped
/// spring, ω ≈ 23 rad/s (stiffness ω², damping 2ω), τ ≈ 43 ms: 90 % in
/// ~170 ms, 98 % in 250 ms, no overshoot.
pub(super) const TAB_SPRING: (f64, f64) = (529.0, 46.0);
/// The active fill's trailing end ([`ride`]): critically damped and softer
/// than [`TAB_SPRING`] (ω = 17 rad/s: 90 % in ~230 ms), started
/// [`TRAIL_DELAY_MS`] late, so the fill stretches toward the new tab and
/// draws in after it, up to ~40 % of the way behind.
const TRAIL_SPRING: (f64, f64) = (289.0, 34.0);
/// How long the fill's trailing end holds before it follows (ms).
const TRAIL_DELAY_MS: f64 = 40.0;
/// How much the fill's trailing end narrows at full stretch (a fraction of
/// its width): the tail stays under 60 % of a tab, so it never reads as a
/// second selected tab.
const TAIL: f64 = 0.45;
/// How much the tail's tip shrinks at full stretch (a fraction of the
/// thickness of the tab the fill goes to).
const TIP: f64 = 0.65;
/// How far the fill's trailing end may fall behind its leading one: the
/// gap between their boxes, in half heights of the tab it goes to, which
/// the tail's taper bridges: the fill never parts.
const REACH: f64 = 0.4;
/// How many beads trace the fill's tail ([`outline`]): spaced by their own
/// size, finely enough that their union reads as one smooth contour.
const BEADS: usize = 32;
/// How long a new tab's contents take to come in (ms; opaque at 60 %).
const ARRIVE_MS: f64 = 250.0;
/// How far right of its place a new tab's contents start (px).
const ARRIVE_DX: f64 = 12.0;
/// How long a closed tab's last frame takes to fade out (ms): gone before
/// the tabs after it slide over where it showed.
const LEAVE_MS: f64 = 80.0;
/// How long the open tab's label takes to fade out when it closes with no
/// tab after it (ms): nothing slides over it, so it goes with its fill
/// ([`carry`]).
const CARRY_MS: f64 = 200.0;
/// How far a carried label drifts: this much of the way its fill's
/// trailing end goes, which keeps it in the fill's tail.
const CARRY: f32 = 0.5;
/// Another session's tabs: the old contents fade out (ms), the strip rests
/// empty (ms), the new contents fade in (ms).
const SWAP_OUT_MS: f64 = 80.0;
/// See [`SWAP_OUT_MS`].
const SWAP_GAP_MS: f64 = 80.0;
/// See [`SWAP_OUT_MS`].
const SWAP_IN_MS: f64 = 160.0;

/// One tab, as the sidebar and the tab bar show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabRow {
	/// Its tab's id (stable across closes and moves, unlike `index`).
	pub id:       u64,
	/// Its index into [`Session::tabs`] (what selecting it passes).
	pub index:    usize,
	/// Title, without the session icon its focused leaf's icon wears
	/// ([`Deck::beside`]).
	pub title:    String,
	/// Its color label.
	pub color:    Option<TabColor>,
	/// Its resource limits (a gauge shows while it has any).
	pub limits:   Limits,
	/// The focused leaf's directory, and the pane count when split; in Rail
	/// with [`Settings::tab_activity`](crate::settings::Settings), its
	/// agent's activity instead while it reports one ([`Self::activity`]).
	pub sub:      String,
	/// `sub` is its agent's activity, which the tab's label speaks too.
	pub activity: bool,
	/// Pane count.
	pub panes:    usize,
	/// Active.
	pub on:       bool,
	/// Picked with other tabs ([`picked`]).
	pub picked:   bool,
	/// Its Deck icon.
	pub deck:     Deck,
	/// Its title is a name ([`tab_name`]): its `title` heads its blocks with
	/// it ([`tooltip`]).
	pub named:    bool,
	/// Its blocks' labels ([`Session::tab_labels`]): its `title`'s lines.
	pub labels:   Vec<String>,
	/// The open, unnamed tab of a split whose panes wear their headers
	/// (Preferences › Panes): the headers name its panes, so the strip
	/// keeps its icons and drops the title rather than say one twice.
	pub headed:   bool,
	/// Where tabs are text alone ([`Layout::tab_icons`]): its blocks
	/// (leaves and `PiPs`) whose icons lead the title, the others in
	/// reading order, then the focused leaf the title names.
	pub faces:    Vec<Card>,
	/// How often another client changed it (each change flashes it).
	pub peer:     u32,
}

/// The strip's motion under way: its animations, the gliding fill, closing
/// tabs and the timer that clears them.
#[derive(Debug, Default)]
struct Motion {
	/// Every animation it started.
	anims: Vec<AnimId>,
	/// `.tb-view` with what flies in it: the riding fill and closed tabs'
	/// last frames.
	nodes: Vec<NodeId>,
	/// `.tb-view`: the strip's view, which closed tabs fade out in and the
	/// fill rides in ([`view`]), and where it sits in the strip's content.
	view:  Option<(NodeId, Vec2)>,
	/// `.tb-glide`, the fill riding to the active tab ([`ride`]).
	glide: Option<NodeId>,
	/// The end.
	timer: Option<TimerId>,
}

/// Where the active fill sits: what [`ride`] plans it from and to.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Spot {
	/// The active tab ([`TabRow::id`]).
	tab:   u64,
	/// The active tab's box in the px of what the fill flows in: the strip's
	/// content ([`place`]) or its view (less [`scrolled`]).
	rect:  Rect,
	/// Its color label.
	color: Option<TabColor>,
}

/// The fill riding a `.tb-glide` ([`ride`]), on the glide's node: what
/// [`retrace`] plans its liquid body from as each travel starts.
struct Ride {
	/// Its liquid body's animation (the `.tb-pill`'s, [`WAYS`] long).
	body:   AnimId,
	/// Its corners (px).
	radius: f64,
	/// How far the body reaches past the glide on each side: what the plan
	/// under way is drawn in. It only grows during a ride.
	reach:  Sides,
	/// The tail's unnarrowed box per sample of the plan under way, in the
	/// travel's px: where a retarget picks the tail up.
	trail:  Vec<DRect>,
	/// The labels it may pass and their ink ([`ink`]), replanned with it.
	inks:   Vec<Ink>,
}

/// How far a riding fill's body reaches past its glide on each side (px).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Sides {
	left:   f64,
	top:    f64,
	right:  f64,
	bottom: f64,
}

impl Sides {
	/// As far as either reaches on each side.
	fn max(self, other: Self) -> Self {
		Self {
			left:   self.left.max(other.left),
			top:    self.top.max(other.top),
			right:  self.right.max(other.right),
			bottom: self.bottom.max(other.bottom),
		}
	}

	/// The body's inline style: its size reaches past the glide's far edges
	/// (laid out), its origin moves to the near ones by a translation, which
	/// restyles without a layout, so a plan drawn in grown reach lines up on
	/// the frame it starts.
	fn style(self) -> InlineStyle {
		InlineStyle::new()
			.with(Property::Left, 0.0_f32)
			.with(Property::Top, 0.0_f32)
			.with(Property::Right, -(self.left + self.right) as f32)
			.with(Property::Bottom, -(self.top + self.bottom) as f32)
			.with(Property::Transform, Transform::translate(-self.left as f32, -self.top as f32))
	}
}

/// Mounted tab bar refs.
#[derive(Default)]
pub struct Tabbar {
	/// `#tabbar`.
	bar:            NodeId,
	/// `.tb-tabs`, the strip's focus, drag and layout owner.
	tabs:           NodeId,
	/// Where the pointer last moved to (viewport px): a move to the same
	/// place is no move ([`moved`]).
	pointer:        Option<Vec2>,
	/// The strip's motion under way.
	motion:         Option<Motion>,
	/// ⌥'s tab numbers ([`hold_numbers`]).
	nums:           Numbers,
	/// The tabs picked together by Shift- and ⌘-clicks (Ctrl on PCs), by
	/// id, as last picked ([`picked`] says which still hold).
	picked:         Vec<u64>,
	/// The New tab button's block strip.
	pub(super) add: super::addstrip::AddStrip,
	/// A request for the next layout pass, consumed by [`follow`].
	reveal:         Option<Reveal>,
}

enum Reveal {
	Selection,
	/// Keep a visible tab in sight only when its strip actually reflows.
	/// A screen update while scrolling must not snap back to the tab.
	Reflow(u64),
}

/// Space `space`'s tabs' rows, in tab order (the tab bar shows the current
/// space's, the phone's drawer every session's); a plugin's
/// `tern.chrome.tab_title` titles them where it gives one.
pub fn tab_rows(app: &Tern, space: u64) -> Vec<TabRow> {
	rows_in(app, space, &picked(app))
}

fn rows_in(app: &Tern, space: u64, picked: &[u64]) -> Vec<TabRow> {
	let (s, plugins) = (&app.session, &app.plugins);
	let layout = super::shell::layout(app);
	let flat = layout.is_some_and(|layout| !layout.tab_icons());
	s.tabs
		.iter()
		.enumerate()
		.filter(|(_, t)| t.space == space)
		.map(|(i, t)| {
			let lead = t.focused_leaf();
			let pane = s.pane(lead);
			let cwd = pane.map_or_default(|p| s.place(p).label);
			let name = tab_name(s, plugins, t);
			let named = name.is_some();
			let on = i == s.nav.active;
			let headed = on
				&& !named
				&& t.root.leaves().len() > 1
				&& s.settings.pane_headers.shows(t.laid().len() > 1);
			let title = name.unwrap_or_else(|| {
				if layout == Some(Layout::Studio) {
					pane.map_or_default(|p| p.caption(&cwd))
				} else {
					s.tab_title(t)
				}
			});
			let deck = Deck::of(s, t);
			// Only Rail shows the second line the activity takes.
			let activity = pane
				.filter(|_| s.settings.tab_activity && layout == Some(Layout::Rail))
				.and_then(Pane::activity);
			// Labels and flat faces share block order. The deck already
			// computed every leaf's card; only floats and sheets need new ones.
			let extra = !t.pips.is_empty() || !t.sheets.is_empty();
			let blocks: &[u64] = match &t.root {
				_ if extra => &t.blocks(),
				Node::Leaf(id) => slice::from_ref(id),
				Node::Split(_) => &t.root.leaves(),
			};
			let panes = if extra {
				t.root.leaves().len()
			} else {
				blocks.len()
			};
			let mut labels = Vec::with_capacity(blocks.len());
			let mut faces = Vec::with_capacity(if flat { blocks.len() } else { 0 });
			let mut cards = deck.cards.iter().peekable();
			let front = cards.next_if(|card| card.pane == lead);
			for &id in blocks {
				let Some(p) = s.pane(id) else { continue };
				labels.push(p.label());
				if flat && id != lead {
					let card = cards
						.next_if(|card| card.pane == id)
						.copied()
						.unwrap_or_else(|| Card::of(s, p));
					faces.push(card);
				}
			}
			if flat {
				faces.extend(front.copied());
			}
			TabRow {
				id: t.id,
				index: i,
				title: deck.beside(title),
				color: t.color,
				limits: t.limits,
				// Where the tab lists show a second line (rail, side lists), it
				// leads with what the tab's icons say in words: the state a
				// glyph's tint and badge alone would leave to guess. With
				// Settings::tab_activity, what the agent says it is doing takes
				// the line while it works: the words for the state, and more.
				sub: if let Some(activity) = activity {
					activity.to_owned()
				} else {
					let place = if panes > 1 {
						stencil_i18n::tr!("core.tabbar.panes", cwd = cwd.as_str(), count = panes)
					} else {
						cwd
					};
					match deck.mark().filter(|_| layout.is_some()) {
						Some(mark) => format!("{} · {place}", mark.sentence()),
						None => place,
					}
				},
				activity: activity.is_some(),
				panes,
				on,
				picked: picked.contains(&t.id),
				deck,
				named,
				labels,
				headed,
				faces,
				peer: s.peer_changes(t.id),
			}
		})
		.collect()
}

/// Tab `t`'s name: a plugin's title (`tern.chrome.tab_title`), else the
/// name it was given; `None` while its focused pane names it. The tab lists
/// and its card ([`super::tabcard`]) head its blocks with it.
pub fn tab_name(
	s: &crate::session::Session,
	plugins: &crate::plugins::Window,
	t: &crate::session::Tab,
) -> Option<String> {
	plugins
		.formatters()
		.tab
		.then(|| plugins.tab_title(&crate::plugins::TabInput::of(s, t)))
		.flatten()
		.or_else(|| t.name.clone())
}

type Buttons = SmallVec<[(u64, NodeId); 16]>;

/// Only the live buttons. A flight layer and its closing tabs don't take
/// part in the next selection, roving focus or drag.
fn buttons(app: &Tern) -> impl Iterator<Item = (u64, NodeId)> + '_ {
	app.ui
		.children(app.tabbar.tabs)
		.iter()
		.filter_map(|&node| tabrow::id(&app.ui, node).map(|id| (id, node)))
}

/// Live tab buttons in drag order, excluding tabs still animating out.
pub fn tab_nodes(app: &Tern) -> Vec<(u64, NodeId)> {
	buttons(app)
		.filter(|&(id, _)| app.session.tab_by_id(id).is_some())
		.collect()
}

/// The strip that owns horizontal tab drags.
pub const fn tabs_host(app: &Tern) -> NodeId {
	app.tabbar.tabs
}

fn child(ui: &Document, parent: NodeId, class: &str) -> NodeId {
	ui.children(parent)
		.iter()
		.copied()
		.find(|&n| ui.has_class(n, class))
		.expect("tab bar slot")
}

/// `.tb-lead`, the host, peer and session buttons' box before the tabs.
pub fn lead(app: &Tern) -> NodeId {
	child(&app.ui, strip(app), "tb-lead")
}

/// `.tb-cmd`, the dock layout's command field ([`super::dock`]).
pub fn command_field(app: &Tern) -> NodeId {
	child(&app.ui, strip(app), "tb-cmd")
}

/// `.tb-in`, the strip the bell ends while the bar holds it.
pub fn strip(app: &Tern) -> NodeId {
	app.ui.parent(app.tabbar.tabs).expect("mounted tab strip")
}

/// The title the active tab actually shows (including a plugin rename).
pub fn active_title(app: &Tern) -> Option<String> {
	let text = child(&app.ui, active_root(app)?, "tx");
	Some(app.ui.text_content(child(&app.ui, text, "nm")))
}

/// Tab `index`'s shortcut from the keymap, empty past the numbered tabs.
pub fn hint(index: usize) -> String {
	keymap::shown_label(&keymap::Action::Tab(index))
}

/// A tab's `title` in the tab bar and the vertical list.
///
/// What its card shows, in words for assistive technology (the card keeps
/// its tooltip silent, [`super::tabcard`]): its `name`, when it has one,
/// heading its blocks' `labels` ([`TabRow::labels`]), one per line, its
/// shortcut `keys` ending the first line.
pub fn tooltip(
	name: Option<&str>,
	keys: &str,
	labels: &[String],
	state: Option<deck::Mark>,
) -> String {
	let mut lines = name.into_iter().chain(labels.iter().map(String::as_str));
	let mut out = String::from(lines.next().unwrap_or_default());
	if !keys.is_empty() {
		out.push_str("  ");
		out.push_str(keys);
	}
	for line in lines {
		out.push('\n');
		out.push_str(line);
	}
	if let Some(mark) = state {
		out.push('\n');
		out.push_str(&mark.sentence());
	}
	out
}

/// How long ⌥ or ⌘ stays down alone before the tabs show their numbers
/// (ms): the rest of a chord begun with it (⌃⌥⇧, ⌥⌫, ⌘T) comes well within
/// it, so chords never flash them.
const NUMBERS_MS: f64 = 500.0;

/// Where the tab numbers stand ([`hold_numbers`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Numbers {
	#[default]
	Hidden,
	/// ⌥ or ⌘ is down alone: they show when the timer fires, [`NUMBERS_MS`]
	/// after it went down.
	Held(TimerId),
	Shown,
}

/// Whether the tab lists show their numbers ([`hold_numbers`]).
pub const fn numbers(app: &Tern) -> bool {
	matches!(app.tabbar.nums, Numbers::Shown)
}

/// Whether ⌥ or ⌘ alone is held for the tabs' numbers: they show, or will once
/// it has stayed down for [`NUMBERS_MS`].
pub const fn numbers_held(app: &Tern) -> bool {
	!matches!(app.tabbar.nums, Numbers::Hidden)
}

#[derive(Clone, Copy)]
enum TabbarAction {
	ShowNumbers,
	EndMotion,
}

/// Follows whether ⌥ or ⌘ alone is held (`keys::numbers`): the tabs show their
/// numbers once it has stayed down for [`NUMBERS_MS`], and hide them (or
/// never show them) as it ends.
pub fn hold_numbers(app: &mut Tern, held: bool) {
	let bar = app.tabbar.bar;
	match (held, app.tabbar.nums) {
		(true, Numbers::Hidden) => {
			let timer = app.ui.after_for(bar, NUMBERS_MS, move |doc| {
				doc.emit(bar, TabbarAction::ShowNumbers);
			});
			app.tabbar.nums = Numbers::Held(timer);
		},
		(false, Numbers::Held(timer)) => {
			app.ui.cancel_timer_for(bar, timer);
			app.tabbar.nums = Numbers::Hidden;
		},
		(false, Numbers::Shown) => show_numbers(app, false),
		_ => {},
	}
}

/// Shows or hides the tabs' numbers: `.tn-nums` on each tab list's host —
/// the tab bar's tabs and `#sidebar` (the vertical list) — so only those
/// lists restyle. An auto-hidden tab column comes out with them.
fn show_numbers(app: &mut Tern, on: bool) {
	app.tabbar.nums = if on { Numbers::Shown } else { Numbers::Hidden };
	for host in [app.tabbar.tabs, app.regions.sidebar] {
		app.ui.toggle_class(host, "tn-nums", on);
	}
	super::sidebar::sync(app);
}

/// `#tabbar`.
pub const fn bar(app: &Tern) -> NodeId {
	app.tabbar.bar
}

/// Memory of `mib` MiB as the tab menu and tooltips show it: `8 GB` for
/// whole GiB, else `512 MB`.
pub fn memory_text(mib: u32) -> String {
	if mib.is_multiple_of(1024) {
		stencil_i18n::tr!("core.tabbar.value1_gb", value1 = stencil_i18n::Arg::display(&(mib / 1024)))
	} else {
		stencil_i18n::tr!("core.tabbar.mib_mb", mib = mib)
	}
}

/// What `limits` hold a tab to (`4 vCPU · 8 GB`); `None` without any.
pub fn limits_text(limits: &Limits) -> Option<String> {
	let cpus = limits
		.cpus
		.map(|n| stencil_i18n::tr!("core.tabbar.n_vcpu", n = stencil_i18n::Arg::display(&n)));
	let memory = limits.memory_mib.map(|m| memory_text(m.get()));
	match (cpus, memory) {
		(Some(c), Some(m)) => Some(format!("{c} · {m}")),
		(one, other) => one.or(other),
	}
}

/// What a tab row's accessible name adds for its [`limits_text`]
/// (`, limited to 4 vCPU`); nothing without limits.
pub fn spoken_limits(limited: Option<&str>) -> String {
	limited.map_or_default(|l| stencil_i18n::tr!("core.tabbar.limited_to_l", l = l))
}

/// A limited tab's gauge's tooltip.
pub(super) fn gauge_title(limited: &str) -> String {
	stencil_i18n::tr!("core.tabbar.limited_to_limited", limited = limited)
}

/// Labels tab node `root` with `color` (`data-tc`, which tints the `.tn-tc`
/// dot ending its row and, where the active tab is a floating fill, the
/// fill), or clears it.
pub fn color(ui: &mut Document, root: NodeId, color: Option<TabColor>) {
	match color {
		Some(c) => ui.set_attr(root, "data-tc", c.key()),
		None => ui.remove_attr(root, "data-tc"),
	}
}

/// A press on tab `index`: the middle button closes it; any other
/// activates it, and the secondary button then opens its menu.
///
/// A primary press with Shift or ⌘ (Ctrl on PCs) picks it with other tabs
/// instead ([`pick`]); a plain one drops the picked tabs, a secondary one
/// keeps them while it is among them (its menu closes them all).
///
/// A single press [`Session::holds_press`] (another session's tab, set to
/// stay) only flashes the tab (its menu would be the current tab's); a
/// double click switches. A plain double click on any other tab opens its
/// rename field ([`menus::rename`]).
///
/// [`Session::holds_press`]: crate::session::Session::holds_press
pub fn tab_press(app: &mut Tern, index: usize, ev: &mut Event) {
	if ev.button == PointerButton::Auxiliary {
		ev.prevent();
		ev.stop();
		if let Some(id) = app.session.tabs.get(index).map(|t| t.id) {
			super::guard::close(app, super::guard::Target::Tab(id));
		}
		return;
	}
	let holds = app.session.holds_press(index);
	if ev.clicks < 2 && holds {
		flash(app, ev.current);
		return;
	}
	let secondary =
		ev.button == PointerButton::Secondary || (cfg!(target_os = "macos") && ev.mods.secondary);
	if !secondary && pick(app, index, ev.mods) {
		return;
	}
	let id = app.session.tabs.get(index).map(|t| t.id);
	if !(secondary && id.is_some_and(|id| picked(app).contains(&id))) {
		app.tabbar.picked.clear();
	}
	if secondary {
		// The menu is about the pressed tab without switching to it, as a
		// browser's is. The document's press handler would close the menu
		// as a press outside it.
		ev.stop();
		touch::haptic(app, Haptic::Medium);
		menus::tab_menu(app, None, id, ev.x, ev.y);
		app.render();
		return;
	}
	select(app, index);
	if ev.clicks >= 2
		&& !holds
		&& !(ev.mods.shift || ev.mods.primary || ev.mods.secondary || ev.mods.alt)
	{
		menus::rename(app);
	}
}

/// Selects tab `index` for a press on it (the strip, the tab list) or a
/// drag resting on it ([`super::panedrag`]): the stage shows it once the
/// fill is on its way ([`super::stage::lag`]).
pub(super) fn select(app: &mut Tern, index: usize) {
	app.session.select_tab(index);
	super::stage::lag(app);
	app.render();
}

/// A click on tab `index` in the strip: with Shift or ⌘ (Ctrl on PCs) it
/// picks the tab with others ([`pick`]), else it selects the tab alone; a
/// plain double click opens its rename field ([`menus::rename`]). A Mac's
/// ⌃-click opened the tab's menu on the press ([`tab_press`]) and keeps what
/// that picked.
pub(super) fn click(app: &mut Tern, index: usize, mods: Modifiers, clicks: u32) {
	if !(cfg!(target_os = "macos") && mods.secondary) {
		if pick(app, index, mods) {
			return;
		}
		app.tabbar.picked.clear();
	}
	select(app, index);
	if clicks >= 2 && !(mods.shift || mods.primary || mods.secondary || mods.alt) {
		menus::rename(app);
	}
}

/// Picks tab `index` with other tabs of the current session for a click
/// held with `mods`: Shift picks every tab from the active one to it, ⌘
/// (Ctrl on PCs) adds it or takes it out; the active tab stays among them
/// (taking it out activates the last one picked). False when `mods` hold
/// neither or the tab is another session's: the click selects it as usual.
fn pick(app: &mut Tern, index: usize, mods: Modifiers) -> bool {
	let toggle = if cfg!(target_os = "macos") {
		mods.primary
	} else {
		mods.secondary
	};
	if !(mods.shift || toggle) {
		return false;
	}
	let s = &app.session;
	let order: Vec<u64> = s
		.space_tabs(s.space)
		.into_iter()
		.map(|i| s.tabs[i].id)
		.collect();
	let (Some(id), Some(active)) = (s.tabs.get(index).map(|t| t.id), s.tab().map(|t| t.id)) else {
		return false;
	};
	let (Some(to), Some(from)) =
		(order.iter().position(|&t| t == id), order.iter().position(|&t| t == active))
	else {
		return false;
	};
	if mods.shift {
		app.tabbar.picked = order[from.min(to)..=from.max(to)].to_vec();
		app.render();
		return true;
	}
	let mut ids = picked(app);
	if ids.is_empty() {
		ids.push(active);
	}
	match ids.iter().position(|&t| t == id) {
		Some(at) => {
			ids.remove(at);
		},
		None => ids.push(id),
	}
	let next = ids
		.last()
		.copied()
		.filter(|_| id == active)
		.and_then(|next| app.session.tab_index(next));
	app.tabbar.picked = ids;
	match next {
		Some(index) => select(app, index),
		None => app.render(),
	}
	true
}

/// The tabs picked together ([`pick`]), by id: the current session's that
/// are still open, while the active tab and at least one more are among
/// them; else none.
pub fn picked(app: &Tern) -> Vec<u64> {
	let mut ids = app.tabbar.picked.clone();
	retain_picked(&app.session, &mut ids);
	ids
}

fn retain_picked(s: &Session, ids: &mut Vec<u64>) {
	ids.retain(|&id| s.tabs.iter().any(|t| t.id == id && t.space == s.space));
	if ids.len() < 2 || !s.tab().is_some_and(|t| ids.contains(&t.id)) {
		ids.clear();
	}
}

/// Closes the picked tabs ([`picked`]) together
/// ([`super::guard::close_tabs`]: one question for all of them where
/// closing asks); a locked session refuses once for all. False when no
/// tabs are picked.
pub fn close_picked(app: &mut Tern) -> bool {
	let ids = picked(app);
	if ids.is_empty() {
		return false;
	}
	app.tabbar.picked.clear();
	// Their highlight goes even while each asks first.
	app.render();
	super::guard::close_tabs(app, &ids);
	true
}

/// Closes tab `id` (its close button): with the tabs picked with it while
/// it is among them ([`close_picked`]), else alone.
pub fn close_tab(app: &mut Tern, id: u64) {
	if !(picked(app).contains(&id) && close_picked(app)) {
		super::guard::close(app, super::guard::Target::Tab(id));
	}
}

/// How long a held press's flash fades (ms).
const FLASH_MS: f64 = 600.0;

/// Tints tab element `node` with the accent and fades it back: the press
/// on it was seen and kept the current session.
fn flash(app: &mut Tern, node: NodeId) {
	let Some(accent) = app.ui.node(node).style().base.var_color("--accent") else {
		return;
	};
	let keys = vec![
		Keyframe::new().set(Property::BackgroundColor, accent.with_alpha(0.24)),
		Keyframe::new().set(Property::BackgroundColor, accent.with_alpha(0.0)),
	];
	app.ui
		.animate(node, keys, timing(FLASH_MS, OUT, Fill::None));
}

/// Where popovers about the active tab open: the active tab, in the
/// vertical list while it shows.
pub fn anchor(app: &Tern) -> NodeId {
	let s = &app.session;
	if super::vtabs::vertical(app)
		&& let Some(row) = s.tab().and_then(|t| super::vtabs::row(app, t.id))
	{
		return row;
	}
	s.tab()
		.and_then(|tab| button(app, tab.id))
		.unwrap_or(app.tabbar.tabs)
}

/// The shortest top bar (window px): a standard macOS title bar, so the
/// traffic lights fit at the smallest font (`--tn-bar` in `layouts.css`).
const MIN_TITLEBAR: f64 = 28.0;

/// The height the platform centers the traffic lights in (window px).
///
/// Each layout's top bar (the rail: above its first tab) at the frame's
/// zoom `zoom` ([`super::zoom::factor`]), at least [`MIN_TITLEBAR`].
pub fn titlebar_height(layout: Layout, zoom: f32) -> f64 {
	let px = match layout {
		Layout::Rail => 48.0,
		Layout::Float => 44.0,
		Layout::Tiles => 40.0,
		Layout::Studio => 38.0,
		// No bar up there: a title bar's strip for the window's controls.
		Layout::Dock => 28.0,
	};
	(px * f64::from(zoom)).max(MIN_TITLEBAR)
}

/// Mounts the tab bar (hidden until a layout shows it).
pub fn mount(app: &mut Tern) {
	let body = app.ui.body();
	let files = super::files::is_open(app);
	let ui = &mut app.ui;
	// The strip paints into a retained fragment: a change in it records it
	// alone, and the window's own scene stays a few references. The strip,
	// not the bar: float's strip filters its backdrop, which a root draws in
	// the scene around it. The dock layout takes it off again ([`retain`]).
	let mut inner = None;
	let mut tabs = None;
	let mut add = None;
	let mut add_icon = None;
	let mut blocks = None;
	let bar = ui!(retain ui, body =>
		<nav id="tabbar" aria-label={stencil_i18n::tr!("core.tabbar.tabs")}>
			<div ref={&mut inner} class="tb-in" retain="fragment">
				<div class="tb-lead"/>
				<div ref={&mut tabs} class="tb-tabs"/>
				<button ref={&mut add} class="icon-btn tb-row tb-add" title={Command::NewTab.title()} aria-label={stencil_i18n::tr!("core.tabbar.new_tab")}
					on:click={|doc, ev| {
						let mut cloned = ev.clone();
						super::defer(doc, move |app| super::addstrip::click(app, &mut cloned));
					}}>
					<i:plus ref={&mut add_icon}/><span class="lbl">{stencil_i18n::tr!("core.tabbar.new_tab")}</span><Kbds keys={&Command::NewTab.keys()}/>
				</button>
				<div ref={&mut blocks} class="tb-blocks" role="toolbar" aria-label={stencil_i18n::tr!("core.tabbar.new_tab_with")}/>
				<button class="icon-btn tb-row tb-files tn-files-t" title={super::files::toggle_title(files)} aria-label={stencil_i18n::tr!("core.tabbar.files")}
					aria-pressed={if files { "true" } else { "false" }}
					on:click={|doc, _| super::defer(doc, |app| Command::Files.run(app))}>
					<i:files/><span class="lbl">{stencil_i18n::tr!("core.tabbar.files")}</span><Kbds keys={&Command::Files.keys()}/>
				</button>
				<button class="icon-btn tb-row tb-set" title={Command::Preferences.title()}
					aria-label={stencil_i18n::tr!("core.tabbar.settings")} aria-pressed="false"
					on:click={|doc, _| super::defer(doc, toggle_prefs)}>
					<i:gear/><span class="lbl">{stencil_i18n::tr!("core.tabbar.settings")}</span><Kbds keys={&Command::Preferences.keys()}/>
				</button>
				<span class="tb-sp"/>
				<button class="tb-cmd" aria-label={stencil_i18n::tr!("core.tabbar.run_a_command")}
					on:click={|doc, _| super::defer(doc, |app| palette::open(app))}>
					<i:search/><span class="lbl">{stencil_i18n::tr!("core.tabbar.run_a_command")}</span>
					<Kbds keys={&keymap::shown_caps(&keymap::Action::Palette)}/>
				</button>
				<div class="tb-tools" role="group" aria-label={stencil_i18n::tr!("core.tabbar.blocks")}>
					<button class="icon-btn tn-files-t" title={super::files::toggle_title(files)} aria-label={stencil_i18n::tr!("core.tabbar.files")}
						aria-pressed={if files { "true" } else { "false" }}
						on:click={|doc, _| super::defer(doc, |app| Command::Files.run(app))}><i:files/></button>
					<button class="icon-btn tn-insp-t" title={stencil_i18n::tr!("core.inspector_dock.hide")}
						aria-label={stencil_i18n::tr!("core.inspector_dock.hide")} aria-pressed="true"
						on:click={|doc, _| super::defer(doc, |app| Command::AgentInspector.run(app))}><i:dock-right/></button>
					<button class="icon-btn" title={Command::SplitRight.title()} aria-label={stencil_i18n::tr!("core.tabbar.split_right")}
						on:click={|doc, _| super::defer(doc, |app| Command::SplitRight.run(app))}><i:split/></button>
					<button class="icon-btn" title={Command::SplitDown.title()} aria-label={stencil_i18n::tr!("core.tabbar.split_down")}
						on:click={|doc, _| super::defer(doc, |app| Command::SplitDown.run(app))}><i:split-down/></button>
					<button class="icon-btn tb-find" title={Command::Find.title()} aria-label={stencil_i18n::tr!("core.tabbar.find")}
						aria-pressed="false"
						on:click={|doc, _| super::defer(doc, |app| Command::Find.run(app))}><i:search/></button>
					<button class="icon-btn tb-cmdk"
						title={stencil_i18n::tr!("core.tabbar.run_a_command_value1", value1 = stencil_i18n::Arg::display(&(keymap::shown_label(&keymap::Action::Palette))))}
						aria-label={stencil_i18n::tr!("core.tabbar.run_a_command")}
						on:click={|doc, _| super::defer(doc, |app| palette::open(app))}><i:slash/></button>
					<button class="icon-btn tb-prefs" title={Command::Preferences.title()}
						aria-label={stencil_i18n::tr!("core.tabbar.settings")} aria-pressed="false"
						on:click={|doc, _| super::defer(doc, toggle_prefs)}><i:gear/></button>
				</div>
			</div>
		</nav>
	);
	let inner = inner.expect("mounted tabbar inner");
	let tabs = tabs.expect("mounted tabbar tabs");
	let add_btn = add.expect("mounted tabbar add");
	let add_icon = stencil_icons::IconHandle { root: add_icon.expect("mounted tabbar add icon") };
	let blocks = blocks.expect("mounted tabbar blocks");
	tabrow::listen(ui, tabs);
	ui.on_action::<TabbarAction>(bar, |doc, act| {
		let act = *act;
		super::defer(doc, move |app| match act {
			TabbarAction::ShowNumbers => show_numbers(app, true),
			TabbarAction::EndMotion => end_motion_when_landed(app),
		});
		true
	});
	super::sidebar::mount_rail_grip(ui, bar);
	let add = super::addstrip::mount(ui, add_btn, add_icon, blocks);
	panedrag::attach_space(ui, add_btn, None);
	super::files::drag::attach_new_tab(ui, add_btn);
	tabdrag::attach(ui, tabs, List::Bar);
	// One Tab stop (the active tab); ← → Home End move to another, ⏎ / Space
	// select it (`strip_key`).
	stencil_kit::Tabs::attach_manual(ui, tabs, &stencil_i18n::tr!("core.tabbar.tabs"));
	ui.on_event(tabs, EventKind::KeyDown, strip_key);
	stencil_kit::scroll::wheel_sideways(ui, tabs, |_, _| true);
	// Settings' click-away scrim ends at the stage. A press on the dock is
	// outside the sheet too, except on the gear whose own click toggles it.
	ui.on_capture_event(bar, EventKind::PointerDown, |doc, ev| {
		if doc.closest(ev.target, ".tb-prefs, .tb-set").is_none() {
			super::defer(doc, |app| {
				if super::prefs::is_open(app) && super::shell::layout(app) == Some(Layout::Dock) {
					super::prefs::close(app);
				}
			});
		}
	});
	// Tracked: `moved` and `sync_find` patch the classes and attributes
	// they change themselves, so an idle sweep presents nothing.
	ui.on_event(body, EventKind::PointerMove, |doc, ev| {
		let at = Vec2::new(ev.x, ev.y);
		super::defer_tracked(doc, move |app| moved(app, at));
	});
	// The find bar opens without a render (⌘F): its field taking the
	// keyboard is when the Find button learns of it.
	ui.on_capture_event(body, EventKind::FocusIn, |doc, _| {
		super::defer_tracked(doc, sync_find);
	});
	app.tabbar = Tabbar { bar, tabs, add, ..Tabbar::default() };
	super::inbox::badge(app, inner, None);
}

/// Keeps the strip a fragment root, except under the dock layout: its tools
/// rise out of the strip in a tray (`dock.css`), and a root clips what it
/// holds to its border box.
pub fn retain(app: &mut Tern, layout: Option<Layout>) {
	let retention = if layout == Some(Layout::Dock) {
		Retention::NONE
	} else {
		Retention::FRAGMENT
	};
	app.ui.set_retention(strip(app), retention);
}

/// Moves keyboard focus to the tab list: the vertical list's active row
/// while tabs are vertical, else the strip's active tab.
pub fn focus_tabs(app: &mut Tern) {
	set_typing(app, false);
	if super::vtabs::vertical(app) {
		super::vtabs::focus_list(app);
		return;
	}
	let tabs = app.tabbar.tabs;
	stencil_kit::focus::rove(&mut app.ui, tabs);
	if let Some(on) = active_root(app) {
		stencil_kit::focus::focus(&mut app.ui, on);
	}
}

/// Esc with keyboard focus on a window chrome control (the tab bar, widget
/// bar, tab column, a pane header, the window controls): back to the
/// focused pane. False when focus is elsewhere.
pub fn escape_chrome(app: &mut Tern) -> bool {
	let on_chrome = app
		.ui
		.focused()
		.is_some_and(|f| app.ui.closest(f, CHROME).is_some());
	if on_chrome {
		app.ui.blur();
		super::stage::focus_grid(app);
	}
	on_chrome
}

/// The window chrome controls: the tab bar, widget bar, tab column, the pane
/// headers and the window controls.
const CHROME: &str = "#tabbar,#widgetbar,#sidebar,.tn-head,.csd-ctl";

/// Whether the keyboard moved focus to a shown window chrome control
/// (Focus tab list, Tab): a press focuses one without `:focus-visible`.
pub fn keyed_on_chrome(app: &mut Tern) -> bool {
	let Some(f) = app.ui.focused() else {
		return false;
	};
	app.ui.matches(f, ":focus-visible")
		&& app.ui.closest(f, CHROME).is_some()
		&& app.ui.rect(f).raw().w > 0.0
}

/// The strip's own keys beside its arrows (`focus::roving`): ↵ / Space go
/// to the selected tab's terminal, Esc too.
fn strip_key(doc: &mut Document, ev: &mut Event) {
	let m = ev.mods;
	if m.primary
		|| m.secondary
		|| m.alt
		|| !matches!(ev.key, Some(Key::Enter | Key::Space | Key::Escape))
	{
		return;
	}
	// Other buttons in the strip (the session and host tabs) keep theirs.
	let Some(focused) = doc.focused().filter(|&f| doc.has_class(f, "tt")) else {
		return;
	};
	ev.prevent();
	ev.stop();
	let key = ev.key;
	let Some(tab) = tabrow::id(doc, focused) else {
		return;
	};
	super::defer(doc, move |app| {
		if key != Some(Key::Escape)
			&& let Some(index) = app.session.tab_index(tab)
		{
			app.session.select_tab(index);
			app.render();
		}
		app.ui.blur();
		super::stage::focus_grid(app);
	});
}

/// Keeps the tools' Find button pressed while the find bar is open
/// ([`super::find::is_open`]), as the Files button and the bell are while
/// their surfaces show. Checked on every sync (closing the bar renders; a
/// bar whose pane went is closed by the stage's sync, which runs before the
/// tab bar's last one in every render) and as focus moves (opening it does
/// not render, but focuses its field: [`mount`]).
fn sync_find(app: &mut Tern) {
	let open = super::find::is_open(app);
	let tools = child(&app.ui, strip(app), "tb-tools");
	let tool = child(&app.ui, tools, "tb-find");
	app.ui
		.patch_attr(tool, "aria-pressed", if open { "true" } else { "false" });
}

/// A press on a Settings button (the tools' gear, rail's row): opens the
/// settings window, or closes it while it shows. The press took focus from
/// the window, so a pressed button closes it rather than focusing it again.
fn toggle_prefs(app: &mut Tern) {
	if super::prefs::is_open(app) {
		super::prefs::close(app);
	} else {
		super::prefs::open(app, None);
	}
}

/// Keeps the Settings buttons (the tools' gear, rail's row) pressed while
/// the settings window shows, as Find is while its bar is open.
fn sync_prefs(app: &mut Tern) {
	let open = super::prefs::is_open(app);
	let pressed = if open { "true" } else { "false" };
	let inner = strip(app);
	let tools = child(&app.ui, inner, "tb-tools");
	for tool in [child(&app.ui, tools, "tb-prefs"), child(&app.ui, inner, "tb-set")] {
		app.ui.patch_attr(tool, "aria-pressed", pressed);
	}
}

/// Syncs the tabs and the widget bar.
pub fn sync(app: &mut Tern) {
	let _span = tracing::trace_span!("tabbar_sync").entered();
	sync_find(app);
	sync_prefs(app);
	// Picked tabs that no longer hold (closed, another tab or session
	// active) are dropped for good.
	retain_picked(&app.session, &mut app.tabbar.picked);
	let rows = rows_in(app, app.session.space, &app.tabbar.picked);
	let live: Buttons = buttons(app).collect();
	let active = live
		.iter()
		.copied()
		.find(|&(_, root)| app.ui.has_class(root, "on"));
	let selected = active.map(|(id, _)| id) != rows.iter().find(|r| r.on).map(|r| r.id);
	if live.len() != rows.len() || selected {
		app.tabbar.reveal = Some(Reveal::Selection);
	} else if app.tabbar.reveal.is_none() && active.is_some_and(|(_, root)| active_shows(app, root))
	{
		app.tabbar.reveal = Some(Reveal::Reflow(app.ui.layout_revision(app.tabbar.tabs)));
	}
	if live.len() == rows.len() && live.iter().zip(&rows).all(|((id, _), row)| *id == row.id) {
		update_tabs(app, &rows, &live, active, selected);
	} else {
		end_motion(app);
		if live.is_empty() || rows.is_empty() || !app.ui.layout_ready(app.tabbar.tabs) {
			patch_tabs(app, &rows);
			stencil_kit::focus::rove(&mut app.ui, app.tabbar.tabs);
		} else {
			animate_tabs(app, &rows, &live, active);
		}
	}
	// After both tab lists refilled their tabs.
	super::tabcard::sync(app);
	super::widgets::sync(app);
}

/// Whether any of the active tab was visible in the last layout.
fn active_shows(app: &Tern, root: NodeId) -> bool {
	let host = app.tabbar.tabs;
	let at = app.ui.node(host).scroll;
	let view = app.ui.client_size(host);
	let view = [view.w, view.h];
	let place = app.ui.offset_in(root, host);
	let size = app.ui.box_size(root);
	let size = [size.w, size.h];
	(0..2).all(|axis| place[axis] + size[axis] > at[axis] && place[axis] < at[axis] + view[axis])
}

fn button(app: &Tern, tab: u64) -> Option<NodeId> {
	buttons(app).find_map(|(id, root)| (id == tab).then_some(root))
}

fn active_root(app: &Tern) -> Option<NodeId> {
	buttons(app).find_map(|(_, root)| app.ui.has_class(root, "on").then_some(root))
}

/// Marks the strip's edges that tabs hide past after layout or scrolling.
///
/// `.more-start` while the strip is scrolled past tabs, `.more-end` while
/// tabs overflow past its end: the horizontal layouts fade that edge.
pub fn follow(app: &mut Tern) {
	let _span = tracing::trace_span!("tabbar_follow").entered();
	let reveal = match app.tabbar.reveal.take() {
		Some(Reveal::Selection) => true,
		Some(Reveal::Reflow(before)) => app.ui.layout_revision(app.tabbar.tabs) != before,
		None => false,
	};
	if reveal && let Some(root) = active_root(app) {
		app.ui
			.scroll_into_view(root, stencil_ui::ScrollBlock::Nearest);
	}
	let host = app.tabbar.tabs;
	let at = app.ui.node(host).scroll;
	let max = app.ui.max_scroll(host);
	let more = [at.x > 0.5 || at.y > 0.5, max.x - at.x > 0.5 || max.y - at.y > 0.5];
	app.ui.toggle_class(host, "more-start", more[0]);
	app.ui.toggle_class(host, "more-end", more[1]);
}

/// The pointer moved: the pill comes back. Only a move to another place:
/// Windows repeats the last move where the pointer rests (as the cursor
/// hides for typing, or the window changes under it), which would bring the
/// pill back after every keystroke and fade it again with the next.
fn moved(app: &mut Tern, at: Vec2) {
	if app.tabbar.pointer.replace(at) != Some(at) {
		set_typing(app, false);
	}
}

/// The user typed into a grid: under the float layout the pill fades.
pub fn typed(app: &mut Tern) {
	if super::shell::chrome(app) == Layout::Float {
		set_typing(app, true);
	}
}

/// Sets `.tb-in.tn-typing` when it changes: on the pill itself, as a class
/// on `html` would re-match every element's selectors at each burst of
/// typing; and on the stage, which (compact) reclaims the bar's strip while
/// the pill is hidden (`styles/layouts.css`), with the peek overlay that
/// covers it.
fn set_typing(app: &mut Tern, on: bool) {
	if app.ui.has_class(app.tabbar.bar, "tn-typing") != on {
		app.ui.toggle_class(strip(app), "tn-typing", on);
		let stage = app.stage.root();
		app.ui.toggle_class(stage, "tn-typing", on);
		let peek = app.peek.root();
		app.ui.toggle_class(peek, "tn-typing", on);
		app.ui.toggle_class(app.tabbar.bar, "tn-typing", on);
	}
}

/// Motion in progress follows a title or status change on the layout
/// pass. A selection starts a new ride from the previously active button,
/// once the strip shows the selected one.
fn update_tabs(
	app: &mut Tern,
	rows: &[TabRow],
	live: &[(u64, NodeId)],
	active: Option<(u64, NodeId)>,
	selected: bool,
) {
	let from = if selected {
		end_motion(app);
		active.zip(pill(app)).map(|((tab, root), pill)| {
			let rect = place(app, root, strip_zoom(app));
			(root, Spot { tab, rect, color: tint_of(&app.ui, root) }, pill)
		})
	} else {
		None
	};
	// No key joined, left or moved. Keep the key table and any flight
	// layer intact, even when the selection or its following neighbor changed.
	let mut next = None;
	for (i, &(_, node)) in live.iter().enumerate() {
		patch_tab(&mut app.ui, node, rows, i);
		if rows[i].on {
			next = Some((&rows[i], node));
		}
	}
	if !selected {
		return;
	}
	let host = app.tabbar.tabs;
	if let (Some((from_root, from, pill)), Some((row, to_root))) = (from, next)
		&& from.rect.w > 0.0
	{
		// The fill rides in a view laid over what the strip shows ([`view`]):
		// scrolled to the tab after that (by [`follow`]), the strip would
		// leave the view behind, cutting the fill off where it showed before.
		app.ui
			.scroll_into_view(to_root, stencil_ui::ScrollBlock::Nearest);
		let zoom = strip_zoom(app);
		let to = Spot { tab: row.id, rect: place(app, to_root, zoom), color: row.color };
		if to.rect.w > 0.0 && to.rect.h > 0.0 {
			let mut motion = Motion::default();
			let tabs = live.iter().map(|&(id, root)| {
				let rect = place(app, root, zoom);
				(id, root, rect, rect)
			});
			let labels = labels(&app.ui, (from.tab, to.tab), tabs);
			let origin = scrolled(app, zoom);
			let ui = &mut app.ui;
			view(ui, host, &mut motion, origin);
			let ms = ride(
				ui,
				host,
				pill,
				&mut motion,
				(GlideFrom::Drawn(from_root), from),
				(to_root, to),
				&labels,
			);
			let bar = app.tabbar.bar;
			motion.timer = Some(app.ui.after_for(bar, ms, move |doc| {
				doc.emit(bar, TabbarAction::EndMotion);
			}));
			app.tabbar.motion = Some(motion);
			if !super::stage::lagging(app) {
				hold_motion(app);
			}
		}
	}
	stencil_kit::focus::rove(&mut app.ui, host);
}

/// The departing button's tint, independent of the next session projection.
fn tint_of(ui: &Document, root: NodeId) -> Option<TabColor> {
	ui.attr(root, "data-tc")
		.and_then(|v| v.text())
		.and_then(|s| TabColor::ALL.into_iter().find(|c| c.key() == s.as_ref()))
}

fn patch_tab(doc: &mut Document, node: NodeId, rows: &[TabRow], i: usize) {
	let row = &rows[i];
	tabrow::patch(doc, node, tabrow::Row {
		tab:     row.id,
		title:   &row.title,
		named:   row.named,
		labels:  &row.labels,
		color:   row.color,
		limits:  &row.limits,
		deck:    &row.deck,
		on:      row.on,
		picked:  row.picked,
		nth:     Some(i),
		content: tabrow::Content::Bar {
			faces:    &row.faces,
			sub:      &row.sub,
			activity: row.activity,
			post:     i > 0 && rows[i - 1].on,
			peer:     row.peer,
			headed:   row.headed,
		},
	});
}

fn patch_tabs(app: &mut Tern, rows: &[TabRow]) {
	let host = app.tabbar.tabs;
	app.ui.reconcile_children(
		host,
		rows.iter().enumerate().map(|(i, row)| (host, row.id, i)),
		|doc, parent, &id, &i| {
			let root = tabrow::mount(doc, parent, id, List::Bar);
			patch_tab(doc, root, rows, i);
			root
		},
		|doc, node, _, &i| patch_tab(doc, node, rows, i),
	);
}

/// Positions `node` absolutely at `place`, in its parent's px.
fn pin(ui: &mut Document, node: NodeId, place: Rect) {
	ui.set_style(
		node,
		InlineStyle::new()
			.with(Property::Position, Keyword::Absolute)
			.with(Property::Left, place.x)
			.with(Property::Top, place.y)
			.with(Property::Width, place.w)
			.with(Property::Height, place.h),
	);
}

/// Tab button `root`'s box in the strip's content coordinates (what an
/// absolutely placed child of `.tb-tabs` uses, in its px at zoom `zoom`:
/// what its styles and animations write): its place in the last layout.
fn place(app: &Tern, root: NodeId, zoom: Zoom) -> Rect {
	let at = app.ui.offset_in(root, app.tabbar.tabs);
	let size = zoom.local_size(app.ui.box_size(root));
	Rect::from_origin_size(Vec2::new(zoom.local(at.x), zoom.local(at.y)), size)
}

/// The strip's zoom as last laid out, without flushing pending stage changes.
fn strip_zoom(app: &Tern) -> Zoom {
	let zoom = app.ui.node(app.tabbar.tabs).style().computed.zoom();
	Zoom::new(zoom.max(f32::EPSILON))
}

/// The strip's scroll offset in its px at zoom `zoom` (those of [`place`]).
fn scrolled(app: &Tern, zoom: Zoom) -> Vec2 {
	let at = app.ui.node(app.tabbar.tabs).scroll;
	Vec2::new(zoom.local(at.x), zoom.local(at.y))
}

/// The shape of the active tab's floating fill (the pill that glides).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pill {
	/// Corners of 8 px (tiles).
	Rounded,
	/// A capsule (float's and studio's tab pills, the dock's, the phone's
	/// tab bar).
	Capsule,
}

impl Pill {
	/// Its corner radius on tab box `tab` (px).
	fn radius(self, tab: Rect) -> f64 {
		match self {
			Self::Capsule => f64::from(tab.h) / 2.0,
			Self::Rounded => 8.0,
		}
	}
}

/// How the window draws the active tab's fill: a pill that glides, unless
/// rail, whose column marks the open tab as a card in place.
fn pill(app: &Tern) -> Option<Pill> {
	match super::shell::layout(app) {
		Some(Layout::Rail) => None,
		Some(Layout::Tiles) => Some(Pill::Rounded),
		Some(Layout::Float | Layout::Studio | Layout::Dock) | None => Some(Pill::Capsule),
	}
}

/// Sends the open tab's label after its fill as the tab closes: `node`, the
/// tab's last frame, drifts [`CARRY`] of the way the fill's trailing end
/// goes from tab box `from` to `to`, no further than the fill reaches past
/// the tab, as it fades and blurs ([`CARRY_MS`]). Its close button goes at
/// once: the fill's tail narrows off it first.
fn carry(ui: &mut Document, motion: &mut Motion, node: NodeId, (from, to): (Rect, Rect)) {
	let d = (to.center() - from.center()) * CARRY;
	let drift = Vec2::new(
		d.x.clamp((to.x - from.x).min(0.0), (to.right() - from.right()).max(0.0)),
		d.y.clamp((to.y - from.y).min(0.0), (to.bottom() - from.bottom()).max(0.0)),
	);
	if drift != Vec2::ZERO {
		let (dx, dy) = (f64::from(drift.x), f64::from(drift.y));
		let keys = WAYS
			.0
			.iter()
			.map(|&(_, trail)| {
				Keyframe::new().set(Property::Transform, Transform::translate(dx * trail, dy * trail))
			})
			.collect();
		let t = timing(WAYS.1, TimingFunction::Linear, Fill::Forwards);
		motion.anims.push(ui.animate(node, keys, t));
	}
	let out = vec![
		Keyframe::new()
			.set(Property::Opacity, 1.0_f32)
			.set(Property::Filter, FilterFn::Blur(Length::ZERO)),
		Keyframe::new()
			.set(Property::Opacity, 0.0_f32)
			.set(Property::Filter, FilterFn::Blur(Length::Px(3.0))),
	];
	let t = timing(CARRY_MS, TimingFunction::EASE_IN_OUT, Fill::Forwards);
	motion.anims.push(ui.animate(node, out, t));
	if let Some(close) = tab_close_button(ui, node) {
		let t = timing(LEAVE_MS, OUT, Fill::Forwards);
		motion.anims.push(ui.animate(close, fade(1.0, 0.0), t));
	}
}

/// Moves the retained buttons to `rows`, FLIP from where they showed.
///
/// The strip scrolls to show the active tab at once; as every tab travels
/// from where it showed, it seems to scroll there on their spring. Closed
/// tabs fade out and the fill flows in a `.tb-view` over the strip's view,
/// which adds no room to scroll into (else the strip would scroll there,
/// and jump back as they go). With some tab staying (tabs opened, closed or
/// moved): the ones that stay slide to their new places on [`TAB_SPRING`],
/// new ones' contents fade in drifting [`ARRIVE_DX`] px leftward, closed
/// ones fade out where they showed, and the active fill flows
/// to the active tab ([`ride`]), from a closed tab too: its label goes
/// after the fill ([`carry`]) unless a tab slides over where it showed. The
/// strip keeps the room it showed on the first frame and gives it up on the
/// tabs' spring, never ahead of the fill (shrunk at once, it cut a closed
/// tab and the fill leaving it off). With none staying (another session's
/// tabs): the old contents fade out, the strip rests empty a beat, and the
/// new contents fade in; the fill is there at once.
fn animate_tabs(
	app: &mut Tern,
	rows: &[TabRow],
	old: &[(u64, NodeId)],
	previous: Option<(u64, NodeId)>,
) {
	let host = app.tabbar.tabs;
	// Start at the last displayed geometry, not an intermediate layout of
	// the new stage with the old tabs, and where a drag that just dropped
	// left them ([`tabdrag::shift`]). All buttons share one zoom and scroll.
	let zoom = strip_zoom(app);
	let origin = scrolled(app, zoom);
	let old_size = zoom.local_size(app.ui.client_size(host));
	let was: HashMap<u64, Rect> = old
		.iter()
		.map(|&(id, node)| (id, place(app, node, zoom) + tabdrag::shift(app, node) - origin))
		.collect();
	let active_was =
		previous.map(|(tab, root)| Spot { tab, rect: was[&tab], color: tint_of(&app.ui, root) });
	let next: HashSet<_> = rows.iter().map(|row| row.id).collect();
	let swap = !old.iter().any(|(id, _)| next.contains(id));
	let on = rows.iter().find(|row| row.on);
	let mut motion = Motion::default();
	let mut span = if swap {
		SWAP_OUT_MS + SWAP_GAP_MS + SWAP_IN_MS
	} else {
		ARRIVE_MS.max(LEAVE_MS)
	};
	let mut active = None;
	let mut shown = Vec::with_capacity(rows.len());
	// Mark departing rows as exits before keyed removal. Once reconciled
	// the flight layer owns them until its last spring lands. They leave the
	// key table for good: reopening the same id mounts a fresh live button.
	let mut leaving = Vec::new();
	for &(id, node) in old {
		if !next.contains(&id) {
			app.ui.add_class(node, "leaving");
			app.ui
				.exit_node(node, stencil_ui::ExitTransition::class("leaving"));
			if app.ui.contains(node) {
				app.ui.set_attr(node, "aria-hidden", "true");
				app.ui.set_attr(node, "aria-selected", "false");
				app.ui.set_attr(node, "disabled", true);
				app.ui.set_attr(node, "tabindex", "-1");
				leaving.push((node, was[&id]));
			}
		}
	}
	patch_tabs(app, rows);
	for &(node, _) in &leaving {
		app.ui.cancel_exit(node);
		app.ui.lift(node);
	}
	stencil_kit::focus::rove(&mut app.ui, host);
	let live: Buttons = buttons(app).collect();
	let stays = |id: u64| {
		live
			.iter()
			.find_map(|&(key, node)| (key == id).then_some(node))
	};
	let left_root = active_was.and_then(|was| stays(was.tab));
	let to_root = on.and_then(|row| stays(row.id));
	// Reveal lays out the new strip. Snapshot the destination before any
	// animations dirty it again; never flush between individual buttons.
	let zoom = if let Some(root) = to_root {
		app.ui
			.scroll_into_view(root, stencil_ui::ScrollBlock::Nearest);
		strip_zoom(app)
	} else {
		app.ui.zoom_of(host)
	};
	let size = zoom.local_size(app.ui.client_size(host));
	let origin = scrolled(app, zoom);
	let flip_motion = FlipMotion::Spring(TAB_SPRING, Fill::Backwards);
	for (key, node) in live {
		let from = was.get(&key).copied();
		let to = place(app, node, zoom) - origin;
		let travel = from.and_then(|from| flip_motion.play(&mut app.ui, node, from, to));
		if let Some(row) = on.filter(|row| row.id == key) {
			active = Some(Spot { tab: row.id, rect: to, color: row.color });
		}
		shown.push((key, node, from.unwrap_or(to), to));
		if from.is_some() {
			if let Some((anim, ms)) = travel {
				motion.anims.push(anim);
				span = span.max(ms);
				tabdrag::carries(app, node, ms);
			}
			continue;
		}
		let ui = &mut app.ui;
		// A new tab's contents come in; its fill (when active) is the
		// gliding pill's, or there at once.
		let (keys, t) = if swap {
			let mut t = timing(SWAP_IN_MS, TimingFunction::EASE, Fill::Backwards);
			t.delay = SWAP_OUT_MS + SWAP_GAP_MS;
			(fade(0.0, 1.0), t)
		} else {
			let keys = vec![
				Keyframe::new()
					.set(Property::Transform, Transform::translate(ARRIVE_DX, 0.0))
					.set(Property::Opacity, 0.0_f32),
				Keyframe::new().at(0.6).set(Property::Opacity, 1.0_f32),
				Keyframe::new()
					.set(Property::Transform, Transform::translate(0.0, 0.0))
					.set(Property::Opacity, 1.0_f32),
			];
			(keys, timing(ARRIVE_MS, OUT, Fill::Backwards))
		};
		for part in ui.children(node).to_vec() {
			motion.anims.push(ui.animate(part, keys.clone(), t));
		}
	}
	let pill = pill(app);
	let ui = &mut app.ui;
	let layer = view(ui, host, &mut motion, origin);
	let hand = match (active_was, active, pill) {
		(Some(from), Some(to), Some(pill))
			if !swap && (from.tab != to.tab || from.rect != to.rect) =>
		{
			Some((from, to, pill))
		},
		_ => None,
	};
	// The strip keeps the room it showed on the first frame and gives it
	// up as its tabs close in, never ahead of the fill.
	if !swap && !leaving.is_empty() {
		let sides: [(Property, f32, f32, fn(&DRect) -> f64); 2] = [
			(Property::MinWidth, old_size.w, size.w, DRect::right),
			(Property::MinHeight, old_size.h, size.h, DRect::bottom),
		];
		for (side, start, end, far) in sides {
			if start <= end {
				continue;
			}
			let (start, end) = (f64::from(start), f64::from(end));
			let room = |x: f64| end + (start - end) * (1.0 - x);
			let (keys, ms) = match hand {
				Some((from, to, pill)) => {
					let radius = pill.radius(to.rect);
					let keys = WAYS
						.0
						.iter()
						.map(|&way| {
							let (head, tail, stretch) = drops((from.rect, to.rect), way);
							let fill = outline(head, tail, stretch, radius)
								.iter()
								.map(|(r, _)| far(r))
								.fold(f64::MIN, f64::max);
							Keyframe::new().set(side, room(way.0).max(fill.min(start)))
						})
						.collect();
					(keys, WAYS.1)
				},
				None => spring_frames(TAB_SPRING.0, TAB_SPRING.1, |x, _, _| {
					Keyframe::new().set(side, room(x))
				}),
			};
			let t = timing(ms, TimingFunction::Linear, Fill::Backwards);
			motion.anims.push(ui.animate(host, keys, t));
			span = span.max(ms);
		}
	}
	let mut left_root = left_root;
	for (node, place) in leaving {
		pin(ui, node, place);
		ui.append(layer, node);
		if ui.has_class(node, "on") {
			left_root.get_or_insert(node);
		}
		let after = shown
			.iter()
			.any(|&(_, _, was, _)| was.x > place.x || was.y > place.y);
		if let Some((from, to, _)) = hand.filter(|_| ui.has_class(node, "on") && !after) {
			carry(ui, &mut motion, node, (from.rect, to.rect));
			continue;
		}
		let ms = if swap { SWAP_OUT_MS } else { LEAVE_MS };
		motion
			.anims
			.push(ui.animate(node, fade(1.0, 0.0), timing(ms, OUT, Fill::Forwards)));
	}
	let switched = if let Some((from, to, pill)) = hand
		&& let Some(left) = left_root
		&& let Some(to_root) = to_root
	{
		let labels = labels(ui, (from.tab, to.tab), shown);
		span = span.max(ride(
			ui,
			host,
			pill,
			&mut motion,
			(GlideFrom::Drawn(left), from),
			(to_root, to),
			&labels,
		));
		from.tab != to.tab
	} else {
		false
	};
	let bar = app.tabbar.bar;
	motion.timer = Some(ui.after_for(bar, span, move |doc| {
		doc.emit(bar, TabbarAction::EndMotion);
	}));
	app.tabbar.motion = Some(motion);
	if switched && !super::stage::lagging(app) {
		hold_motion(app);
	}
}

/// Fills the gliding `pill` with `.tb-fill` layers wearing the color labels
/// of the tab it leaves and the one it reaches ([`color`]): the new one
/// comes in over the old one's as that goes, on the leading end's spring
/// (one layer, still, when their colors match). Returns how long that
/// takes (ms; none without a fade).
fn tint(
	ui: &mut Document,
	motion: &mut Motion,
	pill: NodeId,
	(from, to): (Option<TabColor>, Option<TabColor>),
) -> f64 {
	let fades = from != to;
	let mut span: f64 = 0.0;
	for (tint, rise) in [(from, false), (to, true)] {
		if !fades && !rise {
			continue;
		}
		let fill = ui.create(Tag::Span);
		ui.append(pill, fill);
		ui!(patch ui, fill => <span class="tb-fill"/>);
		color(ui, fill, tint);
		if fades {
			let (keys, ms) = spring_frames(TAB_SPRING.0, TAB_SPRING.1, |x, _, _| {
				Keyframe::new().set(Property::Opacity, if rise { x } else { 1.0 - x })
			});
			motion.anims.push(ui.animate(
				fill,
				keys,
				timing(ms, TimingFunction::Linear, Fill::Forwards),
			));
			span = span.max(ms);
		}
	}
	span
}

/// The active fill's leading end as a layout travel ([`ride`]):
/// [`TAB_SPRING`] as the engine's perceptual spring (ω = √529 = 23 rad/s,
/// critically damped: a duration of 2π/ω), moving the fill's box by
/// position alone so its liquid shape is never scaled.
fn tab_flip() -> Flip {
	Flip::spring(std::f64::consts::TAU / TAB_SPRING.0.sqrt() * 1000.0, 0.0).translate_only()
}

/// Lays a `.tb-view` over the strip's view in `host` (`.tb-tabs`; its
/// scroll offset `origin`, px of [`place`]) for `motion`: what flies over
/// the tabs (the riding fill, closed tabs' last frames) lies in it, clipped
/// to what the strip shows and adding no room to scroll into. After the
/// tabs, so the first tab stays the strip's first child.
fn view(ui: &mut Document, host: NodeId, motion: &mut Motion, origin: Vec2) -> NodeId {
	let layer = ui.create(Tag::Span);
	ui.append(host, layer);
	ui!(patch ui, layer => <span class="tb-view" aria-hidden="true"/>);
	ui.set_style(
		layer,
		InlineStyle::new()
			.with(Property::Left, origin.x)
			.with(Property::Top, origin.y),
	);
	motion.view = Some((layer, origin));
	motion.nodes.push(layer);
	layer
}

/// Rides the active fill shaped `shape` from tab `from` (`.0`: where the
/// tab it leaves shows, [`GlideFrom::Drawn`]) to tab button `to.0` in
/// `motion`'s view ([`view`]), the tabs' own fill hidden meanwhile
/// (`.flying` on `host`): a `.tb-glide` the layout pass lays over the tab
/// it flows to, in the strip's other layer, and carries there by position
/// on [`tab_flip`] ([`stencil_ui::Document::glide_from`]), turning from
/// where it shows when the tab moves or resizes on the way, so nothing
/// measures it or rewrites its way. Its `.tb-pill` body lies around the
/// glide and takes the liquid shape in the glide's own frame, planned as
/// each travel starts ([`retrace`]), at rest the glide's box until then.
/// Its `.tb-fill` layers crossfade the color labels ([`tint`]): a retarget
/// changes where it goes, never which tab, so their colors stay. The labels
/// it passes take the open tab's ink ([`ink`], planned from the spots, and
/// replanned from a retarget's travel). Records it in `motion` and returns
/// how long it takes (ms).
fn ride(
	ui: &mut Document,
	host: NodeId,
	shape: Pill,
	motion: &mut Motion,
	(from, from_spot): (GlideFrom, Spot),
	(to, to_spot): (NodeId, Spot),
	labels: &[Label],
) -> f64 {
	let into = match motion.view {
		Some((layer, _)) => layer,
		None => host,
	};
	let flip = tab_flip();
	let (a, b) = (from_spot.rect, to_spot.rect);
	let radius = shape.radius(b);
	// Room for the fill from any tab the strip shows, on every side (the
	// way may run either way, and the leading box may set off wider than
	// the glide it ends as): [`bodies`] holds the tail within [`REACH`] of
	// half a tab's height of the leading box, no wider or taller than the
	// widest and tallest tab. Each travel's plan grows
	// it to what it really reaches ([`retrace`]).
	let (wide, tall) = labels
		.iter()
		.flat_map(|l| [l.from, l.to])
		.chain([a, b])
		.fold((0.0_f64, 0.0_f64), |(w, h), r| (w.max(f64::from(r.w)), h.max(f64::from(r.h))));
	let side = wide.max(tall) + REACH * tall / 2.0 + REACH_MARGIN;
	let reach = Sides { left: side, top: side, right: side, bottom: side };
	let glide = ui.create(Tag::Span);
	ui.append(into, glide);
	ui!(patch ui, glide => <span class="tb-glide" aria-hidden="true"/>);
	let pill = ui!(retain ui, glide => <span class="tb-pill"/>);
	let rest = rest_shape(reach, f64::from(b.w), f64::from(b.h), radius);
	ui.set_style(pill, reach.style());
	let ms = WAYS.1;
	let t = timing(ms, TimingFunction::Linear, Fill::Forwards);
	let body = ui.animate(pill, rest, t);
	ui.set_state(glide, Ride { body, radius, reach, trail: Vec::new(), inks: Vec::new() });
	ui.on_flip_travel(glide, move |doc, travel| retrace(doc, glide, pill, travel));
	ui.glide_from(glide, from, to, flip);
	ui.add_class(host, "flying");
	motion.anims.push(body);
	motion.nodes.push(glide);
	motion.glide = Some(glide);
	let inks = ink(ui, motion, (a, b), labels, t);
	if let Some(ride) = ui.state_mut::<Ride>(glide) {
		ride.inks = inks;
	}
	ms.max(tint(ui, motion, pill, (from_spot.color, to_spot.color)))
}

/// The least room the riding body keeps past what its plan reaches (px):
/// the rounding where its beads cross and the drop shadow's contact.
const REACH_MARGIN: f64 = 2.0;

/// The fill at rest on a glide `w` × `h` (px) in a body reaching `reach`
/// past it, corners `radius`.
fn rest_shape(reach: Sides, w: f64, h: f64, radius: f64) -> Vec<Keyframe> {
	let rest = shape_key(reach, &[(DRect::new(0.0, 0.0, w, h), radius)]);
	vec![rest.clone(), rest]
}

/// Each contour sits in the leading box's frame, snapped to hundredths
/// of a CSS pixel so the resting and moving outlines agree.
fn shape_key(reach: Sides, blobs: &[Blob]) -> Keyframe {
	let px = |x: f64| Length::from((x * 100.0).round_ties_even() / 100.0);
	let head = blobs[0].0;
	let shapes = blobs
		.iter()
		.map(|&(r, corner)| {
			let (x, y) = (reach.left + r.x - head.x, reach.top + r.y - head.y);
			RoundRect::new([x, y, r.w, r.h].map(px), px(corner))
		})
		.collect();
	Keyframe::new().set(shape::property(), ShapeUnion { smoothness: Length::ZERO, shapes })
}

/// Plans the riding fill's liquid body (`pill` on `glide`, [`Ride`]) for a
/// travel as it starts, the first or a retarget, from the travel itself:
/// the leading end is the glide's box, `travel.flip`'s progress of the way
/// from where it set off to where it goes (so its size grows as the layout
/// pass moves it), and sits at the body's corner, reach in from its edges;
/// the tail's box follows on [`TRAIL_SPRING`] after [`TRAIL_DELAY_MS`] from
/// where it was (on a retarget, where the plan under way had it now, so
/// head and tail turn together) to the box the glide goes to, narrowed and
/// held in [`REACH`] of the leading box ([`bodies`]). The body's reach
/// grows to what this plan reaches on each side (a wider tab, a longer
/// way): far edges by its size, laid out on the next layout, which the
/// plan's first frames (still where the fill was, inside the old reach) do
/// not need; a near edge, past the bound [`ride`] gave it from every tab
/// the strip showed (a tab grown wider than all of them), by moving its
/// origin with a translation on the frame the plan starts, so what is
/// drawn stays put ([`Sides::style`]). A retarget also replans the
/// labels' ink from this travel ([`reink`]). Restarts the body's animation
/// on the new plan (held with the travel when that waits).
fn retrace(doc: &mut Document, glide: NodeId, pill: NodeId, travel: FlipTravel) {
	let Some(ride) = doc.state::<Ride>(glide) else {
		return;
	};
	let (body, radius, held) = (ride.body, ride.radius, ride.reach);
	// The travel is in layout px; the pill is drawn inside the zoomed strip
	// (`#tabbar`'s `zoom`), in its own px as the rest shape is ([`place`]),
	// else the zoom applies twice and the fill rides too big.
	let zoom = Zoom::new(doc.node(glide).style().computed.zoom()).at_least(f32::EPSILON);
	let (from, to) = (local_box(zoom, travel.from), local_box(zoom, travel.to));
	let last = WAYS.0.len().saturating_sub(1);
	let step = 1000.0 / SAMPLE_HZ;
	// The tail's box when the travel sets off: the head's, or, on a
	// retarget, where the plan under way had it.
	let tail_from = travel
		.retarget
		.then(|| {
			let at = doc.anim_current_time(body)?;
			let i = ((at / step).round() as usize).min(ride.trail.len().checked_sub(1)?);
			ride.trail.get(i).copied()
		})
		.flatten()
		.unwrap_or(from);
	let size = (from.w.min(to.w), to.h);
	let mut trail = Vec::with_capacity(WAYS.0.len());
	// Each sample's outline (its head first), and what it reaches past the
	// glide (its box is `to`'s size wherever it is drawn).
	let mut need = Sides::default();
	let plan: Vec<[Blob; BEADS + 1]> = WAYS
		.0
		.iter()
		.enumerate()
		.map(|(i, &(_, behind))| {
			let (lead, behind) = if i == last {
				(1.0, 1.0)
			} else {
				(f64::from(travel.flip.progress(i as f64 * step)), behind)
			};
			let base = between(tail_from, to, behind);
			trail.push(base);
			let (head, tail, stretch) = bodies(between(from, to, lead), base, size);
			let blobs = outline(head, tail, stretch, radius);
			for &(r, _) in &blobs {
				let (x, y) = (r.x - head.x, r.y - head.y);
				need = need.max(Sides {
					left:   -x + REACH_MARGIN,
					top:    -y + REACH_MARGIN,
					right:  x + r.w - to.w + REACH_MARGIN,
					bottom: y + r.h - to.h + REACH_MARGIN,
				});
			}
			blobs
		})
		.collect();
	let reach = held.max(need);
	let keys = plan.iter().map(|blobs| shape_key(reach, blobs)).collect();
	let inks = match doc.state_mut::<Ride>(glide) {
		Some(ride) => {
			ride.trail = trail;
			ride.reach = reach;
			if travel.retarget {
				ride.inks.clone()
			} else {
				Vec::new()
			}
		},
		None => return,
	};
	if !doc.contains(pill) {
		return;
	}
	if reach != held {
		doc.set_style(pill, reach.style());
	}
	doc.anim_set_keyframes(body, keys);
	doc.anim_seek(body, 0.0);
	doc.anim_play(body);
	if travel.deferred {
		doc.anim_defer_start(body);
	}
	if travel.retarget {
		let heads: Vec<DRect> = plan.iter().map(|blobs| blobs[0].0).collect();
		let layer = doc.parent(glide).expect("the fill rides in a layer");
		let inks = reink(doc, layer, zoom, inks, &heads, travel.deferred);
		if let Some(ride) = doc.state_mut::<Ride>(glide) {
			ride.inks = inks;
		}
	}
}

/// A layout box in the strip's own px, for both the fill and its labels.
fn local_box(zoom: Zoom, rect: Rect) -> DRect {
	DRect::from(rect.as_drect().to_array().map(|px| zoom.local_f64(px)))
}

/// Replans the ink of the labels a retargeted fill may pass ([`Ink`]) from
/// its new travel, the leading box per sample `heads` (the travel's px):
/// each label, where it is laid out now in the same px, takes the open
/// tab's ink as much as the fill covers it, frame for frame with the
/// body's new plan; a label it now reaches gets an ink of its own, one
/// already inked restarts on the new plan. Returns the inks as they are.
fn reink(
	doc: &mut Document,
	layer: NodeId,
	zoom: Zoom,
	mut inks: Vec<Ink>,
	heads: &[DRect],
	deferred: bool,
) -> Vec<Ink> {
	let t = timing(WAYS.1, TimingFunction::Linear, Fill::Forwards);
	// The labels are siblings of the view carrying the fill. Compare in
	// that view's content coordinates, including any scroll between them.
	let root = doc.root();
	let origin = doc.scrolled_offset_in(layer, root) - doc.node(layer).scroll;
	let restart =
		|doc: &mut Document, anim: Option<AnimId>, node: NodeId, keys: Vec<Keyframe>| match anim {
			Some(anim) => {
				doc.anim_set_keyframes(anim, keys);
				doc.anim_seek(anim, 0.0);
				doc.anim_play(anim);
				if deferred {
					doc.anim_defer_start(anim);
				}
				anim
			},
			None => {
				let anim = doc.animate(node, keys, t);
				if deferred {
					doc.anim_defer_start(anim);
				}
				anim
			},
		};
	for ink in &mut inks {
		if !doc.contains(ink.root) || !doc.layout_ready(ink.root) {
			continue;
		}
		let at = doc.scrolled_offset_in(ink.root, root) - origin;
		let label = local_box(zoom, Rect::from_origin_size(at, doc.box_size(ink.root)));
		let covers: Vec<f64> = heads.iter().map(|&head| covered(head, label)).collect();
		if ink.color.is_none() && !ink.end && covers.iter().all(|&c| c <= 0.0) {
			continue;
		}
		let keys = ink_keys(doc, ink.root, &covers);
		ink.color = Some(restart(doc, ink.color, ink.root, keys));
		if let (true, Some(close)) = (ink.end, ink.close)
			&& doc.contains(close)
		{
			ink.shown = Some(restart(doc, ink.shown, close, shown_keys(&covers)));
		}
	}
	inks
}

/// A tab's label as the gliding fill passes over it ([`ride`], [`ink`]):
/// its button, its close button, the box it travels from and the one it
/// travels to on [`TAB_SPRING`] (both the fill's px), and whether the fill
/// sets off from it or lands on it.
#[derive(Clone, Copy, Debug)]
struct Label {
	/// `.tt`.
	root:  NodeId,
	/// Its `.tn-tx`.
	close: Option<NodeId>,
	/// Where it travels from.
	from:  Rect,
	/// Where it travels to.
	to:    Rect,
	/// The tab the fill leaves or reaches (its close button follows too).
	end:   bool,
}

/// The close glyph follows the active fill on a switch or a close.
fn tab_close_button(ui: &Document, root: NodeId) -> Option<NodeId> {
	ui.children(root)
		.iter()
		.copied()
		.find(|&c| ui.has_class(c, "tn-tx"))
}

/// The labels of `tabs` (id, button, the box it travels from and to) the
/// fill from tab `ends.0` to tab `ends.1` may pass over.
fn labels(
	ui: &Document,
	ends: (u64, u64),
	tabs: impl IntoIterator<Item = (u64, NodeId, Rect, Rect)>,
) -> Vec<Label> {
	tabs
		.into_iter()
		.map(|(id, root, from, to)| Label {
			root,
			close: tab_close_button(ui, root),
			from,
			to,
			end: id == ends.0 || id == ends.1,
		})
		.collect()
}

/// Turns each of `labels` to the open tab's ink as the fill's leading end
/// (on its way from tab box `from` to `to`, a keyframe of timing `t` per
/// sample of [`WAYS`]) covers it where its own travel, on the same spring, has
/// it then, and back as it leaves, frame for frame with the
/// fill; the close buttons of the tabs it leaves and reaches show as much
/// as they are covered. Tabs it never covers are left alone. The class
/// switch underneath lands with the motion's end (`.flying` holds the
/// tabs' own transitions).
fn ink(
	ui: &mut Document,
	motion: &mut Motion,
	(from, to): (Rect, Rect),
	labels: &[Label],
	t: stencil_ui::anim::Timing,
) -> Vec<Ink> {
	let (from, to) = (from.as_drect(), to.as_drect());
	let mut inks = Vec::with_capacity(labels.len());
	for label in labels {
		let (a, b) = (label.from.as_drect(), label.to.as_drect());
		let covers: Vec<f64> = WAYS
			.0
			.iter()
			.map(|&(x, _)| covered(between(from, to, x), between(a, b, x)))
			.collect();
		let mut ink =
			Ink { root: label.root, close: label.close, end: label.end, color: None, shown: None };
		if !label.end && covers.iter().all(|&c| c <= 0.0) {
			inks.push(ink);
			continue;
		}
		let color = ui.animate(label.root, ink_keys(ui, label.root, &covers), t);
		motion.anims.push(color);
		ink.color = Some(color);
		if let (true, Some(close)) = (label.end, label.close) {
			let shown = ui.animate(close, shown_keys(&covers), t);
			motion.anims.push(shown);
			ink.shown = Some(shown);
		}
		inks.push(ink);
	}
	inks
}

/// A label the riding fill may pass ([`ink`]): its nodes, whether the fill
/// leaves or reaches its tab, and the animations inking it, if any yet.
#[derive(Clone, Copy, Debug)]
struct Ink {
	/// `.tt`.
	root:  NodeId,
	/// Its `.tn-tx`.
	close: Option<NodeId>,
	/// The tab the fill leaves or reaches.
	end:   bool,
	/// Its ink.
	color: Option<AnimId>,
	/// Its close button's.
	shown: Option<AnimId>,
}

/// How much of box `label` box `fill` covers (0–1).
fn covered(fill: DRect, label: DRect) -> f64 {
	if label.w <= 0.0 || label.h <= 0.0 {
		return 0.0;
	}
	let ix = (fill.x + fill.w).min(label.x + label.w) - fill.x.max(label.x);
	let iy = (fill.y + fill.h).min(label.y + label.h) - fill.y.max(label.y);
	(ix.max(0.0) * iy.max(0.0) / (label.w * label.h)).clamp(0.0, 1.0)
}

/// A label's ink, a keyframe per cover in `covers`: its rest ink mixed
/// toward the open tab's as much as it is covered.
fn ink_keys(ui: &Document, root: NodeId, covers: &[f64]) -> Vec<Keyframe> {
	// The labels have been laid out. Snapshot their own base tokens once
	// per travel, before the animation overlay, just as WAAPI does.
	let style = &ui.node(root).style().base;
	let ink = |name, fallback| {
		let color = style
			.var_color(name)
			.or_else(|| style.var_color(fallback))?;
		Some(AbsColor::from_rgba(color).convert(Space::Oklab))
	};
	let (Some(rest), Some(on)) = (ink("--tt-ink", "--t2"), ink("--tt-ink-on", "--t1")) else {
		return Vec::new();
	};
	covers
		.iter()
		.map(|&cover| {
			let weight = ((cover * 1000.0).round_ties_even() / 1000.0) as f32;
			let color = mix(Space::Oklab, HueMethod::Shorter, rest, None, on, Some(weight))
				.expect("complementary ink weights sum to one");
			Keyframe::new().set(Property::Color, color.to_rgba())
		})
		.collect()
}

/// A close button showing as much as its tab is covered, a keyframe per
/// cover in `covers`.
fn shown_keys(covers: &[f64]) -> Vec<Keyframe> {
	covers
		.iter()
		.map(|&c| Keyframe::new().set(Property::Opacity, c))
		.collect()
}

/// The fill's way, a sample per 120 Hz frame: how far along its leading
/// end ([`TAB_SPRING`]) and its trailing end ([`TRAIL_SPRING`] after
/// [`TRAIL_DELAY_MS`]) are, until both settle (at most 2.4 s; the last is
/// exactly there), and how long that takes (ms). What moves with the fill
/// (its shape, the labels' ink, a carried label, the strip's edge) keys a
/// frame to each sample.
static WAYS: LazyLock<(Vec<(f64, f64)>, f64)> = LazyLock::new(|| {
	const DT: f64 = 1.0 / SAMPLE_HZ;
	let settled = |s: Spring| (s.x - 1.0).abs() < 0.0015 && s.v.abs() < 0.02;
	let (mut lead, mut trail) = (Spring::default(), Spring::default());
	let mut ways = Vec::new();
	let mut t = 0.0_f64;
	while t <= 2.4 && !(t > 0.12 && settled(lead) && settled(trail)) {
		ways.push((lead.x, trail.x));
		lead.step(1.0, TAB_SPRING.0, TAB_SPRING.1, DT);
		let held = (t + DT - TRAIL_DELAY_MS / 1000.0).clamp(0.0, DT);
		trail.step(1.0, TRAIL_SPRING.0, TRAIL_SPRING.1, held);
		t += DT;
	}
	ways.push((1.0, 1.0));
	(ways, t * 1000.0)
});

/// The box `x` of the way from `a` to `b`.
fn between(a: DRect, b: DRect, x: f64) -> DRect {
	let (a, b) = (DVec4::from(a.to_array()), DVec4::from(b.to_array()));
	DRect::from((a + (b - a) * x).to_array())
}

/// The liquid fill's skeleton with its leading end `lead` and its trailing
/// end `trail` of the way from tab box `from` to `to` (in their px)
/// ([`bodies`]).
fn drops((from, to): (Rect, Rect), (lead, trail): (f64, f64)) -> (DRect, DRect, f64) {
	let (a, b) = (from.as_drect(), to.as_drect());
	bodies(between(a, b, lead), between(a, b, trail), (a.w.min(b.w), b.h))
}

/// The liquid fill's skeleton from its leading box `lead_box` and its
/// tail's unnarrowed box `trail_box`, on a way between tabs at least
/// `size.0` wide that ends on one `size.1` high: the leading box, the
/// tail's box, narrowed by [`TAIL`] and held within [`REACH`] of the
/// leading box, and how stretched the fill is (0 at rest, 1 a tab's width
/// apart), which [`outline`] draws.
fn bodies(lead_box: DRect, trail_box: DRect, (narrow, high): (f64, f64)) -> (DRect, DRect, f64) {
	let d = lead_box.center() - trail_box.center();
	let apart = d.length();
	let stretch = (apart / narrow.max(1.0)).min(1.0);
	let nw = trail_box.w * (1.0 - TAIL * stretch);
	let reach = f64::midpoint(lead_box.w, nw) + REACH * (2.0 * stretch).min(1.0) * high / 2.0;
	let pull = if apart > reach {
		1.0 - reach / apart
	} else {
		0.0
	};
	let c = trail_box.center() + d * pull;
	(lead_box, DRect::new(c.x - nw / 2.0, c.y - trail_box.h / 2.0, nw, trail_box.h), stretch)
}

/// One rounded rectangle of the fill's outline ([`outline`]): its box and
/// corner radius (px).
type Blob = (DRect, f64);

/// The liquid fill's outline from its skeleton ([`bodies`]): the leading
/// box `head` (corners `radius` at rest, a capsule once its tail trails it)
/// and [`BEADS`] circles tracing its tail as a teardrop, from a round tip
/// at the back of `tail` ([`TIP`]) swelling along a quarter sine into the
/// head's back at its full thickness, so the fill stretches as one drop
/// rather than as two boxes. Exactly `head` at rest, unioned with no
/// smoothing: the beads' own curve is the contour.
fn outline(head: DRect, tail: DRect, stretch: f64, radius: f64) -> [Blob; BEADS + 1] {
	/// 0 → 1 along a half cosine: flat at both ends.
	fn wave(x: f64) -> f64 {
		0.5 - 0.5 * (PI * x.clamp(0.0, 1.0)).cos()
	}
	let d = head.center() - tail.center();
	let apart = d.length();
	// Along the way and across it: a row of tabs or a column.
	let row = d.x.abs() >= d.y.abs();
	let along = |r: DRect| if row { (r.w, r.h) } else { (r.h, r.w) };
	let ((head_along, head_across), (tail_along, _)) = (along(head), along(tail));
	let rh = head_across / 2.0;
	let corner = radius + (rh - radius) * wave(apart / rh.max(1.0));
	let mut blobs = [(head, corner); BEADS + 1];
	if apart < 1e-3 {
		return blobs;
	}
	let u = d / apart;
	// Positions along the way from the tail's center: the tip's, its back
	// where the tail's box ends, and the center of the head's back cap,
	// where the tail meets the head at its full thickness.
	let cap = apart - (head_along / 2.0 - rh);
	let tip = rh * (1.0 - TIP * stretch);
	let start = (tip - tail_along / 2.0).min(cap);
	let len = cap - start;
	let thick = |x: f64| tip + (rh - tip) * (FRAC_PI_2 * x.clamp(0.0, 1.0)).sin();
	// Beads at even steps of length over thickness, so thin stretches get
	// as many as their curve needs: `measure[i]` is that sum up to sample i.
	const SAMPLES: usize = 64;
	let mut measure = [0.0; SAMPLES + 1];
	for i in 1..=SAMPLES {
		let x = i as f64 / SAMPLES as f64;
		measure[i] = measure[i - 1] + len / SAMPLES as f64 / thick(x).max(0.5);
	}
	for (k, blob) in blobs[1..].iter_mut().enumerate() {
		let goal = measure[SAMPLES] * k as f64 / (BEADS - 1) as f64;
		let i = measure.partition_point(|&m| m < goal).clamp(1, SAMPLES);
		let span = measure[i] - measure[i - 1];
		let within = if span > 0.0 {
			(goal - measure[i - 1]) / span
		} else {
			0.0
		};
		let x = ((i - 1) as f64 + within) / SAMPLES as f64;
		let r = thick(x);
		let c = tail.center() + u * (start + len * x);
		*blob = (DRect::new(c.x - r, c.y - r, 2.0 * r, 2.0 * r), r);
	}
	blobs
}

/// An opacity fade `from` → `to`.
fn fade(from: f32, to: f32) -> Vec<Keyframe> {
	vec![Keyframe::new().set(Property::Opacity, from), Keyframe::new().set(Property::Opacity, to)]
}

/// Whether the strip's motion is under way (tabs sliding, the fill
/// gliding): the stage warms no pane up meanwhile.
pub(super) const fn moving(app: &Tern) -> bool {
	app.tabbar.motion.is_some()
}

/// Holds the strip's motion where it is over the frame that shows the tab
/// its fill glides to (this one, or the one ending the stage's lag), then
/// runs it on from there: however long that frame takes, the fill pauses
/// rather than skipping ahead. The motion then ends with its last animation
/// rather than on the clock, which no longer matches it.
pub(super) fn hold_motion(app: &mut Tern) {
	let Tern { ui, tabbar, .. } = app;
	let Some(motion) = tabbar.motion.as_mut() else {
		return;
	};
	for &anim in &motion.anims {
		ui.anim_defer_start(anim);
	}
	// The fill's travel too, under way or about to start in this layout:
	// its shape keeps pace with it.
	if let Some(glide) = motion.glide {
		ui.defer_flip(glide);
	}
	let end = |anim: AnimId| ui.anim_duration(anim).unwrap_or(0.0);
	let Some(last) = motion
		.anims
		.iter()
		.copied()
		.max_by(|&a, &b| end(a).total_cmp(&end(b)))
	else {
		return;
	};
	if let Some(timer) = motion.timer.take() {
		ui.cancel_timer_for(tabbar.bar, timer);
	}
	ui.on_finish(last, |doc| super::defer(doc, end_motion_when_landed));
}

/// Ends the strip's motion ([`end_motion`]) once its fill has landed: a
/// retarget restarts the fill's plan ([`retrace`]), so while its body runs
/// the end waits for what is left of it.
fn end_motion_when_landed(app: &mut Tern) {
	let left = app
		.tabbar
		.motion
		.as_ref()
		.and_then(|m| m.glide)
		.and_then(|glide| app.ui.state::<Ride>(glide))
		.and_then(|ride| {
			let at = app.ui.anim_current_time(ride.body)?;
			let all = app.ui.anim_duration(ride.body)?;
			(at < all).then_some(all - at)
		});
	match left {
		Some(ms) => {
			let bar = app.tabbar.bar;
			let timer = app.ui.after_for(bar, ms, move |doc| {
				doc.emit(bar, TabbarAction::EndMotion);
			});
			if let Some(motion) = &mut app.tabbar.motion {
				motion.timer = Some(timer);
			}
		},
		None => end_motion(app),
	}
}

/// Ends the strip's motion: the fill hands back to the active tab, closed
/// tabs' last frames go.
pub(super) fn end_motion(app: &mut Tern) {
	let Some(motion) = app.tabbar.motion.take() else {
		return;
	};
	if let Some(timer) = motion.timer {
		app.ui.cancel_timer_for(app.tabbar.bar, timer);
	}
	for anim in motion.anims {
		app.ui.anim_cancel(anim);
	}
	// Inks a retarget started on labels it newly reached ([`reink`]).
	let inks: Vec<AnimId> = motion
		.glide
		.and_then(|glide| app.ui.state::<Ride>(glide))
		.map(|ride| {
			ride
				.inks
				.iter()
				.flat_map(|ink| [ink.color, ink.shown])
				.flatten()
				.collect()
		})
		.unwrap_or_default();
	for anim in inks {
		app.ui.anim_cancel(anim);
	}
	for node in motion.nodes {
		app.ui.remove(node);
	}
	app.ui.remove_class(app.tabbar.tabs, "flying");
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use stencil_ui::{InputEvent, Modifiers, Pointer, ScrollPhase};

	use super::*;
	use crate::settings::Settings;

	/// Typing fades the float pill and moving the pointer brings it back,
	/// but not a move to where the pointer already rests: Windows repeats
	/// one as the cursor hides for typing, which flashed the pill in and
	/// out with every keystroke.
	#[test]
	fn only_a_real_pointer_move_brings_the_float_pill_back() {
		let settings = Settings { layout: Layout::Float, ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, PathBuf::from("/tmp"), true));
		app.ui.set_viewport(1024.0, 600.0, 1.0);
		app.render();
		app.ui.update(1000.0);
		let (pointer, mods) = (Pointer::MOUSE, Modifiers::default());
		let to = |app: &mut Tern, x: f32, y: f32| {
			let ev = InputEvent::PointerMove { x, y, pointer, mods };
			app.ui.handle_input(ev);
			app.drain_deferred();
		};
		to(&mut app, 300.0, 300.0);
		typed(&mut app);
		assert!(app.ui.has_class(strip(&app), "tn-typing"), "typing hid the pill");
		to(&mut app, 300.0, 300.0);
		assert!(
			app.ui.has_class(strip(&app), "tn-typing"),
			"a repeated move where the pointer rests keeps it hidden"
		);
		to(&mut app, 302.0, 300.0);
		assert!(!app.ui.has_class(strip(&app), "tn-typing"), "moving the pointer brings it back");
	}

	/// Float's compact terminal takes the bar's strip back while the pill
	/// hides for typing, but never from under window controls sitting in
	/// it: its first row stayed under the traffic lights.
	#[test]
	fn typing_keeps_the_float_terminal_under_window_controls() {
		let settings = Settings { layout: Layout::Float, ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, PathBuf::from("/tmp"), true));
		app.ui.set_viewport(1024.0, 600.0, 1.0);
		app.render();
		app.ui.update(1000.0);
		let stage = app.stage.root();
		let bar = app.ui.rect(app.tabbar.bar).raw().h;
		typed(&mut app);
		app.ui.update(2000.0);
		assert_eq!(app.ui.rect(stage).raw().y, 0.0, "without controls the terminal takes the strip");
		super::super::csd::force(&mut app, stencil_kit::chrome::controls::Controls::Lights);
		app.ui.update(3000.0);
		assert!(app.ui.has_class(strip(&app), "tn-typing"), "the pill stays hidden");
		assert!(
			bar > 0.0 && app.ui.rect(stage).raw().y >= bar,
			"the terminal starts under the lights"
		);
	}
	/// Float with Side tabs has no pill, so typing never moves the terminal:
	/// it runs to the window's top, or with the tabs auto-hidden starts under
	/// the window's controls, which nothing else keeps it clear of.
	#[test]
	fn side_tabs_keep_the_float_terminal_still_while_typing() {
		let settings = Settings {
			layout: Layout::Float,
			tabs: crate::settings::TabOrientation::Vertical,
			tabs_autohide: true,
			..Settings::default()
		};
		let mut app = Tern::new(Session::new(settings, PathBuf::from("/tmp"), true));
		app.ui.set_viewport(1024.0, 600.0, 1.0);
		app.render();
		app.ui.update(1000.0);
		let stage = app.stage.root();
		assert_eq!(app.ui.rect(stage).raw().y, 0.0, "without controls the terminal runs to the top");
		typed(&mut app);
		app.ui.update(2000.0);
		assert_eq!(app.ui.rect(stage).raw().y, 0.0, "typing leaves it there");
		super::super::csd::force(&mut app, stencil_kit::chrome::controls::Controls::Lights);
		app.ui.update(3000.0);
		let under = app.ui.rect(stage).raw().y;
		assert!(under > 0.0, "the terminal starts under the lights");
		set_typing(&mut app, false);
		app.ui.update(4000.0);
		assert_eq!(app.ui.rect(stage).raw().y, under, "the pointer's return leaves it there");
	}

	/// Selecting another tab flows the fill on the shared layout motion: it
	/// sets off from the tab left, the layout pass carries it to the one
	/// selected without a measurement, and the strip's one Tab stop moves
	/// with the selection.
	#[test]
	fn a_selection_glides_the_fill_on_the_layout_pass() {
		let settings = Settings { layout: Layout::Float, ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, PathBuf::from("/tmp"), true));
		app.ui.set_viewport(1024.0, 600.0, 1.0);
		app.session.new_tab();
		app.render();
		app.ui.update(1000.0);
		let roots: Vec<NodeId> = buttons(&app).map(|(_, node)| node).collect();
		assert_eq!(roots.len(), 2);
		let active = app.session.tab().map(|t| t.id);
		let left = buttons(&app)
			.position(|(id, _)| Some(id) == active)
			.expect("an active tab");
		let picked = 1 - left;
		select(&mut app, picked);
		app.ui.update(1000.0);
		let (from, to) = (app.ui.rect(roots[left]).raw(), app.ui.rect(roots[picked]).raw());
		let glide = app
			.tabbar
			.motion
			.as_ref()
			.and_then(|m| m.glide)
			.expect("a selection glides its fill");
		let layer = app.ui.parent(glide).expect("the fill rides in a layer");
		assert!(
			app.ui.has_class(layer, "tb-view") && app.ui.parent(layer) == Some(app.tabbar.tabs),
			"in the strip's view, beside the tabs it covers"
		);
		let start = app.ui.rect_now(glide).raw();
		assert!(
			(start.x - from.x).abs() < 1.0 && (start.w - to.w).abs() < 0.5,
			"it sets off from the tab left at the size of the one selected: {start:?} {from:?}"
		);
		app.ui.update(3000.0);
		let end = app.ui.rect_now(glide).raw();
		assert!((end.x - to.x).abs() < 0.5 && (end.y - to.y).abs() < 0.5, "{end:?} vs {to:?}");
		let stop = |app: &Tern, n: NodeId| {
			app.ui
				.attr(n, "tabindex")
				.and_then(|v| v.text().map(|t| t.to_string()))
		};
		assert_eq!(
			stop(&app, roots[picked]).as_deref(),
			Some("0"),
			"the Tab stop moves with the selection"
		);
		assert_eq!(stop(&app, roots[left]).as_deref(), Some("-1"));
	}

	/// Selecting a tab the strip shows only part of scrolls the strip to it
	/// before the fill sets off, so the view the fill rides in covers the
	/// tab it lands on rather than where the strip showed before the scroll.
	#[test]
	fn a_selection_out_of_view_rides_in_the_scrolled_strip() {
		let mut app = Tern::new(Session::new(Settings::default(), PathBuf::from("/tmp"), true));
		app.ui.set_viewport(640.0, 400.0, 1.0);
		for _ in 0..5 {
			app.session.new_tab();
		}
		for tab in &mut app.session.tabs {
			tab.name = Some("identify the blurred gradient in the screenshot".into());
		}
		app.session.select_tab(0);
		app.render();
		app.ui.update(1000.0);
		follow(&mut app);
		let roots: Vec<NodeId> = buttons(&app).map(|(_, node)| node).collect();
		let last = roots.len() - 1;
		select(&mut app, last);
		app.ui.update(1000.0);
		follow(&mut app);
		app.ui.update(1000.0);
		assert!(app.ui.node(app.tabbar.tabs).scroll.x > 0.0, "the strip scrolled to the tab");
		let glide = app
			.tabbar
			.motion
			.as_ref()
			.and_then(|m| m.glide)
			.expect("a selection glides its fill");
		let layer = app.ui.parent(glide).expect("the fill rides in a layer");
		app.ui.update(3000.0);
		let (view, tab) = (app.ui.rect_now(layer).raw(), app.ui.rect_now(roots[last]).raw());
		assert!(
			view.x <= tab.x + 0.5 && tab.x + tab.w <= view.x + view.w + 0.5,
			"the view covers the tab the fill lands on: {view:?} {tab:?}"
		);
	}

	#[test]
	fn selection_and_reorder_update_the_retained_neighbors() {
		let settings = Settings { layout: Layout::Studio, ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, PathBuf::from("/tmp"), true));
		app.session.new_tab();
		app.session.new_tab();
		app.session.select_tab(0);
		app.render();
		let live: Buttons = buttons(&app).collect();
		let (first, middle, last) = (live[0].1, live[1].1, live[2].1);
		assert!(app.ui.has_class(middle, "post"));

		app.session.select_tab(2);
		sync(&mut app);
		assert!(!app.ui.has_class(middle, "post"), "only its predecessor changed");
		assert!(
			app.ui
				.matches(first, r#"[aria-selected="false"][tabindex="-1"]"#)
		);
		assert!(
			app.ui
				.matches(last, r#"[aria-selected="true"][tabindex="0"]"#)
		);

		app.session.tabs[2].name = Some("notes".into());
		sync(&mut app);
		assert_eq!(active_title(&app).as_deref(), Some("notes"));
		app.session.move_tab(1);
		sync(&mut app);
		assert_eq!(active_root(&app), Some(last));
		assert!(app.ui.has_class(first, "post"));
		for (i, root) in [last, first, middle].into_iter().enumerate() {
			assert_eq!(tabrow::number(&app.ui, root), Some(i));
			assert_eq!(app.ui.text_content(child(&app.ui, root, "tn-num")), (i + 1).to_string());
		}
	}

	/// A travel that turns mid-flight (its tab resized on the way) plans
	/// the fill's tail from where the plan under way had it, not from the
	/// head: head and tail turn together instead of the tail snapping in.
	#[test]
	fn a_retargeted_ride_picks_its_tail_up_where_it_trails() {
		let (mut doc, glide, pill, anim) = riding(Vec::new());
		let travel = |from: Rect, to: Rect, retarget: bool| FlipTravel {
			from,
			to,
			effect: anim,
			flip: tab_flip(),
			retarget,
			deferred: false,
		};
		let (a, b) = (Rect::new(0.0, 0.0, 80.0, 24.0), Rect::new(240.0, 0.0, 80.0, 24.0));
		retrace(&mut doc, glide, pill, travel(a, b, false));
		let first = doc.state::<Ride>(glide).expect("the ride").trail.clone();
		assert_eq!(first.len(), WAYS.0.len());
		assert!(first[0].x.abs() < 1e-6, "a fresh tail sets off with the head");
		assert!((first[first.len() - 1].x - 240.0).abs() < 1e-6);
		doc.update(100.0);
		let at = doc.anim_current_time(anim).unwrap_or(0.0);
		let then = first[((at * SAMPLE_HZ / 1000.0).round() as usize).min(first.len() - 1)];
		let (drawn, moved) = (Rect::new(150.0, 0.0, 80.0, 24.0), Rect::new(260.0, 0.0, 100.0, 24.0));
		retrace(&mut doc, glide, pill, travel(drawn, moved, true));
		let second = doc.state::<Ride>(glide).expect("the ride").trail.clone();
		assert!(
			(second[0].x - then.x).abs() < 1e-6 && (second[0].x - 150.0).abs() > 1.0,
			"the tail turns from where it trailed ({}), not the head (150): {}",
			then.x,
			second[0].x
		);
		let end = second[second.len() - 1];
		assert!((end.x - 260.0).abs() < 1e-6 && (end.w - 100.0).abs() < 1e-6, "{end:?}");
	}

	/// A ride on a bare document: a glide and its body, resting in a small
	/// reach, its [`Ride`] holding `inks`; and the body's animation.
	fn riding(inks: Vec<Ink>) -> (Document, NodeId, NodeId, AnimId) {
		let mut doc = Document::new();
		let body = doc.body();
		let glide = doc.create(stencil_ui::Tag::Span);
		let pill = doc.create(stencil_ui::Tag::Span);
		doc.append(body, glide);
		doc.append(glide, pill);
		let reach = Sides { left: 20.0, top: 20.0, right: 20.0, bottom: 20.0 };
		let t = timing(WAYS.1, TimingFunction::Linear, Fill::Forwards);
		let anim = doc.animate(pill, rest_shape(reach, 80.0, 24.0, 12.0), t);
		doc.set_state(glide, Ride { body: anim, radius: 12.0, reach, trail: Vec::new(), inks });
		(doc, glide, pill, anim)
	}

	/// A retarget to a far tab several times as wide: the body's reach grows
	/// to hold every frame of the new plan (the tail trailing a wide leading
	/// box a long way), and a label the fill now reaches takes ink from the
	/// same travel, where no ink was planned before.
	#[test]
	fn a_much_wider_retarget_grows_the_body_and_inks_what_it_now_reaches() {
		let label = |doc: &mut Document| {
			let n = doc.create(stencil_ui::Tag::Div);
			doc.set_style(n, "position:absolute;left:600px;top:0;width:300px;height:24px");
			let body = doc.body();
			doc.append(body, n);
			n
		};
		let (mut doc, glide, pill, anim) = riding(Vec::new());
		// In document coordinates the label is beyond the entire flight.
		// It is the label's position in the moving strip that the fill covers.
		doc.set_style(doc.body(), "position:absolute;left:480px;top:0;width:900px;height:24px");
		let far = label(&mut doc);
		doc.update(0.0);
		if let Some(ride) = doc.state_mut::<Ride>(glide) {
			ride.inks = vec![Ink { root: far, close: None, end: false, color: None, shown: None }];
		}
		let travel = |from: Rect, to: Rect, retarget: bool| FlipTravel {
			from,
			to,
			effect: anim,
			flip: tab_flip(),
			retarget,
			deferred: false,
		};
		let (a, b) = (Rect::new(0.0, 0.0, 80.0, 24.0), Rect::new(160.0, 0.0, 80.0, 24.0));
		retrace(&mut doc, glide, pill, travel(a, b, false));
		let before = doc.state::<Ride>(glide).expect("the ride").reach;
		doc.update(80.0);
		let (drawn, wide) = (Rect::new(100.0, 0.0, 80.0, 24.0), Rect::new(600.0, 0.0, 300.0, 24.0));
		retrace(&mut doc, glide, pill, travel(drawn, wide, true));
		let ride = doc.state::<Ride>(glide).expect("the ride");
		let reach = ride.reach;
		assert!(
			reach.left > before.left,
			"the tail trails further than the first plan's room: {reach:?}"
		);
		// Every frame of the new plan lies inside the body: the glide's box
		// (the wide tab's size wherever it is drawn) and the reach around it.
		let (from, to) = (drawn.as_drect(), wide.as_drect());
		let step = 1000.0 / SAMPLE_HZ;
		let last = ride.trail.len() - 1;
		for (i, &base) in ride.trail.iter().enumerate() {
			let lead = if i == last {
				1.0
			} else {
				f64::from(tab_flip().progress(i as f64 * step))
			};
			let (head, tail, stretch) =
				bodies(between(from, to, lead), base, (from.w.min(to.w), to.h));
			for (r, _) in outline(head, tail, stretch, 12.0) {
				let (x, y) = (r.x - head.x, r.y - head.y);
				assert!(
					x >= -reach.left
						&& y >= -reach.top
						&& x + r.w <= to.w + reach.right
						&& y + r.h <= to.h + reach.bottom,
					"frame {i}: {r:?} past {reach:?} around the glide at {head:?}"
				);
			}
		}
		let ink = ride.inks[0];
		assert!(ink.color.is_some(), "the label the fill now reaches is inked from the new travel");
	}

	/// The fill is exactly its tab at rest, and on a long way one body: its
	/// beads run from the tail's tip into the head's back, each overlapping
	/// the next and no thinner than the one behind it, so the tail tapers
	/// off without a gap or a pinch.
	#[test]
	fn the_liquid_outline_rests_as_the_tab_and_tapers_unbroken() {
		let tab = DRect::new(0.0, 0.0, 120.0, 26.0);
		for blob in outline(tab, tab, 0.0, 8.0) {
			assert_eq!(blob, (tab, 8.0), "at rest the fill is its tab");
		}
		let (head, tail, stretch) = bodies(DRect::new(500.0, 0.0, 120.0, 26.0), tab, (120.0, 26.0));
		assert!(stretch > 0.99, "a long way stretches the fill fully");
		let blobs = outline(head, tail, stretch, 8.0);
		let beads = &blobs[1..];
		for &[(a, _), (b, _)] in beads.array_windows() {
			assert!(
				(a.center() - b.center()).length() < (a.w + b.w) / 2.0,
				"neighboring beads overlap: {a:?} {b:?}"
			);
			assert!(b.h >= a.h - 1e-9, "the tail thickens toward the head: {a:?} {b:?}");
		}
		let (tip, cap) = (beads[0].0, beads[BEADS - 1].0);
		assert!((tip.x - tail.x).abs() < 1e-6, "the tip ends where the tail does: {tip:?}");
		assert!(tip.h < head.h / 2.0, "a long way shrinks the tip: {tip:?}");
		assert!(
			cap.x >= head.x - 1e-6 && cap.right() <= head.right() + 1e-6 && cap.h >= head.h - 1e-6,
			"the last bead fills the head's back cap: {cap:?} {head:?}"
		);
	}

	/// A right click on another tab opens that tab's menu and leaves the
	/// open tab open, as a browser's tab strip does.
	#[test]
	fn a_right_click_on_another_tab_keeps_the_open_tab() {
		let mut app = Tern::new(Session::new(Settings::default(), PathBuf::from("/tmp"), true));
		app.ui.set_viewport(1024.0, 600.0, 1.0);
		app.session.new_tab();
		app.render();
		app.ui.update(1000.0);
		let active = app.session.nav.active;
		let other = app.session.tabs[1 - active].id;
		let node = tab_nodes(&app)
			.into_iter()
			.find_map(|(id, n)| (id == other).then_some(n))
			.expect("the other tab's button");
		let c = app.ui.rect(node).raw().center();
		let (pointer, mods) = (Pointer::MOUSE, Modifiers::default());
		let button = PointerButton::Secondary;
		app.ui.handle_input(InputEvent::PointerDown {
			x: c.x,
			y: c.y,
			button,
			clicks: 1,
			pointer,
			mods,
		});
		app.drain_deferred();
		app.ui
			.handle_input(InputEvent::PointerUp { x: c.x, y: c.y, button, pointer, mods });
		app.drain_deferred();
		app.render();
		assert_eq!(app.session.nav.active, active, "the open tab stays open");
	}

	/// Double-clicking a tab in the strip opens the inline rename popover.
	#[test]
	fn double_clicking_a_tab_opens_rename_popover() {
		let mut app = Tern::new(Session::new(Settings::default(), PathBuf::from("/tmp"), true));
		app.ui.set_viewport(1024.0, 600.0, 1.0);
		app.render();
		app.ui.update(1000.0);
		let id = app.session.tabs[0].id;
		let node = tab_nodes(&app)
			.into_iter()
			.find_map(|(t, n)| (t == id).then_some(n))
			.expect("tab button");
		let c = app.ui.rect(node).raw().center();
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		for clicks in [1, 2] {
			app.ui.handle_input(InputEvent::PointerDown {
				x: c.x,
				y: c.y,
				button,
				clicks,
				pointer,
				mods,
			});
			app.drain_deferred();
			app.ui
				.handle_input(InputEvent::PointerUp { x: c.x, y: c.y, button, pointer, mods });
			app.drain_deferred();
			app.render();
		}
		assert!(menus::editing(&app), "double click opens the rename field");
	}

	/// A wheel scrolls tabs that overflow with its vertical travel, but a
	/// diagonal swipe goes the way its horizontal travel does.
	#[test]
	fn a_wheel_scrolls_overflowing_tabs_the_way_it_goes_sideways() {
		let mut app = Tern::new(Session::new(Settings::default(), PathBuf::from("/tmp"), true));
		app.ui.set_viewport(700.0, 600.0, 1.0);
		for _ in 0..30 {
			app.session.new_tab();
		}
		app.render();
		let mut now = 1000.0;
		app.ui.update(now);
		let tabs = app.tabbar.tabs;
		assert!(app.ui.user_scrollable(tabs)[0], "the tabs overflow");
		let c = app.ui.rect(tabs).raw().center();
		let mut wheel = |dx, dy, precise| {
			let phase = if precise {
				ScrollPhase::Began
			} else {
				ScrollPhase::None
			};
			app.ui.handle_input(InputEvent::Wheel {
				x: c.x,
				y: c.y,
				dx,
				dy,
				precise,
				phase,
				momentum: ScrollPhase::None,
				mods: Modifiers::default(),
			});
			for _ in 0..40 {
				now += 16.0;
				app.ui.update(now);
			}
			app.ui.node(tabs).scroll.x
		};
		wheel(-1e5, 0.0, true);
		let mut at = wheel(300.0, 0.0, true);
		for precise in [false, true] {
			for (dx, dy, by) in [
				(40.0, 0.0, 40.0),
				(0.0, 40.0, 40.0),
				(0.0, -40.0, -40.0),
				(40.0, -40.0, 40.0),
				(-40.0, 60.0, -40.0),
				(40.0, 40.0, 40.0),
			] {
				let to = wheel(dx, dy, precise);
				assert!((to - at - by).abs() < 1.0, "({dx}, {dy}), precise {precise}: {at} to {to}");
				at = to;
			}
		}
	}
}
