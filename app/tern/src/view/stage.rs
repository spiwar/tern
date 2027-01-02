//! The panel: the active tab's panes, laid out by its split tree.
//!
//! Every pane of every tab keeps one mounted `.tn-pane` (a header shown
//! once a tab has several panes, a `stencil_termview::Grid`, a progress
//! bar and the exit/error card), so switching tabs never rebuilds a grid;
//! panes outside the active tab are hidden. Each `.tn-pane` paints into its
//! own retained fragment (`Document::set_retention`): a frame re-records only
//! the panes something changed in. Panes sit at percentages of the
//! stage, so the panel's resizes need no layout pass here; dividers are
//! 7 px grips over the split lines, dragged to change a split's ratio
//! (double-click: back to even). A drag takes the ratio once per frame
//! ([`tick`]), where the pointer last was: the panes it resizes lay out at
//! one width per frame, however many moves arrived since the last.
//! Unfocused panes are veiled, and a headerless split marks its focused
//! pane with a line along the top; the zoomed pane fills the stage. With no
//! tab open the stage shows the empty state.
//!
//! **Motion.** When the active tab's arrangement changes (a split, a closed
//! pane, a moved or swapped pane, zoom, evening out; not a divider drag,
//! which follows the pointer) every pane moves from where it shows to its
//! new place on a critically damped spring ([`pane_glide`], no overshoot)
//! that is all but there by [`SPLIT_MS`] for a split or a close (the new
//! pane slides in from the split's edge while its neighbor gives way),
//! [`MOVE_MS`] for a move, swap or drop, and [`ZOOM_MS`] for zoom (the
//! siblings pushed off the edges, clipped, never scaled). Moving panes and
//! growing shells are laid out at their destination and uncovered by
//! [`stencil_kit::motion::glide`]. Shrinking panes and resizing full-screen
//! terminals animate their layout boxes ([`travel`]). A shrinking shell
//! reflows on landing; a full-screen program takes each visible size so it
//! can redraw within the pane.
//! Every sampled spring ends within half a pixel of rest, so the landing
//! frame changes nothing. A new pane rides in pinned to its moving edge; a
//! closed pane's last frame slides out toward the edge its neighbor takes
//! over. The dividers travel with the panes after them.
//! The pane the user moved, the one that crosses others, rides above them
//! with the lift shadow on an opaque face (`.flying`), so no text ever
//! crosses text; every other pane keeps an edge with its neighbors' and
//! stays glass. A change during a motion retargets it: every
//! pane glides on from where it shows, at the speed it had. When the Files
//! pane shows, the panes give it room as to a split's new pane; when it
//! hides, they grow into its room as into a closed neighbor's, and the pane
//! rides their edge either way ([`resize_from`], [`glide_spring`]).
//!
//! **Switching tabs.** When a press selects another tab, the stage keeps
//! showing the tab it showed for [`LAG_MS`] ([`Lag`]), so the tab strip's
//! fill is on its way before the frame that shows the new tab's panes, which
//! can take a while; the fill holds still over that frame and runs on after.
//! A click or a key shows the new tab at once: a whole page never slides
//! for a press. A swipe in Tiles (unless Settings › Appearance › Slide
//! between tabs is off) hands its release to an endless carousel
//! ([`Slide`], [`carry`]): the tab leaving slides on out from where the
//! fingers left it as the new one comes in from the other side, a stage
//! width behind it. The way follows the step the swipe took ([`head`];
//! wrapping, past the last tab the first comes in from the right). A swipe
//! during a slide picks up where its tab stood, at the speed it had. The
//! tab leaving keeps its look and its last frame.
//! A tab on the carousel is the stage and the Files pane's room beside it:
//! the pane slides out with the tab leaving and back into its room once
//! the carousel settles ([`super::files::depart`]).
//!
//! **Warming up.** A pane the stage never laid out since it mounted (the
//! tabs the session daemon kept across a restart) would mount and measure
//! its whole transcript in the frame that first shows it. While the window
//! rests, the stage lays such panes out out of sight one at a time, nearest
//! the shown tab first, at their place in their tab, and fits them there
//! without telling their programs ([`Warming`]): the first switch to their
//! tab then costs what a return does. A tab shown before its panes warmed
//! up holds no frame either: their transcripts fill in a few blocks a frame,
//! unseen, then fade in ([`tern_surface::View::pace`]), as do those whose
//! output moved their window off everything it held while out of sight
//! ([`tern_surface::View::returned`]). The phone client warms nothing up
//! ([`cold`]): a chat first shown there opens on what is in view, at once
//! ([`tern_surface::View::open_cold`]).

use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use stencil_kit::{
	DotState, Empty, Kbds, StatusDot,
	browser::Browser,
	font::quoted_families,
	motion::{Glide, Keyframe, Pin, SAMPLE_HZ, fling::SpringParams, glide, presented, timing},
};
use stencil_math::{Size, Vec2};
use stencil_term::{ProgressState, Terminal};
use stencil_termview::{Cell, Grid, GridHandle, GridMenu, Options};
use stencil_ui::{
	Document, Event, EventKind, InlineStyle, NodeId, RetainedComponent, Retention, Tag, TimerId,
	anim::{AnimId, Fill},
	css::{InsetRect, Length, Property, TimingFunction, Transform},
	gfx,
	retention::{Recording, Styling},
	ui,
};
use stencil_webview::WebEvent;
use tern_icons::Icon;
use tern_plugins::replica::slots::{Slot, register, resolve};

use super::{
	Tern,
	commands::Command,
	find, menus, palette,
	reactive::{self, Change, Phase, Reaction},
	surface::Sizing,
};
use crate::{
	gitinfo::Summary,
	layout::{Axis, Divider, Floor, Node, Rect},
	profile::{self, FontStyle},
	session::{Pane, Session, Tab, place::Place},
	settings::{Ripples, Settings},
};

pub(in crate::view) const STAGE_HOST: &str = "tn-stage";
pub(super) const STAGE: stencil_ui::Sheet =
	stencil_ui::sheet!("../../styles/stage.css", effects, filter = "monochrome", filter = "drain");

impl Reaction for Stage {
	type Props = ();

	const PHASE: Phase = Phase::Stage;
	const SCREENS: bool = true;
	const SHEET: Option<(&'static str, &'static stencil_ui::Sheet)> = Some((STAGE_HOST, &STAGE));
	const SKINS: &'static [stencil_ui::Sheet] = &[
		super::place::PLACE,
		super::sessions::SESSIONS,
		super::hosts::HOSTS,
		super::attention::ATTENTION,
	];

	fn react(app: &mut Tern, _: NodeId, _: &(), change: Change) {
		sync(app, change);
	}
}

pub(in crate::view) fn install(app: &mut Tern) {
	reactive::install::<Stage>(&mut app.ui, app.stage.root(), ());
}

/// How long a bell marks a pane (ms): its terminal's ripple (stage.css
/// `tnRipBell`), the shorter edge flash inside it.
const BELL_MS: f64 = 1100.0;
/// A bell's edge flash alone (`tnBell`, stage.css), in ms.
const FLASH_MS: f64 = 500.0;

/// How long files dropped onto a terminal ripple it (ms, stage.css
/// `tnRipDrop`).
const DROP_MS: f64 = 700.0;

/// How long an agent's finished turn lights its pane's edge (ms, stage.css
/// `tnDone`): the ring closing, holding and breathing out ([`finish`]).
const FINISH_MS: f64 = 1500.0;

/// How long the focus stripe takes to pass from one pane to another (ms;
/// the `tnFocus*` animations in stage.css run as long).
const HANDOFF_MS: f64 = 260.0;
/// The classes of a focus handoff ([`hand_off_focus`]).
const HANDOFF: [&str; 4] = ["was", "go-l", "go-r", "go-c"];

/// How long a split or a closed pane takes to settle (ms).
pub const SPLIT_MS: f64 = 180.0;
/// How long moved, swapped or dropped panes take to reach their new slots
/// (ms).
pub const MOVE_MS: f64 = 250.0;
/// How long zooming a pane in or out takes (ms).
pub const ZOOM_MS: f64 = 310.0;
/// `ωt` by which a critically damped spring has covered 97 % of its way
/// from rest: `(1 + u)·e^(−u) = 0.03`.
const DONE_AT: f64 = 5.35;

/// The spring a rearrangement taking `ms` rides ([`SPLIT_MS`], [`MOVE_MS`],
/// [`ZOOM_MS`]): critically damped (no overshoot), its response such that
/// it has covered 97 % of the way by `ms`; its last sub-pixel tail runs on
/// unseen. Retargeted from where things show, at their speed.
fn pane_glide(ms: f64) -> Glide {
	Glide::new(std::f64::consts::TAU * ms / 1000.0 / DONE_AT, 0.0)
}

/// The spring the tab carousel slides on: a heavy object's smooth spring
/// (response .42 s, no bounce).
fn slide_spring() -> SpringParams {
	Glide::heavy().spring
}

/// A pane whose box itself travels ([`travel`]): the box lays out anew
/// every frame, with full-screen grids fitted to it. Its rectangle in stage
/// fractions is `to` plus the spring's offsets in x, y, width and height.
#[derive(Clone, Copy, Debug)]
struct Travel {
	/// The animation moving its box.
	anim:   AnimId,
	/// Where it lands.
	to:     Rect,
	/// Its offset from `to` as it set off (x, y, w, h).
	x0:     [f64; 4],
	/// And how fast that changed (per second).
	v0:     [f64; 4],
	/// When it set off (document ms).
	start:  f64,
	/// The spring.
	spring: SpringParams,
}

impl Travel {
	/// Where it shows at `now` and how fast each of x, y, w, h changes
	/// (fractions per second).
	fn at(&self, now: f64) -> (Rect, [f64; 4]) {
		let t = ((now - self.start) / 1000.0).max(0.0);
		let to = [self.to.x, self.to.y, self.to.w, self.to.h].map(f64::from);
		let (mut x, mut v) = ([0.0; 4], [0.0; 4]);
		for i in 0..4 {
			let (dx, dv) = self.spring.eval(self.x0[i], self.v0[i], t);
			x[i] = to[i] + dx;
			v[i] = dv;
		}
		#[expect(clippy::cast_possible_truncation, reason = "fractions of the stage")]
		(Rect::new(x[0] as f32, x[1] as f32, x[2] as f32, x[3] as f32), v)
	}
}

/// How long the stage keeps showing the tab it showed once the tab strip's
/// fill sets off toward another (ms, [`Lag`]): two 120 Hz frames, enough for
/// the fill to be visibly on its way, short enough that a click shows its
/// tab about as soon as a key does.
const LAG_MS: f64 = 16.0;

/// How long the stage rests after a warm-up before the next (ms,
/// [`Warming`]): the window takes input and draws between them.
const WARM_GAP_MS: f64 = 100.0;

/// How long (ms) a sleeping pane, or any on a phone, keeps its terminal and
/// views after it left sight ([`let_go`]): coming back to its tab sooner
/// shows them as they were, where rebuilding a long transcript holds up a
/// frame.
const LINGER_MS: f64 = 30_000.0;
/// The most frames a warm-up takes ([`Warming`]): its views fill their
/// windows a few blocks a frame ([`tern_surface::View::pace`]); views
/// still settling after them finish when the pane shows.
const WARM_TRIES: u8 = 60;

/// Background panes sample content and motion on the same document grid.
const BACKGROUND_HZ: u16 = 30;
/// How long a pane that lost the keys or the pointer keeps full rate (ms):
/// the motion leaving starts, its composer folding
/// ([`tern_surface::view::FOLD_MS`]) and its focus light draining
/// ([`HANDOFF_MS`]), plays out before [`BACKGROUND_HZ`] caps it. The slack
/// covers the composer bar's glide, which starts once the folded row is laid
/// out.
const SETTLE_MS: f64 = tern_surface::view::FOLD_MS.max(HANDOFF_MS) + 50.0;
static FOCUS_PACE: std::sync::LazyLock<bool> =
	std::sync::LazyLock::new(|| std::env::var_os("TERN_FOCUS_PACE").is_none_or(|v| v != "0"));

/// Slack when comparing pane edges (fractions of the stage).
const EDGE_EPS: f32 = 0.001;

/// Columns every split pane keeps at least ([`floor`]).
const MIN_COLS: f32 = 12.0;
/// Rows every split pane keeps at least below its header ([`floor`]).
const MIN_ROWS: f32 = 3.0;
/// The most padding above and below a lost host's text (px), so a row of it
/// fits under the card in a pane of [`MIN_ROWS`].
const KEPT_PAD_Y: f32 = 2.0;

/// What the stage laid out last: the tab and its panes' and dividers'
/// places (fractions of the stage).
#[derive(Clone, Debug, Default, PartialEq)]
struct Laid {
	/// The tab.
	tab:      u64,
	/// Its focused pane fills it.
	zoomed:   bool,
	/// Its visible panes' rectangles.
	panes:    Vec<(u64, Rect)>,
	/// Its dividers: split, axis, position.
	dividers: Vec<(u64, Axis, f32)>,
}

/// A rearrangement under way.
#[derive(Debug, Default)]
struct Motion {
	/// Panes leaving the arrangement (a zooming pane's siblings), laid out
	/// at their old place until it ends.
	held:    Vec<(u64, Rect)>,
	/// The panes', ghosts' and dividers' animations.
	anims:   Vec<AnimId>,
	/// Closed panes' last frames, sliding out.
	ghosts:  Vec<NodeId>,
	/// The panes gliding (a change under way retargets them).
	moving:  Vec<u64>,
	/// The pane roots riding lifted (`.flying`) until it lands: the one
	/// moved, and one a motion it retargeted still carries.
	lifted:  Vec<NodeId>,
	/// Panes shown as a moving rectangle, by id: their glide.
	glides:  HashMap<u64, AnimId>,
	/// Panes whose box itself travels, by id.
	travels: HashMap<u64, Travel>,
	/// The end.
	timer:   Option<TimerId>,
	/// A tab switch sliding: `held` are the tab leaving.
	slide:   Option<Slide>,
	/// The sheets and tiles of the tab leaving on a slide, which stay
	/// where its Workplane last put them.
	cards:   Vec<u64>,
}

/// A tab switch on the carousel (Tiles, [`slide_way`]): the tab leaving
/// travels from `from` to `to` (px off its place along the stage, `to` a
/// tab away: the stage's width and the Files pane's room) as the new one
/// comes in beside it, a tab behind, to its place, both on
/// [`slide_spring`] from velocity `v`. The tab leaving stays laid out
/// (`Motion::held`) as it last showed: its classes, its grids' last
/// frames, the Files pane.
#[derive(Clone, Copy, Debug)]
struct Slide {
	/// When it began (document ms).
	start: f64,
	/// Where the tab leaving began (px off its place).
	from:  f32,
	/// Where it ends.
	to:    f32,
	/// How fast the tabs set off (px/s).
	v:     f64,
}

impl Slide {
	/// Where the tab coming in stands at `now` (px off its place) and how
	/// fast it moves (px/s): what a switch during the slide picks up.
	fn at(self, now: f64) -> (f32, f64) {
		let t = ((now - self.start) / 1000.0).max(0.0);
		let (x, v) = slide_spring().eval(f64::from(self.from - self.to), self.v, t);
		#[expect(clippy::cast_possible_truncation, reason = "px")]
		(x as f32, v)
	}
}

/// What the next tab switch's cause knows about its slide that the tabs'
/// order does not ([`head`], [`carry`]); every [`sync`] takes it.
#[derive(Clone, Copy, Debug, Default)]
struct Heading {
	/// The switch steps through the tabs this way, wrapping (1: the next).
	step: Option<isize>,
	/// Where the tab leaving stands (px off its place).
	from: Option<f32>,
}

/// A tab switch the stage lags behind the tab strip ([`lag`]): it shows
/// `tab` until `due`, then the session's tab ([`catch_up`]).
///
/// Showing a tab restyles, lays out and fits its panes on the UI thread (a
/// long transcript windowed again, a scrollback reflowing to a size it
/// missed while hidden). Done in the switch's own frame, that work held the
/// window on its last frame before anything answered; lagging, the fill
/// already moves.
#[derive(Debug)]
struct Lag {
	/// The tab still shown.
	tab: u64,
	/// When the session's tab shows (document ms).
	due: f64,
}

/// A pane the stage has not laid out since it mounted (one of a tab the
/// session daemon kept across a restart, not shown since), laid out out of
/// sight at its place in its tab ([`sync`], `.off.still`) and fitted there
/// without resizing its program or telling it anything ([`fit_warm`]): the
/// first switch to its tab then costs what a return does, rather than
/// mounting and measuring a whole transcript in the frame that shows it.
/// One pane at a time warms up while the window rests ([`resting`]),
/// [`WARM_GAP_MS`] apart, nearest the shown tab first ([`cold`]).
#[derive(Clone, Copy, Debug)]
struct Warming {
	/// The pane.
	pane:  u64,
	/// Frames it took ([`WARM_TRIES`]).
	tries: u8,
	/// Multiple layout rounds in one frame share one mount budget.
	frame: Option<u64>,
}

/// What a tab's panes wear wherever they lay out: on the stage, or out of
/// sight while one warms up ([`Warming`]).
struct Look {
	/// The tab's focused pane.
	focus:       Option<u64>,
	/// The pane its program's composer shows as typed in ([`typed_in`]).
	typed:       Option<u64>,
	/// The tab lays out several panes.
	multi:       bool,
	/// The tab holds one pane: its pill names it, so the header drops the
	/// title.
	lone:        bool,
	/// A focused `PiP` veils the tree under it, split or not.
	pip_focused: bool,
	/// The focused pane fills the tab.
	zoomed:      bool,
	/// Tree panes wear their headers (Preferences › Panes).
	headed:      bool,
}

impl Look {
	/// The look of `tab`'s panes (none: the empty stage).
	fn of(app: &Tern, tab: Option<&Tab>) -> Self {
		let focus = tab.map(|t| t.focus);
		let multi = tab.is_some_and(|t| t.laid().len() > 1);
		Self {
			focus,
			typed: typed_in(app, focus),
			multi,
			lone: tab.is_some_and(|t| t.root.leaves().len() == 1),
			pip_focused: tab.is_some_and(|t| t.pip(t.focus).is_some()),
			zoomed: tab.is_some_and(|t| t.zoomed),
			headed: app.session.settings.pane_headers.shows(multi),
		}
	}
}

/// Panes with their [`Path`]s.
type Paths = Vec<(u64, Path)>;

/// How one pane moves: from which rectangle to which (fractions of the
/// stage). A glide crops and translates the box at `layout`, keeping content
/// to the `pin` edges; a travel animates the layout box itself.
#[derive(Clone, Copy, Debug)]
struct Path {
	/// Where it starts (where it shows, once a motion under way moves it).
	from:   Rect,
	/// Where it ends.
	to:     Rect,
	/// Where the box is laid out meanwhile.
	layout: Rect,
	/// The edges its content keeps to.
	pin:    (Pin, Pin),
	/// A pane that stays on the stage ([`Path::kept`]): it follows a `from`
	/// taken from where it shows ([`present`]), and can travel its layout
	/// box when its size changes ([`Path::travels_box`]).
	fit:    bool,
	/// How fast it moved as it set off (x, y, w, h, fractions per second):
	/// a motion under way's speed.
	v:      [f64; 4],
}

impl Path {
	/// A pane laid out at `layout` shown from `from` to `to`, content kept
	/// to the `pin` edges: a new pane riding in, a closed one sliding out, a
	/// zoomed pane's sibling pushed off an edge.
	const fn reveal(from: Rect, to: Rect, layout: Rect, pin: (Pin, Pin)) -> Self {
		Self { from, to, layout, pin, fit: false, v: [0.0; 4] }
	}

	/// A pane already on the stage going from `from` to `to`, its content
	/// riding its moving top-left corner (terminal text is anchored there).
	/// Resizing full-screen terminals and shrinking panes animate their
	/// boxes; the rest glide at their destination size.
	const fn kept(from: Rect, to: Rect) -> Self {
		Self { from, to, layout: to, pin: (Pin::Start, Pin::Start), fit: true, v: [0.0; 4] }
	}

	/// Shrinking panes travel their boxes instead of clipping to the
	/// destination. A growing full-screen terminal does too: its program
	/// can draw at the far edge, outside a glide's clip.
	fn travels_box(&self, full_screen: impl FnOnce() -> bool) -> bool {
		if !self.fit {
			return false;
		}
		let dw = self.to.w - self.from.w;
		let dh = self.to.h - self.from.h;
		dw < -EDGE_EPS || dh < -EDGE_EPS || ((dw > EDGE_EPS || dh > EDGE_EPS) && full_screen())
	}
}

/// Inputs to the pane header template.
#[derive(Default)]
struct Head<'a> {
	/// Program title or label.
	title:  String,
	/// Working directory as its place names it ([`Place::label`]), a
	/// browser block's site.
	cwd:    &'a str,
	/// The directory's whole path ([`Place::path`]): the tooltip.
	path:   &'a str,
	/// Grid size.
	size:   (u16, u16),
	/// It is [busy](crate::session::Pane::busy).
	busy:   bool,
	/// The last command's failing status.
	failed: Option<i32>,
	/// The pane is zoomed.
	zoomed: bool,
	/// It floats (a PiP): whether it is expanded.
	float:  Option<bool>,
	/// Its tab has no other pane: the header shows no title.
	lone:   bool,
	/// It is an agent block.
	agent:  bool,
	/// Its directory's git summary (none outside a checkout).
	git:    Option<Summary>,
	/// A file block's state.
	file:   Option<FileHead>,
}

/// What a file block's header shows beyond a shell's.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileHead {
	/// Unsaved edits (the dot after the name).
	dirty:   bool,
	/// A preview block (the name in italics).
	preview: bool,
	/// A save is running (the dot turns into a ring).
	saving:  bool,
	/// The file's type icon (the header glyph; follows the shown file).
	icon:    tern_icons::Icon,
}

/// What a remote program pane waits on from its host, shown over its body
/// (`.tn-wait`) until it comes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Wait {
	/// The host's name.
	host:   String,
	/// Its screen has not come yet: placeholder lines stand in for it.
	screen: bool,
	/// The host stopped answering: what the pane shows may be behind.
	link:   bool,
}

/// The header status slot's content ([`sync_head`]): the running dot, a
/// failed exit, or nothing, next to the agent kind chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HStatus {
	/// Nothing beside it.
	None,
	/// The running dot.
	Busy,
	/// The last command's exit code.
	Failed(i32),
}

/// A pane's presentation gate, not a terminal parse budget. The terminal
/// keeps consuming every update; a deferred draw reads its latest state.
#[derive(Default)]
struct PanePace {
	capped:       bool,
	/// Shown with the keys or the pointer at the last [`Self::set`].
	engaged:      bool,
	/// Document time the pane may be capped from: [`SETTLE_MS`] after it
	/// last lost the keys or the pointer.
	settle:       f64,
	/// Document time and app tick of the last content batch.
	sample:       Option<(f64, u64)>,
	/// A `stage::sync` ran before this frame's `stage::tick` (e.g. during
	/// input): this frame's `stage::tick` joins that same batch.
	pending_tick: bool,
	/// Writes from `sync`/`tick` or an unfinished fit still need `stage::fit`
	/// to settle the pane's layout before returning to the background rate.
	unsettled:    bool,
	/// Whether [`Self::plan_fit`] admitted this pane for the current fit pass.
	fit_now:      bool,
	deferred:     bool,
	armed:        bool,
	layout:       Option<u64>,
}

impl PanePace {
	/// A late batch still belongs to its original slot. Counting a full
	/// interval from its delivery would miss the next motion tick.
	fn next_batch(last: f64) -> f64 {
		stencil_ui::anim::grid_after(last, f64::from(BACKGROUND_HZ))
	}

	fn set(&mut self, ui: &mut Document, root: NodeId, visible: bool, focused: bool) {
		let idle = visible && !focused && ui.hovered_within(root).is_none();
		if idle && self.engaged {
			self.settle = ui.now + SETTLE_MS;
		}
		self.engaged = visible && !idle;
		let capped = idle && ui.now >= self.settle;
		if self.capped != capped {
			ui.set_motion_cap(root, capped.then_some(BACKGROUND_HZ));
			self.capped = capped;
			self.armed = false;
			// A newly capped pane may already have a grid deadline before
			// its first background sample. Keep the hand-off from losing it.
			if capped
				&& self
					.sample
					.is_some_and(|(last, _)| ui.now < Self::next_batch(last))
			{
				self.wake(ui);
			}
		}
		if !visible {
			// A pane that returns to sight always draws its current state.
			*self = Self::default();
		}
	}

	fn sample(&mut self, now: f64, tick: u64, in_tick: bool) -> bool {
		if let Some((last, batch)) = self.sample {
			// Render, tick and fit can share a batch, not a later tick
			// running while the document clock is frozen.
			if (now, tick) == (last, batch) {
				self.unsettled = true;
				return true;
			}
			// A `stage::sync` ran before this frame's `stage::tick` (e.g.
			// during input, before `begin_tick` bumped `ticks`): let this
			// frame's tick join that same batch instead of locking it out for
			// a full background interval.
			if in_tick && self.pending_tick {
				self.pending_tick = false;
				self.sample = Some((now, tick));
				self.unsettled = true;
				self.armed = false;
				return true;
			}
			if self.capped && now >= last && now < Self::next_batch(last) {
				return false;
			}
		}
		self.sample = Some((now, tick));
		self.pending_tick = !in_tick;
		self.unsettled = true;
		self.armed = false;
		true
	}

	fn wake(&mut self, ui: &mut Document) {
		if !self.armed
			&& let Some((last, _)) = self.sample
		{
			self.armed = true;
			ui.wake_at(Self::next_batch(last));
		}
	}

	fn follow(&mut self, ui: &mut Document, more: bool) -> bool {
		if !self.capped {
			return more;
		}
		// Grids and surface views also request discrete wakes of their own.
		// Don't lose a deadline that will be delivered between two samples.
		if !self.armed
			&& (more
				|| self.sample.is_some_and(|(last, _)| {
					ui.app_wake()
						.is_some_and(|due| due < Self::next_batch(last))
				})) {
			self.wake(ui);
		}
		false
	}

	fn plan_fit(&mut self, ui: &Document, root: NodeId, laid_out: impl FnOnce() -> bool) -> bool {
		// Any layout change inside the pane (outer resize, divider drag, line
		// wrap, block expand/collapse, dock fold, virtualized item measurement)
		// or unfinished fit must run `stage::fit` in this very frame so the
		// grid keeps the reading position pinned instead of zig-zagging on a
		// later background sample. Do not overwrite `self.sample`: background
		// output/tick sampling keeps its own 30 Hz cadence without starving.
		let layout = ui.layout_revision(root);
		let fit = !self.capped || self.unsettled || self.layout != Some(layout) || !laid_out();
		self.fit_now = fit;
		fit
	}

	fn take_fit(&mut self) -> bool {
		std::mem::take(&mut self.fit_now)
	}

	fn after_fit(&mut self, ui: &Document, root: NodeId, settled: bool) {
		self.pending_tick = false;
		self.layout = Some(ui.layout_revision(root));
		self.unsettled = !settled;
	}
}

/// Shared terminal presentation settings for ordinary draws and catch-up.
#[derive(Clone, Copy)]
struct GridStyle {
	options:     Options,
	font:        u16,
	touch:       bool,
	tmux_status: bool,
}

impl GridStyle {
	fn of(settings: &Settings, touch: bool) -> Self {
		Self {
			options: Options {
				padding: Vec2::from(settings.padding()),
				cell_width: settings.adjust_cell_width,
				cell_height: settings.adjust_cell_height,
				smooth_scroll: settings.smooth_scroll,
				option_as_alt: settings.option_as_alt.alt(),
				keyboard: settings.keyboard(),
				ime: settings.terminal_ime,
				cursor: settings.cursor.style(settings.cursor.terminals),
				composer: settings.cursor.style(settings.cursor.composer),
				autocorrect: settings.chat_autocorrect,
				pointer: settings.pointer_shape.pointer(),
				scrollbar: settings.scrollbar.scrollbar(),
				right_click: settings.right_click.right_click(),
				bidi: settings.terminal_bidi.bidi(),
				command_blocks: settings.command_blocks,
				..profile::GRID
			},
			font: settings.font_size,
			touch,
			tmux_status: settings.tmux_status,
		}
	}
}

/// Cached derived [`super::surface::PaneCx`] metadata for a [`PaneView`],
/// refreshed only when the session or the pane's terminal screen advances.
#[derive(Default)]
struct PaneMeta {
	/// `(session.version, screen_version, has_live_term)` of the cached
	/// snapshot.
	key:         Option<(u64, Option<u64>, bool)>,
	dir:         std::path::PathBuf,
	place:       crate::session::place::Place,
	tags:        crate::session::ChatTags,
	checkout:    bool,
	run_code:    bool,
	attach:      bool,
	label:       String,
	glyph_len:   usize,
	title_start: usize,
	state:       Option<tern_surface::CaptionState>,
}

impl PaneMeta {
	/// Refreshes cached metadata if the session or pane screen version moved;
	/// returns `false` only when the pane no longer exists in `session`.
	fn refresh(&mut self, session: &Session, id: u64) -> bool {
		let Some(pane) = session.pane(id) else {
			return false;
		};
		let screen = pane
			.term
			.as_ref()
			.or(pane.ended.as_ref())
			.map(|t| t.screen().version());
		let key = (session.version, screen, pane.term.is_some());
		if self.key == Some(key) {
			// `Session::seen` / `Session::mark_read` clear `alert` and set
			// `failure_seen` without advancing `session.version` or the screen,
			// so keep caption state live on cache hits.
			self.state = super::surface::caption(pane, &self.label).state;
			return true;
		}
		pane.dir.path.clone_into(&mut self.dir);
		self.place = session.place(pane);
		self.tags = session.chat_tags(id);
		self.checkout = session.shows_checkout(id);
		self.run_code = super::runs::here(session, id);
		self.attach = super::surface::attaches(pane);
		self.label = pane.label();
		let caption = super::surface::caption(pane, &self.label);
		self.glyph_len = caption.glyph.len();
		self.title_start = self.label.len() - caption.title.len();
		self.state = caption.state;
		self.key = Some(key);
		true
	}

	/// Borrows the cached metadata as a [`super::surface::PaneCx`], taking
	/// ownership of `dir` temporarily (caller restores `meta.dir = me.dir`).
	fn pane_cx(
		&self,
		id: u64,
		focused: bool,
		dir: std::path::PathBuf,
	) -> super::surface::PaneCx<'_> {
		super::surface::PaneCx {
			id,
			dir,
			focused,
			caption: tern_surface::Caption {
				title: &self.label[self.title_start..],
				glyph: &self.label[..self.glyph_len],
				state: self.state,
			},
			place: Some(&self.place),
			run_code: self.run_code,
			attach: self.attach,
			profile: &self.tags.profile,
			pull: self.tags.pull.as_ref(),
			git: self.tags.git.as_ref(),
			checkout: self.checkout,
		}
	}
}

/// One mounted pane.
struct PaneView {
	/// Pane id.
	id:        u64,
	/// `.tn-pane`.
	root:      NodeId,
	/// The floating control while its output is recorded ([`super::record`]).
	rec:       super::record::Pill,
	/// `.tn-body`, which a ripple distorts.
	inner:     NodeId,
	/// A terminal's broadcast input mark (`.tn-bcast`), shown while typing
	/// in the focused terminal reaches it ([`super::broadcast`]).
	bcast:     Option<NodeId>,
	/// What shows its body.
	body:      BodyView,
	/// Views of its program's surfaces.
	surfaces:  super::surface::Views,
	/// Cached derived [`super::surface::PaneCx`] metadata across sync/tick/fit.
	meta:      PaneMeta,
	/// A developer crash cover when no live screen surface fills the pane.
	crash:     Option<Crash>,
	/// Bells already flashed.
	bells:     u32,
	/// Agent turns already marked ([`finish`]).
	turns:     u32,
	/// The theme of its omp profile laid over its body ([`sync_profiles`]);
	/// `None`: the window's.
	profile:   Option<crate::themes::Variant>,
	/// What it draws over its grid for a tmux client in it.
	tmux:      super::tmux::Layer,
	/// Laid out at its place in its tab since it mounted: shown, or warmed
	/// up out of sight ([`Warming`]).
	warm:      bool,
	/// Laid out by the last [`sync`]: shown, or warming up out of sight. A
	/// pane not placed lets go of its views when memory runs short
	/// ([`shed`]).
	placed:    bool,
	/// When (document ms) it lets go of its terminal and views, for a pane
	/// out of sight that can ([`LINGER_MS`], [`PaneView::can_let_go`]).
	lets_go:   Option<f64>,
	/// Coalesces writes to the grid and the program's surface views.
	pace:      PanePace,
	/// Its failed wake ([`crate::session::Pane::wake_error`]) was toasted:
	/// the next one toasts once this one cleared.
	wake_told: bool,
	/// Its program's sleep, worn drained to grey ([`super::asleep`]).
	asleep:    super::asleep::Asleep,
}

impl PaneView {
	/// Whether, out of sight, it holds a terminal or views its daemon brings
	/// back as it shows: a sleeping pane's, or on a phone any pane's that
	/// nothing else reads ([`Session::can_outline`]).
	fn can_let_go(&self, session: &Session) -> bool {
		let Some(pane) = session.pane(self.id) else {
			return false;
		};
		if pane.hibernated {
			return pane.term.is_some() || !self.surfaces.is_empty();
		}
		if self.surfaces.holds_input() {
			return false;
		}
		session.can_outline(self.id) || (!self.surfaces.is_empty() && pane.outlined())
	}

	/// Whether it holds input its program does not have: in its views
	/// ([`super::surface::Views::holds_input`]), or typing its grid keeps until
	/// the program is ready ([`super::composer::hold`]).
	fn holds_input(&self, ui: &Document) -> bool {
		self.surfaces.holds_input()
			|| self.tmux.holds_input()
			|| self.body.grid(ui).is_some_and(Grid::holds)
	}

	/// Whether the user scrolled back in its grid, away from the end it
	/// follows.
	fn scrolled_back(&self, ui: &Document) -> bool {
		self.body.grid(ui).is_some_and(|grid| !grid.follows())
	}

	/// The live surface owns key dispatch and, while a sheet covers it,
	/// the touch area at the top of the pane.
	fn bind_grid(&self, ui: &mut Document, grid: &Grid, term: Option<&Terminal>) {
		let live = term.and_then(|term| self.surfaces.live(term));
		ui.toggle_class(self.root, "tn-surface-modal", live.is_some_and(tern_surface::View::covered));
		tern_surface::View::bind_grid(ui, grid.root(), live);
	}

	fn sync_grid(
		&mut self,
		ui: &mut Document,
		grid: &mut Grid,
		pane: &mut Pane,
		me: &super::surface::PaneCx<'_>,
		cx: &super::surface::Cx,
		style: Option<GridStyle>,
	) {
		// A clock-only tick can sync the surface before the next full draw.
		self.surfaces.take_replay(pane);
		let Some(mut style) = style else {
			return;
		};
		// A lost host's text shares a pane of any height with its card.
		if pane.keeps_text() && !style.touch {
			style.options.padding.y = style.options.padding.y.min(KEPT_PAD_Y);
		}
		grid.set_options(ui, style.options);
		// The phone's touch controls over the cells (term_blocks.rs).
		grid.set_touch(ui, style.touch);
		grid.set_font(ui, style.font);
		// An exited program's transcript draws once more, its surfaces closed.
		if let Some(term) = pane.term.as_mut().or(pane.ended.as_mut()) {
			super::surface::sync(ui, grid, &mut self.surfaces, term, me, cx);
		}
		self.surfaces.enter(cx);
		self.surfaces.sync_notes(ui, &pane.notes);
		self.bind_grid(ui, grid, pane.term.as_ref());
		super::tmux::sync(
			ui,
			&mut self.tmux,
			self.inner,
			pane,
			style.options,
			style.font,
			me.focused,
			style.tmux_status,
			cx,
		);
	}
}

/// A full-pane surface view, retired when Reload recovers it.
struct Crash {
	root: NodeId,
	view: tern_surface::View,
}

/// Shared terminal slot lent to [`GridHandle`] while the document drives input
/// or callbacks.
pub(super) type TermSlot = std::rc::Rc<std::cell::RefCell<Option<Terminal>>>;

/// The view of a pane's body, by its [`Body`](crate::session::Body).
enum BodyView {
	/// A program's terminal grid and its lent terminal slot.
	Grid(GridHandle, TermSlot),
	/// Native and plugin blocks with a registered mount
	/// ([`super::block::Factory`]).
	Registered(super::block::Mounted),
}

impl BodyView {
	/// The terminal grid's component handle.
	const fn grid_handle(&self) -> Option<GridHandle> {
		match self {
			Self::Grid(grid, _) => Some(*grid),
			Self::Registered(_) => None,
		}
	}

	/// The terminal grid, read-only.
	fn grid<'a>(&self, doc: &'a Document) -> Option<&'a Grid> {
		self.grid_handle()?.get(doc)
	}

	/// The terminal grid, mutably.
	fn grid_mut<'a>(&self, doc: &'a mut Document) -> Option<&'a mut Grid> {
		self.grid_handle()?.get_mut(doc)
	}

	/// The shared terminal slot for this grid.
	const fn term_slot(&self) -> Option<&TermSlot> {
		match self {
			Self::Grid(_, slot) => Some(slot),
			Self::Registered(_) => None,
		}
	}

	/// What a registered view tells the pane header
	/// ([`super::block::Factory::head`]): whether it saves, and its facts.
	fn head(&self, doc: &Document) -> Option<(bool, String)> {
		match self {
			Self::Registered(view) => Some((view.factory.head?.read)(&*view.state, doc)),
			_ => None,
		}
	}

	/// Shows `facts` in a registered view's own toolbar.
	fn show_facts(&mut self, doc: &mut Document, facts: &str) {
		if let Self::Registered(view) = self
			&& let Some(head) = view.factory.head
		{
			(head.show)(&mut *view.state, doc, facts);
		}
	}
}

#[derive(Clone, Copy)]
enum HeaderAction {
	Run(Command),
	Close,
}

/// A divider being dragged.
#[derive(Clone, Debug, PartialEq)]
pub struct Drag {
	/// The grip that captured the pointer.
	grip:    NodeId,
	/// Split geometry when the press began.
	divider: Divider,
	/// The tab whose divider it is.
	tab:     u64,
	/// That tab's split ratios when the press began.
	before:  Vec<(u64, f32)>,
	/// The splits the drag's own moves changed (the dragged one and those
	/// beneath that gave way) and the ratio its last move left each at: the
	/// finish publishes and tells the plugins those still there, not what
	/// another writer moved meanwhile.
	moved:   Vec<(u64, f32)>,
	/// The ratio the pointer moved it to since the last frame, which
	/// [`tick`] takes.
	to:      Option<f32>,
}

/// The mounted stage.
#[derive(Default)]
pub struct Stage {
	/// `.tn-stage`.
	root:               NodeId,
	/// Every pane of every tab.
	panes:              Vec<PaneView>,
	/// Window-local block callbacks, detached before a departing pane becomes a
	/// ghost.
	pub(super) mounted: super::block::MountedSet,
	/// Counts window ticks independently of the document clock (which can
	/// be frozen). Only stages drawn inside this tick can satisfy its sync.
	ticks:              u64,
	in_tick:            bool,
	/// Shared by the visible, warm and thumbnail surface passes.
	#[cfg(native)]
	pub(super) routes:  std::rc::Rc<super::surface::Routes>,
	/// Index of [`Self::panes`] by pane id.
	pane_index:         HashMap<u64, usize>,
	/// A divider drag in progress.
	drag:               Option<Drag>,
	/// The arrangement last laid out.
	laid:               Option<Laid>,
	/// A rearrangement under way.
	motion:             Option<Motion>,
	/// A tab switch the stage still lags behind.
	lag:                Option<Lag>,
	/// The next tab switch's slide, as its cause set it up.
	heading:            Heading,
	/// The pane warming up out of sight.
	warming:            Option<Warming>,
	/// When the next warm-up may start (document ms).
	warm_at:            f64,
	/// The font settings the faces were last set from ([`sync_face`]).
	face:               Option<Faces>,
	/// The tab and pane focused at the last sync ([`hand_off_focus`]).
	focus:              Option<(u64, u64)>,
	/// Counts focus handoffs, so a finished one leaves a newer one's classes.
	handoffs:           u64,
	/// The pane a press just focused: its program's composer stays folded
	/// until the press ends ([`typed_in`]).
	pressed:            Option<u64>,
	/// `.tn-stage` size last passed to [`resized`].
	last_size:          gfx::Size,
	/// The software keyboard slides, the window's foot on it
	/// ([`Stage::follow_keyboard`]).
	sliding:            bool,
	/// It landed since the last [`fit`].
	landed:             bool,
	/// How many panes each tab shown held at its last sync ([`balance`]).
	counts:             HashMap<u64, usize>,
}

impl Stage {
	/// The software keyboard set off (`sliding`), and the window follows it
	/// frame by frame, or it landed.
	#[cfg(any(test, target_os = "android"))]
	pub(super) const fn follow_keyboard(&mut self, sliding: bool) {
		self.landed |= self.sliding && !sliding;
		self.sliding = sliding;
	}

	/// Opens the same-tick handoff from stage draws to the pane clocks.
	pub(super) const fn begin_tick(&mut self) {
		self.ticks += 1;
		self.in_tick = true;
	}

	/// The tick a stage draw can satisfy, never one from an earlier frame.
	pub(super) fn surface_tick(&self) -> Option<u64> {
		self.in_tick.then_some(self.ticks)
	}

	/// `.tn-stage`, the panes' positioning box.
	pub const fn root(&self) -> NodeId {
		self.root
	}

	/// Whether a divider is being dragged (panes follow it live).
	pub const fn dividing(&self) -> bool {
		self.drag.is_some()
	}

	/// The recording control of mounted pane view `id`.
	pub(super) fn record_pill(&mut self, id: u64) -> Option<&mut super::record::Pill> {
		self.pane_mut(id).map(|view| &mut view.rec)
	}

	/// Pane `id`'s registered view (`block::Factory`) when it is a `T`.
	pub(super) fn registered<T: 'static>(&self, id: u64) -> Option<&T> {
		let BodyView::Registered(block) = &self.pane(id)?.body else {
			return None;
		};
		block.state.downcast_ref()
	}

	/// Every mounted registered view that is a `T`.
	pub(super) fn registered_views<T: 'static>(&self) -> impl Iterator<Item = &T> {
		self.panes.iter().filter_map(|v| match &v.body {
			BodyView::Registered(block) => block.state.downcast_ref(),
			_ => None,
		})
	}

	/// Every mounted registered view that is a `T`, with its pane's id.
	pub(super) fn registered_entries<T: 'static>(&self) -> impl Iterator<Item = (u64, &T)> {
		self.panes.iter().filter_map(|v| match &v.body {
			BodyView::Registered(block) => Some((v.id, block.state.downcast_ref()?)),
			_ => None,
		})
	}

	/// The panes whose registered view is a `T`, in mount order.
	pub(super) fn registered_ids<T: 'static>(&self) -> Vec<u64> {
		self
			.panes
			.iter()
			.filter(|v| matches!(&v.body, BodyView::Registered(b) if b.state.is::<T>()))
			.map(|v| v.id)
			.collect()
	}

	/// Every mounted registered view that is a `T`, mutably.
	pub(super) fn registered_views_mut<T: 'static>(&mut self) -> impl Iterator<Item = &mut T> {
		self.panes.iter_mut().filter_map(|v| match &mut v.body {
			BodyView::Registered(block) => block.state.downcast_mut(),
			_ => None,
		})
	}

	pub(super) fn registered_mut<T: 'static>(&mut self, id: u64) -> Option<&mut T> {
		let BodyView::Registered(block) = &mut self.pane_mut(id)?.body else {
			return None;
		};
		block.state.downcast_mut()
	}

	/// Mounted pane view `id` in O(1).
	fn pane(&self, id: u64) -> Option<&PaneView> {
		self.pane_index.get(&id).and_then(|&i| self.panes.get(i))
	}

	/// Mounted pane view `id`, mutably, in O(1).
	fn pane_mut(&mut self, id: u64) -> Option<&mut PaneView> {
		self
			.pane_index
			.get(&id)
			.copied()
			.and_then(|i| self.panes.get_mut(i))
	}

	/// Appends `view` and records its index in [`Self::pane_index`].
	fn push_pane(&mut self, view: PaneView) {
		if let BodyView::Registered(block) = &view.body {
			self.mounted.insert(view.id, block.factory);
		}
		let idx = self.panes.len();
		self.pane_index.insert(view.id, idx);
		self.panes.push(view);
	}

	/// Retains panes matching `f`, rebuilding [`Self::pane_index`] if any were
	/// dropped.
	fn retain_panes(&mut self, f: impl FnMut(&PaneView) -> bool) {
		let before = self.panes.len();
		self.panes.retain(f);
		if self.panes.len() != before {
			self.pane_index.clear();
			for (i, v) in self.panes.iter().enumerate() {
				self.pane_index.insert(v.id, i);
			}
			self.mounted.retain(|id| self.pane_index.contains_key(&id));
		}
	}

	/// Pane `id`'s terminal grid handle, or tmux pane mirror `id`'s overlay
	/// grid handle ([`super::tmux`]).
	pub fn grid_handle(&self, id: u64) -> Option<GridHandle> {
		match self.pane(id) {
			Some(v) => v.body.grid_handle(),
			None => self.panes.iter().find_map(|v| v.tmux.grid_handle(id)),
		}
	}

	/// Moves each grid pane's `Terminal` ([`Pane::lend`]), and its tmux pane
	/// mirrors', into their shared [`TermSlot`]s so document-level `Grid`
	/// input/callback handlers can borrow them.
	pub(super) fn lend_terms(&self, session: &mut Session) {
		for view in &self.panes {
			let Some(pane) = session.pane_mut(view.id) else {
				continue;
			};
			if let Some(slot) = view.body.term_slot()
				&& slot.borrow().is_none()
				&& let Some(term) = pane.lend()
			{
				*slot.borrow_mut() = Some(term);
			}
			view.tmux.lend_terms(pane);
		}
	}

	/// Returns any `Terminal` lent into a [`TermSlot`] (a pane's or a tmux
	/// pane mirror's) back to `session`.
	pub(super) fn reclaim_terms(&self, session: &mut Session) {
		for view in &self.panes {
			let Some(pane) = session.pane_mut(view.id) else {
				continue;
			};
			if let Some(slot) = view.body.term_slot()
				&& let Some(term) = slot.borrow_mut().take()
			{
				pane.give_back(term);
			}
			view.tmux.reclaim_terms(pane);
		}
	}

	/// The panes whose grid holds typing for its program
	/// ([`Grid::holds`]).
	pub fn holding<'a>(&'a self, doc: &'a Document) -> impl Iterator<Item = u64> + 'a {
		self
			.panes
			.iter()
			.filter(|v| v.body.grid(doc).is_some_and(Grid::holds))
			.map(|v| v.id)
	}

	/// Pane `id`'s grid, or tmux pane mirror `id`'s overlay grid.
	pub fn grid<'a>(&'a self, doc: &'a Document, id: u64) -> Option<&'a Grid> {
		match self.pane(id) {
			Some(v) => v.body.grid(doc),
			None => self.panes.iter().find_map(|v| v.tmux.grid(doc, id)),
		}
	}

	/// Shows only the top `h` px of pane `id`, or all of it with `None`
	/// ([`Grid::set_shown`]: the quick terminal's Summon card, shorter than
	/// the pane its chat runs in). A move fits the pane again this frame.
	/// True when it moved.
	pub fn show_top(&mut self, doc: &mut Document, id: u64, h: Option<f32>) -> bool {
		let Some(&at) = self.pane_index.get(&id) else {
			return false;
		};
		let view = &mut self.panes[at];
		let moved = view.body.grid_mut(doc).is_some_and(|g| g.set_shown(h));
		if moved {
			view.surfaces.request_fit();
		}
		moved
	}

	/// Room that pane `id`'s open program controls need.
	pub fn float_height(&self, doc: &Document, id: u64) -> Option<f32> {
		self.pane(id).and_then(|v| v.surfaces.float_height(doc))
	}

	/// Pane `id`'s caret (viewport px): its program's focused surface
	/// editor's (omp's composer, drawn natively while the program hides the
	/// terminal cursor), else the terminal cursor's cell; `None` while
	/// neither shows. Glance `PiPs` and the parked pile fade out of its way
	/// ([`super::pip::typed`], [`super::park::dodge`]).
	pub fn caret(&self, doc: &mut Document, id: u64, term: &Terminal) -> Option<gfx::Rect> {
		let editor = self
			.surfaces(id)
			.and_then(|v| v.live(term))
			.and_then(|v| v.caret(doc));
		if let Some(el) = editor {
			return Some(doc.rect(el).raw());
		}
		let (row, col) = term.screen().cursor()?;
		self.grid(doc, id)?.cell_rect(doc, row, col, 1)
	}

	/// Every terminal grid handle with its pane's id and root (`.tn-pane`).
	pub fn grid_handles(&self) -> impl Iterator<Item = (u64, NodeId, GridHandle)> + '_ {
		self
			.panes
			.iter()
			.filter_map(|v| Some((v.id, v.root, v.body.grid_handle()?)))
	}

	/// Pane `id`'s surface views, or tmux pane mirror `id`'s overlay's.
	pub fn surfaces(&self, id: u64) -> Option<&super::surface::Views> {
		match self.pane(id) {
			Some(v) => Some(&v.surfaces),
			None => self.panes.iter().find_map(|v| v.tmux.surfaces(id)),
		}
	}

	/// Pane `id`'s surface views, mutably, without borrowing [`Document`] (or
	/// tmux pane mirror `id`'s overlay's).
	pub fn surfaces_only_mut(&mut self, id: u64) -> Option<&mut super::surface::Views> {
		match self.pane_index.get(&id).copied() {
			Some(at) => Some(&mut self.panes[at].surfaces),
			None => self
				.panes
				.iter_mut()
				.find_map(|v| v.tmux.surfaces_only_mut(id)),
		}
	}

	/// The tab the stage shows and its panes' places (fractions of the
	/// stage), as last laid out; the thumbnails take its still from them.
	pub fn laid(&self) -> Option<(u64, &[(u64, Rect)])> {
		self.laid.as_ref().map(|l| (l.tab, l.panes.as_slice()))
	}

	/// Pane `id`'s crashed page that fills it: its screen surface's, or the
	/// cover of a developer crash ([`crash_pane`]).
	pub(super) fn crash_page(&self, id: u64) -> Option<&tern_surface::View> {
		let v = self.pane(id)?;
		v.crash
			.as_ref()
			.map(|cover| &cover.view)
			.filter(|view| view.crashed())
			.or_else(|| v.surfaces.crashed_screen())
	}

	/// Pane `id`'s `.tn-pane`.
	pub fn pane_root(&self, id: u64) -> Option<NodeId> {
		self.pane(id).map(|v| v.root)
	}

	/// Pane `id`'s `.tn-pane` and `.tn-body` when its body draws no
	/// terminal grid (a native block: git, file, browser, …): thumbnails
	/// show a still of that body.
	pub fn native_body(&self, id: u64) -> Option<(NodeId, NodeId)> {
		self
			.pane(id)
			.filter(|v| v.body.grid_handle().is_none())
			.map(|v| (v.root, v.inner))
	}
}

/// How far in, ms, the CSS animations inside a parked pane laid out for a
/// still (`.tn-pane.off.still`, stage.css) run: what arrived shows as arrived.
const STILL_DELAY_MS: f64 = -60_000.0;

/// Retimes CSS animations inside pane view `root` after a class change.
///
/// Out of sight, stills run as arrived, as `animation-delay: -60s
/// !important` on descendants would, without restyling every element.
/// Parked panes keep this offset between recordings; only `.pk-capture`,
/// the root's offscreen layout, changes for each face.
pub fn retime_still(ui: &mut stencil_ui::Document, root: NodeId) {
	let parked = ui.has_class(root, "off")
		&& (ui.has_class(root, "pk-parked")
			|| ui.has_class(root, "still")
			|| ui.has_class(root, "pk-capture"));
	ui.retime_subtree(root, parked.then_some(STILL_DELAY_MS));
}

/// The scrolling lists and panes that take the shared scrollbar as the
/// pointer enters them ([`stencil_kit::Scrollbar::adopt`]). Those whose view
/// attaches one itself are not here, nor are menus, tooltips and capped text
/// boxes: the capsule would cover too much of them.
const LISTS: &str =
	"\
	.ex-list-body, .ex-grid-scroll, .ex-col, .ps-list, .tn-crumbs-list, .pr-list, .wg-secs, .ai-list, \
	 .cb-log, .bd-cards, .bd-lanes, .bd-sh-body, .kd-hscr, .gl-rows, .gl-sidebar, .ghr-side, \
	 .ghr-main, .ghf-tree, .nb-sheet-body, .nb-vars-scroll, .sq-hex-scroll, .sq-st-list, \
	 .sq-pl-list, .sq-pr-scroll, .sq-lt, .da-side-list, .da-pseudo-body, .da-hex-body, \
	 .da-sheet-body, .da-drawer-body, .pk-scroll, .pk-pv, .sf-ov-body, .sf-doc-scroll, \
	 .sf-doc-flow, .sf-tape-body, .sf-tape-insp-body, .sf-split-body, .sf-wr-list, \
	 .sf-wr-viewport, .ed-arch-tree, .ed-dl-scroll, .ed-dl-detail, .ed-dj-list, .ed-dr-list, \
	 .ed-dr-side, .ed-dt-scroll, .ed-contents-list, .ed-cmp-list, .ed-docx, .ed-diagram, \
	 .ed-pdf-outline-list, .ed-slides-nav-list, .ed-slides-notes-body, .tb-scroll, .gr-scroll, \
	 [data-role='omp.plan.body']";

/// Mounts the stage and its empty state into the panel.
pub fn mount(app: &mut Tern) {
	let panel = app.regions.panel;
	let doc: &mut Document = &mut app.ui;
	let root = ui!(retain doc, panel => <div class="tn-stage"/>);
	super::block::install(doc, root);
	let empty_props = Empty::default()
		.icon(Icon::Tern)
		.title(tr!("stage.stage.no_terminals_open"))
		.body(tr!("stage.stage.every_tab_closed_open_one_to_start"))
		.skin(stencil_kit::EmptySkin {
			root: "tn-empty",
			icon: "tn-ring",
			title: "tn-empty-t",
			body: "tn-empty-s",
			..Default::default()
		});
	let empty = doc.mount_component::<Empty>(root, empty_props);
	if let Some(actions) = doc.component_state::<Empty>(empty).map(|s| s.actions) {
		let keys = Command::NewTab.keys();
		ui!(patch doc, actions =>
			<div>
				<button class="btn accent" on:click={|doc, _| super::defer(doc, |app| {
					Command::NewTab.run(app);
				})}>
					<i:plus/>{tr!("stage.stage.new_tab")}<Kbds keys={&keys}/>
				</button>
			</div>
		);
	}
	app.stage.root = root;
	super::workplane::attach(&mut app.ui, root);
	app.ui.observe_size(root, window_corners);
	let body = app.ui.body();
	app.ui
		.on_capture_event(body, EventKind::PointerDown, edge_bar);
	stencil_kit::Scrollbar::adopt(&mut app.ui, body, LISTS);
}

/// Marks the stage `.win-tr` / `.win-br` / `.win-bl` while its top-right /
/// bottom-right / bottom-left corner is the window's, as laid out (`size`,
/// before transforms), so a pane there keeps its scrollbar's ends clear of
/// the window's rounded corner, and a card there is square in a square one
/// (`style.css`). A stage of cards reaches past the window's edges by their
/// padding. Each layout places the stage in its own rules (bars, tab column,
/// widget bar, dock); its edges move only with its size, but for a Files
/// pane changing sides (`files::sync_width` asks again).
fn window_corners(doc: &mut Document, stage: NodeId, size: gfx::Size) {
	let at = doc.offset_in(stage, doc.root());
	let left = at.x < 0.5;
	let top = at.y < 0.5;
	let right = at.x + size.w > doc.viewport.w - 0.5;
	let foot = at.y + size.h > doc.viewport.h - 0.5;
	doc.toggle_class(stage, "win-tr", right && top);
	doc.toggle_class(stage, "win-br", right && foot);
	doc.toggle_class(stage, "win-bl", left && foot);
}

/// Widest strip between a pane's scrollbar and the window's right edge that
/// still counts as the bar (px): the layout's inset around the panes.
const EDGE_BAR_REACH: f32 = 16.0;

/// What [`edge_bar`] reads during the press, on the body: the window's, the
/// panel's and the stage's own nodes, and each mounted pane's root.
/// [`publish_edge_bars`] keeps it in step with the stage's panes.
#[derive(Default)]
struct EdgeBars {
	bare:  [NodeId; 3],
	panes: Vec<NodeId>,
}

/// Publishes the stage's panes for [`edge_bar`] once [`sync`] mounted and
/// retired them.
fn publish_edge_bars(app: &mut Tern) {
	let body = app.ui.body();
	let mut bars = app.ui.take_state::<EdgeBars>(body).unwrap_or_default();
	bars.bare = [body, app.regions.panel, app.stage.root];
	bars.panes.clear();
	bars.panes.extend(app.stage.panes.iter().map(|v| v.root));
	app.ui.set_state(body, bars);
}

/// A mouse press between a pane's `.kit-bar` scrollbar and the window's
/// right edge (the pointer flung to the screen's edge, past the panel)
/// presses the bar at its height, as in a browser filling the screen: works
/// uniformly for every scrollbar built on [`stencil_kit::Scrollbar`]
/// (chat/terminal, PDF, git diff, code, hex, markdown, notebook, disasm).
fn edge_bar(doc: &mut Document, ev: &mut Event) {
	if ev.button != stencil_ui::PointerButton::Primary
		|| ev.pointer.kind != stencil_ui::PointerType::Mouse
	{
		return;
	}
	let edge = doc.viewport.w;
	if ev.x < edge - EDGE_BAR_REACH {
		return;
	}
	let Some((bare_ok, visible_panes)) = doc.state::<EdgeBars>(doc.body()).map(|bars| {
		let bare = bars.bare.contains(&ev.target)
			|| doc
				.inclusive_ancestors(ev.target)
				.any(|a| bars.panes.contains(&a));
		let panes: Vec<NodeId> = bars
			.panes
			.iter()
			.copied()
			.filter(|&root| doc.contains(root) && !doc.has_class(root, "off"))
			.collect();
		(bare, panes)
	}) else {
		return;
	};
	// On the window's or the stage's own edge, or a pane's: not on what
	// floats over them (a toast, a sheet).
	if !bare_ok {
		return;
	}
	let hit_bar = doc.query_all(".kit-bar").ok().and_then(|nodes| {
		nodes.into_iter().find(|&bar| {
			let in_visible_pane = doc
				.inclusive_ancestors(bar)
				.any(|a| visible_panes.contains(&a));
			if !in_visible_pane {
				return false;
			}
			let r = doc.rect_now(bar).raw();
			r.h > 0.0
				&& (edge - EDGE_BAR_REACH..=ev.x).contains(&r.right())
				&& (r.y..r.bottom()).contains(&ev.y)
		})
	});
	if let Some(bar) = hit_bar {
		stencil_kit::Scrollbar::edge_press(doc, bar, ev);
	}
}

/// The stage resized (checked once layout settles in [`fit`]):
/// the session keeps its size (while it has one), an open overview lays out
/// for it ([`super::peek::stage_resized`]), the pile of parked panes
/// follows ([`super::park::stage_resized`]), the settings window takes
/// or gives up its column of pages ([`super::prefs::stage_resized`]),
/// the Files pane pushes the stage or floats over it as the window's width
/// asks ([`super::files::stage_resized`]) and the Agent Inspector takes the
/// room beside the chat the stage now leaves it
/// ([`super::inspector_dock::stage_resized`]).
fn resized(app: &mut Tern, size: stencil_ui::gfx::Size) {
	if size.w > 0.0 && size.h > 0.0 {
		app.session.stage_size = size;
	}
	super::peek::stage_resized(app, size);
	super::park::stage_resized(app, size);
	super::prefs::stage_resized(app);
	super::files::stage_resized(app);
	super::inspector_dock::stage_resized(app, size);
}

/// The share of the stage's width (0–1) pane `id` is laid out at in the tab
/// shown; `None` while it is not laid out there.
pub(super) fn width_share(app: &Tern, id: u64) -> Option<f32> {
	app.stage
		.laid
		.as_ref()?
		.panes
		.iter()
		.find(|&&(pane, _)| pane == id)
		.map(|&(_, r)| r.w)
}

/// The font settings [`sync_face`] applies: Font and its bold, italic and
/// bold italic variants (in [`FontStyle::ALL`] order) with which of them are
/// on, Synthetic italics, Font weight, Thicken text, UI font and Code font.
struct Faces {
	grid:           [String; 4],
	drawn:          [bool; 4],
	synthetic:      bool,
	weight:         u16,
	thicken:        Option<u8>,
	editor_thicken: u8,
	ui:             String,
	code:           String,
}

impl Faces {
	/// The font settings of `s`.
	fn of(s: &Settings) -> Self {
		Self {
			grid:           FontStyle::ALL.map(|style| style.typed(s).to_owned()),
			drawn:          FontStyle::ALL.map(|style| style.drawn(s)),
			synthetic:      s.font_synthetic_style,
			weight:         s.font_weight,
			thicken:        Self::thickening(s),
			editor_thicken: s.files.font_thicken,
			ui:             s.ui_font.clone(),
			code:           s.code_font.clone(),
		}
	}

	/// The strength the grid's text thickens by in `s`, if it does.
	fn thickening(s: &Settings) -> Option<u8> {
		s.font_thicken.then_some(s.font_thicken_strength)
	}

	/// Whether these are the font settings of `s`, compared without
	/// allocating (every output render asks).
	fn is(&self, s: &Settings) -> bool {
		self.weight == s.font_weight
			&& self.thicken == Self::thickening(s)
			&& self.editor_thicken == s.files.font_thicken
			&& self.ui == s.ui_font
			&& self.code == s.code_font
			&& self.synthetic == s.font_synthetic_style
			&& self.drawn == FontStyle::ALL.map(|style| style.drawn(s))
			&& FontStyle::ALL
				.into_iter()
				.zip(&self.grid)
				.all(|(style, grid)| grid == style.typed(s))
	}
}

/// Sets the grid face (`--tv-font`: the Font setting's families, then the
/// built-in ones), the bold, italic and bold italic fonts' families
/// (`--tv-font-bold` and so on, which the grid tries ahead of `--tv-font`;
/// unset while empty, `none` while the style is off), synthetic italics
/// (`--tv-font-synthesis`, `none` while off), weight (`--tv-weight`) and
/// thickening (`--tv-thicken`, unset while off) on the stage, the tab overview
/// and the parked panes' hand, and the interface's faces
/// (`--sans`, the UI font; `--mono`, the Code font, else the built-in
/// face) on the document, with
/// `--code-font` ahead of `--tv-font` in embedded code views. File editors
/// use the Code font or the stock mono stack, never a custom grid face.
fn sync_face(app: &mut Tern) {
	let s = &app.session.settings;
	if app.stage.face.as_ref().is_some_and(|face| face.is(s)) {
		return;
	}
	let faces = Faces::of(s);
	let css = FontStyle::ALL.map(|face| match face {
		FontStyle::Regular => profile::font_family(face.typed(s)),
		_ if !face.drawn(s) => String::from("none"),
		_ => quoted_families(face.typed(s)),
	});
	let mono = profile::font_list(&faces.code, profile::MONO_FAMILY);
	let sans = profile::font_list(&faces.ui, profile::SANS_FAMILY);
	for root in [app.stage.root, app.peek.root(), app.park.root()] {
		let mut style = app.ui.style(root);
		for (face, css) in FontStyle::ALL.into_iter().zip(&css) {
			if css.is_empty() {
				style.clear_var(face.var());
			} else {
				style.var(face.var(), css);
			}
		}
		if faces.synthetic {
			style.clear_var("--tv-font-synthesis");
		} else {
			style.var("--tv-font-synthesis", "none");
		}
		style.var("--tv-weight", u32::from(faces.weight));
		if let Some(strength) = faces.thicken {
			style.var("--tv-thicken", u32::from(strength));
		} else {
			style.clear_var("--tv-thicken");
		}
	}
	let named = !quoted_families(&faces.code).is_empty();
	let html = app.ui.root();
	let mut style = app.ui.style(html);
	style.var("--sans", &sans).var("--mono", &mono);
	style.var(
		"--tn-editor-font",
		if named {
			mono.as_str()
		} else {
			profile::FONT_FAMILY
		},
	);
	#[cfg(target_os = "macos")]
	if faces.editor_thicken == 0 {
		style.clear_var("--tn-editor-thicken");
	} else {
		style.var("--tn-editor-thicken", u32::from(faces.editor_thicken));
	}
	if named {
		style.var("--code-font", &mono);
	} else {
		style.clear_var("--code-font");
	}
	app.stage.face = Some(faces);
	// The host's faces for what the tab's fonts lack follow the settings.
	#[cfg(wasm)]
	crate::web::fonts::follow_settings(app);
}

/// [`mount_pane`], leaving pane `id` out when its view panics as it opens
/// (a safe start, [`crate::unwind`]): what it mounted goes, and the session
/// skips the pane ([`Session::skip_pane`]) and says so; the other panes
/// open as usual.
fn mount_isolated(app: &mut Tern, id: u64) {
	let root = app.stage.root;
	let before = app.ui.children(root).to_vec();
	// AssertUnwindSafe: `mount_pane` pushes the pane's view last, so a
	// panic leaves no half-built view, only nodes under the stage root
	// (removed below) and the pane, which the session then leaves out.
	let mount = std::panic::AssertUnwindSafe(|| mount_pane(app, id));
	if crate::unwind::isolate("mount", id, mount).is_some() {
		return;
	}
	let partial: Vec<NodeId> = app
		.ui
		.children(root)
		.iter()
		.copied()
		.filter(|node| !before.contains(node))
		.collect();
	for node in partial {
		app.ui.remove(node);
	}
	app.session.skip_pane(id);
}

/// Mounts pane `id`'s view: a terminal grid, a browser block's toolbar
/// and page area, a file block's file view or a task-manager block's table.
fn mount_pane(app: &mut Tern, id: u64) {
	let _span = tracing::trace_span!("pane_mount", id).entered();
	tracing::debug!(id, "pane view opened");
	let factory = app
		.session
		.pane(id)
		.and_then(|pane| super::block::factory(&app.session, pane));
	let prepared = factory
		.and_then(|f| f.prepare)
		.map(|prepare| prepare(app, id));
	let root = app.stage.root;
	let doc: &mut Document = &mut app.ui;
	let mut bar = NodeId::default();
	let mut inner = NodeId::default();
	// The body is a renderer-owned slot. Patching the header must never
	// disturb its grid, editor, surface views, focus or scroll position.
	let pane_root = doc.create(Tag::Section);
	doc.append(root, pane_root);
	ui!(patch doc, pane_root =>
		<section class="tn-pane off" aria-label={tr!("stage.stage.shell_block")}>
			<header ref={&mut bar} class="tn-head"/>
			<div ref={&mut inner} class="tn-body"/>
		</section>
	);
	register(doc, pane_root, Slot::Body, inner);
	register(doc, pane_root, Slot::Header, bar);
	doc.on_action(bar, move |doc, &action: &HeaderAction| {
		super::defer(doc, move |app| match action {
			HeaderAction::Run(command) => {
				app.session.focus(id);
				command.run(app);
			},
			HeaderAction::Close => {
				super::guard::close(app, super::guard::Target::Pane(id));
			},
		});
		true
	});
	let glyph = patch_header(doc, bar, id, &Head::default());
	patch_glyph(doc, glyph, Icon::Terminal);
	let ui = &mut app.ui;
	// Its own retained fragment: output in one pane re-records that pane
	// alone, and previews draw its recordings. Retained tabs need no
	// descendant style work until they are shown.
	ui.set_retention(pane_root, Retention {
		recording: Recording::Fragment,
		styling:   Styling::Deferred,
	});
	// Layouts without pane headers hide them for good, and every focus move
	// recolors one.
	ui.set_retention(bar, Retention { styling: Styling::Deferred, ..Retention::NONE });
	// The grid (or page, or file) first: the card and the veil stack over
	// it.
	let registered = factory.zip(app.session.pane(id));
	let mut bcast = None;
	let body = if let Some((factory, pane)) = registered {
		let slots = super::block::Slots { body: inner, glyph, root: pane_root };
		let mounted = factory.mount(super::block::MountCx {
			ui: &mut *ui,
			slots,
			stage: root,
			session: &app.session,
			pane,
			prepared,
			caps: &app.capabilities,
			feel: &app.replica_feel,
		});
		BodyView::Registered(mounted)
	} else {
		let slot = TermSlot::default();
		let grid = GridHandle::mount(ui, inner, slot.clone());
		grid.with_grid(ui, |g, doc| g.set_options(doc, profile::GRID));
		super::wire_grid_actions(ui, grid, id);
		super::termlinks::attach(ui, inner, id);
		// The edge glow while an agent works on Carly's prompt
		// ([`Pane::carly_working`]).
		ui!(retain ui, inner =>
			<div class="tn-glow" aria-hidden="true">
				<div class="tn-glow-bloom"><div class="tn-glow-band"/></div>
				<div class="tn-glow-ring"/>
			</div>
		);
		// The lock chip while Secure Keyboard Entry is on
		// (`.tn-pane.secure`, [`super::secure`]); a click opens its settings.
		// Not focusable, so the keys stay with the password prompt.
		ui!(retain ui, inner =>
			<span class="tn-secure" role="button" title={super::secure::badge()}
				aria-label={super::secure::badge()}
				on:click={|doc, _| super::defer(doc, |app| super::prefs::open(app, Some(super::prefs::Page::Keyboard)))}>
				<span class="tn-secure-bloom" aria-hidden="true"><span class="tn-secure-band"/></span>
				<span class="tn-secure-ring" aria-hidden="true"/>
				<i:lock/>
			</span>
		);
		// The broadcast input mark (`.tn-pane.broadcast`,
		// [`super::broadcast`]): in the body, so it shows whether or not the
		// pane wears its header. A click ends the broadcast; not focusable,
		// so the keys stay with the grid.
		bcast = Some(ui!(retain ui, inner =>
			<span class="tn-bcast" role="button" aria-label={Command::BroadcastInput.label()}
				on:pointerdown={|_, ev| ev.stop()}
				on:click={|doc, _| super::defer(doc, |app| Command::BroadcastInput.run(app))}>
				<i:broadcast/>
			</span>
		));
		// Three dots in the middle of a wake that takes a moment
		// ([`super::asleep`]).
		ui!(retain ui, inner =>
			<div class="tn-resume" aria-hidden="true">
				<div class="tn-resume-card">
					<span/>
					<span/>
					<span/>
				</div>
			</div>
		);
		BodyView::Grid(grid, slot)
	};
	card_host(ui, inner);
	sync_wait(ui, inner, None);
	let rec = super::record::Pill::mount(ui, inner);
	// The unfocused wash, the zoom ring of a pane filling the stage
	// (`.tn-pane.zoomed`, stage.css) and the focus light are decoration a web
	// page drawn above the window hides: they neither cover the page nor take
	// its pointer.
	let doc: &mut Document = ui;
	let veil = ui!(retain doc, inner => <div class="tn-veil"/>);
	doc.set_native_decor(veil, true);
	let ring = ui!(retain doc, inner => <div class="tn-zoomring" aria-hidden="true"/>);
	doc.set_native_decor(ring, true);
	let focus = ui!(retain doc, inner => <div class="tn-focus" aria-hidden="true"/>);
	doc.set_native_decor(focus, true);
	// In the body, so the bar spans and clips to the content's rounded box
	// in every layout.
	sync_progress(doc, inner, None);
	// Whatever happens in the body makes this the focused pane, whichever
	// block it shows: a press (in the capture phase, so no handler in the
	// block can keep it), keyboard focus moving in, or a web view in it
	// taking focus (a click into a page, which the native view keeps from
	// the document).
	doc.on_capture_event(inner, EventKind::PointerDown, move |doc, _| {
		super::defer_tracked(doc, move |app| {
			app.stage.pressed = (app.session.focus_id() != Some(id)).then_some(id);
			claim(app, id);
			// Focused first: a wait is answered in sight.
			super::needs::attend(app, id);
		});
	});
	// The press that focused the pane ended: its composer unfolds. The
	// release's click target is already hit-tested.
	for kind in [EventKind::PointerUp, EventKind::PointerCancel] {
		doc.on_capture_event(inner, kind, move |doc, _| {
			super::defer_tracked(doc, move |app| {
				if app.stage.pressed.take() == Some(id) {
					app.render();
				}
			});
		});
	}
	// Only focus still there claims: a FocusIn queued before a later focus
	// change (stage::sync following the session) would claim back a pane
	// focus already left, and the two would trade focus forever.
	doc.on_capture_event(inner, EventKind::FocusIn, move |doc, ev| {
		let target = ev.target;
		if doc.focused() == Some(target) {
			super::defer_tracked(doc, move |app| {
				// A click queued ahead of this claim may already have moved
				// focus to a newly opened tab.
				if app.ui.focused() == Some(target) {
					claim(app, id);
				}
			});
		}
	});
	doc.on_capture_event(inner, EventKind::Native, move |doc, ev| {
		if matches!(WebEvent::of(ev), Some(WebEvent::Focus(true) | WebEvent::PointerFocus)) {
			super::defer_tracked(doc, move |app| {
				// The page keeps the press that focused it to itself. Where Tern
				// moved the focus, this pane has it already.
				if app.session.focus_id() != Some(id) {
					super::termlinks::interrupt(app);
				}
				claim(app, id);
			});
		}
	});
	super::files::drag::attach_pane_body(ui, inner, id);
	super::panedrag::attach_pane(ui, pane_root, id);
	super::pip::attach(ui, pane_root, id);
	app.stage.push_pane(PaneView {
		id,
		root: pane_root,
		rec,
		inner,
		bcast,
		body,
		surfaces: super::surface::Views::default(),
		meta: PaneMeta::default(),
		crash: None,
		bells: 0,
		turns: app.session.pane(id).map_or_default(|p| p.signals.turns),
		profile: None,
		tmux: super::tmux::Layer::default(),
		warm: false,
		placed: false,
		lets_go: None,
		pace: PanePace::default(),
		wake_told: false,
		asleep: super::asleep::Asleep::default(),
	});
}

/// Lets panes `panes`, out of sight, go of their views: the draft editor
/// open over one commits first, then their surface views, DOM and pictures
/// go and their teardown asks are answered. A sleeping pane also lets its
/// mirror go ([`crate::session::Session::evict_hibernated_pane`]); its
/// draft rides its wake ([`super::composer::keep_draft`]). An awake one
/// keeps its terminal, its program's screen, from which its views mount
/// again as it shows; on a phone only that screen's outline
/// ([`crate::session::Session::outline_pane`]), the rest loading again then.
fn drop_views(app: &mut Tern, panes: &[u64]) {
	let mut asks = Vec::new();
	for &me in panes {
		if super::draft::owner(app) == Some(me) {
			super::draft::close(app);
		}
		let Tern { ui, stage, .. } = app;
		if let Some(view) = stage.panes.iter_mut().find(|v| v.id == me) {
			if let Some(handle) = view.body.grid_handle() {
				handle.with_grid(ui, |grid, doc| view.surfaces.unmount_all(doc, grid, me));
			}
			view.surfaces.take_parted(&mut asks);
		}
		app.session.evict_hibernated_pane(me);
		app.session.outline_pane(me);
	}
	if !asks.is_empty() {
		super::surface::answer(app, asks);
	}
}

/// Tells the program of a pane that lost the keyboard, if it has not heard:
/// its keys held come up now, not when the pane next draws a frame.
fn blur(ui: &mut stencil_ui::Document, session: &mut Session, view: &PaneView) {
	let Some(handle) = view.body.grid_handle() else {
		return;
	};
	let term = session.pane_mut(view.id).and_then(|p| p.term.as_mut());
	if let Some(term) = term.filter(|t| t.focused()) {
		handle.with_grid(ui, |grid, _| grid.tell_focus(term, false));
	}
}

/// The window lost the keyboard, and may draw no more frames: whichever
/// program had it hears so.
pub fn window_blurred(app: &mut Tern) {
	let Tern { ui, session, stage, .. } = app;
	for view in &stage.panes {
		blur(ui, session, view);
	}
}

/// Gives each pane the last sync did not lay out [`LINGER_MS`] before it
/// lets go ([`let_go`]) of what comes back with sight: its views, their DOM
/// and its mirror's documents. After [`keep_whole`], which says what else
/// reads them.
fn linger(app: &mut Tern) {
	let Tern { ui, session, stage, .. } = app;
	for view in stage.panes.iter_mut().filter(|view| !view.placed) {
		if !view.can_let_go(session) {
			view.lets_go = None;
		} else if view.lets_go.is_none() {
			let due = ui.now + LINGER_MS;
			view.lets_go = Some(due);
			ui.wake_at(due);
		}
	}
}

/// Drops the views of the panes that can let go ([`PaneView::can_let_go`])
/// and are out of sight for [`LINGER_MS`] ([`drop_views`]).
fn let_go(app: &mut Tern) {
	let now = app.ui.now;
	let Tern { session, stage, .. } = app;
	let due: Vec<u64> = stage
		.panes
		.iter_mut()
		.filter_map(|view| {
			view.lets_go.take_if(|at| now >= *at)?;
			// It may have woken, or be read again, since the last sync.
			view.can_let_go(session).then_some(view.id)
		})
		.collect();
	if !due.is_empty() {
		drop_views(app, &due);
	}
}

/// Tells the session which panes a phone keeps whole besides the current
/// tab's ([`Session::keep_whole`]): those the stage lays out, the one the
/// Watch card draws, those holding input their programs do not have, those
/// waiting for the user, whose answers come from what they show, those the
/// user scrolled back in, whose place no fresh screen has ([`shed`] lets it
/// go), the parked ones whose faces show, and in the overview those of the
/// cards in view. Nothing off a phone, where every pane stays whole.
pub(super) fn keep_whole(app: &mut Tern) {
	if !super::phone::client(app) {
		return;
	}
	let pictured: Vec<u64> = if super::peek::is_open(app) {
		super::peek::candidates(app)
			.1
			.into_iter()
			.filter(|&(_, visible)| visible)
			.filter_map(|(tab, _)| app.session.tabs.iter().find(|t| t.id == tab))
			.flat_map(crate::session::Tab::visible)
			.collect()
	} else {
		Vec::new()
	};
	let watched = super::phone_watch::watching(app);
	let drafting = super::draft::owner(app);
	let kept = app
		.stage
		.panes
		.iter()
		.filter(|view| {
			let id = Some(view.id);
			view.placed
				|| watched == id
				|| drafting == id
				|| pictured.contains(&view.id)
				|| super::park::shows_face(app, view.id)
				|| app.needs.model.waiting_since(view.id).is_some()
				|| view.holds_input(&app.ui)
				|| view.scrolled_back(&app.ui)
		})
		.map(|view| view.id)
		.collect();
	app.session.keep_whole(kept);
}

/// What a memory warning reads of a mounted pane ([`sheddable`]).
#[derive(Clone, Copy, Debug)]
struct Held {
	/// The pane.
	id:      u64,
	/// Laid out by the last sync: shown, or warming up out of sight.
	placed:  bool,
	/// It has surface views, or on a phone a whole screen, to let go of.
	mounted: bool,
	/// Asleep: its daemon keeps its program, and its draft rides its wake.
	asleep:  bool,
	/// It holds input its program does not have ([`PaneView::holds_input`]).
	unsent:  bool,
}

/// The panes a memory warning lets go of their views: those with views
/// that the last sync did not lay out, but an awake pane with unsent
/// input, which keeps its views so no keystroke is lost.
fn sheddable(panes: impl IntoIterator<Item = Held>) -> Vec<u64> {
	panes
		.into_iter()
		.filter(|p| !p.placed && p.mounted && (p.asleep || !p.unsent))
		.map(|p| p.id)
		.collect()
}

/// The system is short of memory: every pane out of sight lets go of its
/// views as a sleeping one does ([`drop_views`], [`sheddable`]), and those
/// in sight of the pictures scrolled out of them; all come back as they
/// show. The window then lets go of what it no longer draws.
pub(super) fn shed(app: &mut Tern) {
	let phone = super::phone::client(app);
	let held: Vec<Held> = app
		.stage
		.panes
		.iter()
		.map(|view| Held {
			id:      view.id,
			placed:  view.placed,
			mounted: !view.surfaces.is_empty()
				|| app.session.can_outline(view.id)
				|| phone && view.scrolled_back(&app.ui),
			asleep:  app.session.pane(view.id).is_some_and(|p| p.hibernated),
			unsent:  view.holds_input(&app.ui),
		})
		.collect();
	let dropped = sheddable(held);
	tracing::info!(panes = dropped.len(), "memory short: dropping the views out of sight");
	drop_views(app, &dropped);
	if phone {
		let_places_go(app, &dropped);
	}
	let Tern { ui, stage, .. } = app;
	for view in &stage.panes {
		view.surfaces.release_idle_images(ui);
	}
	app.render();
}

/// Takes the grids of `panes` back to their ends, so the places the user
/// scrolled back to no longer keep their screens whole ([`keep_whole`]), and
/// cuts those down to outlines.
fn let_places_go(app: &mut Tern, panes: &[u64]) {
	for &id in panes {
		let Tern { ui, session, stage, .. } = app;
		if let Some(handle) = stage.grid_handle(id)
			&& let Some(term) = session.pane_mut(id).and_then(|p| p.term.as_mut())
		{
			handle.with_term(ui, Some(term), |grid, ui, term| {
				if let Some(term) = term {
					grid.scroll_to_end(ui, term);
				}
			});
		}
	}
	keep_whole(app);
	for &id in panes {
		app.session.outline_pane(id);
	}
}

/// Lays the theme each pane's omp profile shows over its body.
///
/// The theme ([`crate::session::Session::pane_theme`]) goes on as the
/// `--omp-<token>` properties its omp surfaces read; tokens that theme
/// leaves out are made invalid there, so they fall back to the surfaces'
/// own colors rather than the window theme's. A pane without a profile
/// keeps the window's.
pub fn sync_profiles(app: &mut Tern) {
	let dark = app.theme == stencil_kit::Theme::Dark;
	let Tern { ui, session, stage, .. } = app;
	for view in &mut stage.panes {
		let variant = session.pane_theme(view.id, dark);
		if view.profile == variant {
			continue;
		}
		let mut style = ui.style(view.inner);
		match variant {
			Some(variant) => {
				for (name, color) in variant.omp_tokens() {
					match color {
						Some(color) => style.var(name, stencil_color::Rgba::from(color)),
						None => style.var(name, "initial"),
					};
				}
			},
			None => {
				for (name, _) in view.profile.iter().flat_map(|v| v.omp_tokens()) {
					style.clear_var(name);
				}
			},
		}
		view.profile = variant;
	}
}

/// Developer crash injection for CLI requests and scenarios.
///
/// A live screen surface uses its actual view; other bodies get a full-pane
/// view instead of crashing an old inline surface somewhere in scrollback.
/// The pane takes focus and its crashed page the keys.
pub fn crash_pane(app: &mut Tern, pane: u64, why: &str) -> Result<(), String> {
	let _span = tracing::debug_span!("pane_crash", pane).entered();
	if app.session.pane(pane).is_none() {
		return Err(format!("crash-pane: pane {pane} does not exist"));
	}
	app.session.focus(pane);
	app.render();
	let Tern { ui, stage, session, .. } = app;
	let mounted = stage
		.pane_mut(pane)
		.ok_or_else(|| format!("crash-pane: pane {pane} is not mounted"))?;
	let inject = |view: &mut tern_surface::View, ui: &mut stencil_ui::Document| {
		#[cfg(desktop)]
		stencil_trace::crash::without_report(|| view.crash(ui, why));
		#[cfg(not(desktop))]
		view.crash(ui, why);
	};
	if let Some(term) = session.pane(pane).and_then(|p| p.term.as_ref())
		&& term.screen().surfaces().page().is_some()
		&& let Some(view) = mounted.surfaces.live_mut(term)
	{
		inject(view, ui);
	} else {
		let cover = mounted.crash.get_or_insert_with(|| {
			let root = ui.create(Tag::Div);
			ui.add_class(root, "tn-crash-cover");
			ui.append(mounted.inner, root);
			let view = tern_surface::View::mount(ui, tern_surface::Hosts {
				main:  root,
				dock:  root,
				layer: root,
			});
			Crash { root, view }
		});
		inject(&mut cover.view, ui);
	}
	focus_grid(app);
	Ok(())
}

/// A double click on a pane header: goes to a summoned pane where it lives,
/// keeps the glimpse beside its owner, pins a preview file block, else
/// zooms the pane.
fn head_double_click(app: &mut Tern, id: u64) {
	if app.session.is_summoned(id) {
		super::summon::visit(app);
		return;
	}
	// A PiP's strip: its own double-click (focus, expand) runs on its card.
	if app.session.is_pip(id) {
		return;
	}
	if app.session.is_glimpse(id) {
		super::glimpse::keep(app, super::file::Where::Beside);
		return;
	}
	// A block on a Workplane: the camera frames its sheet.
	if let Some(plane) = app.session.workplane_of(id).filter(|&plane| plane != id) {
		app.session.focus(id);
		app.render();
		super::workplane::frame(app, plane, id);
		return;
	}
	app.session.focus(id);
	let preview = app
		.session
		.pane(id)
		.and_then(|p| p.file())
		.is_some_and(|b| b.preview);
	if preview {
		app.session.pin(id);
	} else {
		app.session.toggle_zoom();
	}
	app.render();
}

/// Pane `id` becomes the focused pane: something happened in its body
/// ([`mount_pane`]'s listeners).
fn claim(app: &mut Tern, id: u64) {
	if app.session.focus_id() != Some(id) && super::phone_peek::peeked(app) != Some(id) {
		app.session.focus(id);
		app.render();
	}
}

/// The live press's fate that [`head_press`] decides after dispatch: a
/// floating card's head ([`super::pip::press`]) and a middle press, which
/// closes the pane ([`super::panedrag::middle_close`]), are the header's
/// alone; a secondary press opens the pane menu, which the document's
/// press handler would close as a press outside it.
fn head_claim(doc: &Document, ev: &mut Event) {
	let secondary = ev.button == stencil_ui::PointerButton::Secondary
		|| (cfg!(target_os = "macos") && ev.mods.secondary);
	let card = doc
		.closest(ev.current, ".pip")
		.filter(|&card| !doc.has_class(card, "summoned"));
	if let Some(card) = card {
		ev.stop();
		if secondary && !doc.has_class(card, "pip-guest") {
			ev.prevent();
		}
	} else if ev.button == stencil_ui::PointerButton::Auxiliary {
		ev.prevent();
		ev.stop();
	} else if secondary {
		ev.stop();
	}
}

/// A press on a pane header: focus, or its menu on the secondary button.
fn head_press(app: &mut Tern, id: u64, ev: &mut Event) {
	let summoned = app.session.is_summoned(id);
	if app.session.is_pip(id) && !summoned {
		super::pip::press(app, id, ev, true);
		return;
	}
	if super::panedrag::middle_close(app, id, ev) {
		return;
	}
	let secondary = ev.button == stencil_ui::PointerButton::Secondary
		|| (cfg!(target_os = "macos") && ev.mods.secondary);
	if summoned {
		// A summoned pane stays where it lives: its header only focuses.
		app.session.focus(id);
		app.render();
	} else if app.session.on_plane(id) {
		// A block on a Workplane moves on its plane, not between splits.
		super::workplane::grab(app, id, ev);
	} else {
		super::panedrag::arm(app, super::panedrag::Dragged::Pane(id), ev);
		app.session.focus(id);
		app.render();
	}
	if secondary {
		let selected = app
			.session
			.pane(id)
			.and_then(Pane::navigable)
			.and_then(|t| t.screen().selection_text())
			.is_some_and(|t| !t.is_empty());
		ev.stop();
		let menu = GridMenu { x: ev.x, y: ev.y, selected, ..GridMenu::default() };
		menus::pane_menu(app, id, menu);
	}
}

/// A press selected the session's tab: the stage lags the switch ([`Lag`]);
/// call before the render showing it. Not when nothing showed yet, the tab
/// shown is gone or still the session's, the tab peek zooms into the new
/// tab itself, or either tab floats `PiP`s (they follow the session's tab).
/// A lag already under way stands: the stage then shows whichever tab is
/// current when it ends.
///
/// Only presses lag: the keyboard focus goes to the new tab's pane at once,
/// and a hidden text field takes no typed text, so keys typed right after
/// a shortcut switched tabs would be lost.
pub(super) fn lag(app: &mut Tern) {
	if app.stage.lag.is_some() || super::peek::is_open(app) {
		return;
	}
	let (Some(was), Some(now)) = (app.stage.laid.as_ref().map(|l| l.tab), app.session.tab()) else {
		return;
	};
	let floats = |t: &Tab| !t.pips.is_empty();
	if now.id == was || floats(now) || app.session.tab_by_id(was).is_none_or(floats) {
		return;
	}
	let due = app.ui.now + LAG_MS;
	app.stage.lag = Some(Lag { tab: was, due });
	app.ui.wake_at(due);
}

/// Whether a swipe's tab switch slides on the carousel ([`Slide`]): Tiles,
/// Slide between tabs on (Settings › Appearance). The tab swipe hands its
/// release over to it ([`carry`]); clicks and keys never slide.
pub(super) fn slides(app: &Tern) -> bool {
	app.session.settings.tab_slide
		&& super::shell::layout(app) == Some(crate::settings::Layout::Tiles)
}

/// The next tab switch steps `step` through the tabs (⇧⌘] / ⇧⌘[, the tab
/// swipe): its slide runs that way, past either end too, whatever the
/// tabs' order says.
pub(super) const fn head(app: &mut Tern, step: isize) {
	app.stage.heading.step = Some(step);
}

/// The next tab switch is a swipe's: it slides on the carousel, the tab
/// leaving starting `x` px off its place (where the fingers left the
/// stage).
pub(super) const fn carry(app: &mut Tern, x: f32) {
	app.stage.heading.from = Some(x);
}

/// Which way the switch from `old` to `new` slides on the carousel: 1 when
/// the new tab comes in from the right (the next one, or the step's way),
/// -1 from the left; `None` when it shows at once. Only a swipe's switch
/// slides (`heading.from`, [`carry`]); none does in other layouts, with
/// the overview up or a divider held, when the tab leaving closed, and
/// when either tab floats a picture in picture, a glimpse or holds a
/// browser page (a native view that a transform does not move), in a split
/// or hanging off a sheet.
fn slide_way(app: &Tern, old: &Laid, new: &Laid, heading: Heading) -> Option<f32> {
	let step = heading.step;
	if heading.from.is_none()
		|| !slides(app)
		|| app.stage.drag.is_some()
		|| super::peek::is_open(app)
		|| super::peek::zooming(app)
	{
		return None;
	}
	let plain = |laid: &Laid| {
		!laid.panes.is_empty()
			&& laid
				.panes
				.iter()
				.all(|&(id, _)| app.stage.registered::<Browser>(id).is_none())
			&& app.session.tab_by_id(laid.tab).is_some_and(|t| {
				t.pips.is_empty()
					&& t.glimpse.is_none()
					&& t
						.plane_panes()
						.all(|id| app.stage.registered::<Browser>(id).is_none())
			})
	};
	if !plain(old) || !plain(new) {
		return None;
	}
	let at = |tab: u64| app.session.tabs.iter().position(|t| t.id == tab);
	let ahead = step.map_or_else(|| at(new.tab) > at(old.tab), |step| step > 0);
	Some(if ahead { 1.0 } else { -1.0 })
}

/// Whether the stage lags a tab switch ([`Lag`]).
pub(super) const fn lagging(app: &Tern) -> bool {
	app.stage.lag.is_some()
}

/// Ends a lagging switch ([`Lag`]): the session's tab shows now, the tab
/// strip's motion held over the frame paying for it
/// ([`super::tabbar::hold_motion`]).
fn catch_up(app: &mut Tern) {
	let Some(lag) = app.stage.lag.take() else {
		return;
	};
	if app.session.tab().is_some_and(|t| t.id != lag.tab) {
		super::tabbar::hold_motion(app);
	}
	app.render();
}

/// The tab the stage shows: the session's, unless a switch still lags
/// ([`Lag`]).
fn shown(app: &Tern) -> Option<&Tab> {
	app.stage
		.lag
		.as_ref()
		.and_then(|lag| app.session.tab_by_id(lag.tab))
		.or_else(|| app.session.tab())
}

/// The panes the stage draws: the shown tab's ([`Tab::visible`]) and the
/// front summoned pane over them ([`super::summon`]).
fn drawn(app: &Tern) -> Vec<u64> {
	let mut panes = shown(app).map_or_default(Tab::visible);
	panes.extend(app.session.summoned().first());
	panes
}

/// The pane with the keys on the stage: the front summoned pane, else the
/// shown tab's focused one.
fn keyed(app: &Tern) -> Option<u64> {
	let front = app.session.summoned().first().copied();
	front.or_else(|| shown(app).map(|t| t.focus))
}

/// Where tab `tab` lays out its tree panes (fractions of the stage) and its
/// dividers: its split, or its focused leaf alone while zoomed or on the
/// phone (`one`), which shows a split tab a pane at a time.
fn arrangement(tab: &Tab, one: bool) -> (Vec<(u64, Rect)>, Vec<Divider>) {
	if tab.zoomed || one {
		(vec![(tab.focused_leaf(), crate::layout::FULL)], Vec::new())
	} else {
		tab.root.layout(crate::layout::FULL)
	}
}

/// Whether the window rests enough to warm a pane up ([`Warming`]), whose
/// frame may run long: no input for a while
/// ([`stencil_ui::anim::FramePolicy::interacting`]), no press held, and
/// nothing moving that the long frame would stall (the stage's lagging
/// switch, rearrangement or divider drag, the tab strip, the overview).
pub(super) fn resting(app: &Tern) -> bool {
	!app.ui.frame_policy().interacting
		&& app.ui.input().pressed().is_none()
		&& app.stage.lag.is_none()
		&& app.stage.motion.is_none()
		&& app.stage.drag.is_none()
		&& !super::tabbar::moving(app)
		&& !super::peek::is_open(app)
}

/// The next pane to warm up ([`Warming`]), in the order the window wants
/// screens ([`Session::sync_order`]: the current session's tabs nearest
/// the shown one first, then the other sessions'): one drawing a grid whose
/// screen came, which its tab lays out but which has not laid out since it
/// mounted, in a tab the stage does not show.
///
/// None on the phone client: a view stays once mounted, decoded pictures
/// included, so warming up would hold every chat of every host in the little
/// memory a phone gives an app.
fn cold(app: &Tern) -> Option<u64> {
	if super::phone::client(app) {
		return None;
	}
	let shown = shown(app).map(|t| t.id);
	let one = super::phone::on(app);
	let (order, _) = app.session.sync_order();
	order.into_iter().find(|&id| {
		let view = app.stage.pane(id);
		let tab = app.session.tab_of(id).map(|at| &app.session.tabs[at]);
		view.is_some_and(|v| !v.warm && v.body.grid_handle().is_some())
			&& app
				.session
				.pane(id)
				.is_some_and(|p| !p.hibernated && (p.term.is_some() || p.ended.is_some()))
			&& tab.is_some_and(|t| {
				Some(t.id) != shown && arrangement(t, one).0.iter().any(|(p, _)| *p == id)
			})
	})
}

/// Starts warming the next pane up ([`Warming`]) once one is due and the
/// window rests, laying it out for this frame ([`sync`]); true when it did.
/// While the user gives input, it looks again once the input may have
/// stopped.
fn warm(app: &mut Tern) -> bool {
	let now = app.ui.now;
	if app.stage.warming.is_some()
		|| now < app.stage.warm_at
		|| app
			.stage
			.panes
			.iter()
			.all(|v| v.warm || v.body.grid_handle().is_none())
	{
		return false;
	}
	app.stage.warm_at = now + WARM_GAP_MS;
	let Some(cell) = measured(app) else {
		return false;
	};
	let Some(pane) = cold(app) else {
		return false;
	};
	if !resting(app) {
		// Input stops without a frame; the rest (a press, motion, the
		// overview) ends with one, which looks again.
		if app.ui.frame_policy().interacting {
			app.ui.wake_at(now + stencil_window::INPUT_HOLD_MS);
		}
		return false;
	}
	tracing::debug!(pane, "pane warming up");
	if let Some(handle) = app.stage.grid_handle(pane) {
		handle.with_grid(&mut app.ui, |grid, doc| grid.adopt_cell(doc, cell));
	}
	app.stage.warming = Some(Warming { pane, tries: 0, frame: None });
	app.render_screens();
	true
}

/// Where the pane warming up ([`Warming`]) lays out out of sight, and the
/// look of its tab: its place there (`one`: on the phone, which lays a tab
/// out a pane at a time). A pane gone, whose tab shows, or which its tab no
/// longer lays out (zoomed away, popped out) ends its warm-up, as does the
/// overview opening (its darkroom lays hidden panes out itself).
fn warm_place(app: &mut Tern, one: bool) -> Option<(u64, Rect, Look)> {
	let pane = app.stage.warming?.pane;
	let shown = shown(app).map(|t| t.id);
	let placed = app
		.session
		.tab_of(pane)
		.map(|at| &app.session.tabs[at])
		.filter(|t| Some(t.id) != shown && !super::peek::is_open(app))
		.and_then(|t| {
			let (rects, _) = arrangement(t, one);
			let rect = rects.into_iter().find(|(id, _)| *id == pane)?.1;
			Some((rect, Look::of(app, Some(t))))
		});
	if let Some((rect, look)) = placed {
		Some((pane, rect, look))
	} else {
		end_warm(app);
		None
	}
}

/// Fits the pane warming up ([`Warming`]) where the frame laid it out, out
/// of sight, without resizing its program or telling it anything
/// ([`super::surface::refresh_hidden`], `cx` as for the panes shown). Its
/// views settled there, or out of tries, the warm-up ends; else the next
/// frame fits it again.
fn fit_warm(app: &mut Tern, cx: &super::surface::Cx) {
	let Some(mut w) = app.stage.warming else {
		return;
	};
	let frame = app.ui.frame_count();
	if w.frame.replace(frame) == Some(frame) {
		return;
	}
	let tab = app.session.tab_of(w.pane).map(|at| &app.session.tabs[at]);
	let look = Look::of(app, tab);
	let place = app.session.pane(w.pane).map(|p| app.session.place(p));
	let run_code = super::runs::here(&app.session, w.pane);
	let tags = app.session.chat_tags(w.pane);
	let checkout = app.session.shows_checkout(w.pane);
	let Tern { ui, session, stage, .. } = app;
	let settled = match (
		stage.grid_handle(w.pane),
		stage.surfaces_only_mut(w.pane),
		session.pane_mut(w.pane),
	) {
		(Some(handle), Some(views), Some(pane)) => {
			let label = pane.label();
			let caption = super::surface::caption(pane, &label);
			let me = super::surface::PaneCx {
				id: w.pane,
				dir: pane.dir.path.clone(),
				focused: look.typed == Some(w.pane),
				caption,
				place: place.as_ref(),
				run_code,
				attach: super::surface::attaches(pane),
				profile: &tags.profile,
				pull: tags.pull.as_ref(),
				git: tags.git.as_ref(),
				checkout,
			};
			handle
				.with_term(ui, pane.term.as_mut().or(pane.ended.as_mut()), |grid, doc, term| {
					term.is_none_or(|term| {
						super::surface::refresh_hidden(doc, grid, views, term, &me, cx)
					})
				})
				.unwrap_or(true)
		},
		_ => true,
	};
	w.tries += 1;
	app.stage.warming = Some(w);
	if settled || w.tries >= WARM_TRIES {
		end_warm(app);
	} else {
		let now = app.ui.now;
		app.ui.wake_at(now);
	}
}

/// Ends the warm-up under way ([`Warming`]): its pane goes back out of
/// sight, warm once it fitted there (else a later warm-up tries again), and
/// the next waits [`WARM_GAP_MS`].
fn end_warm(app: &mut Tern) {
	let Some(w) = app.stage.warming.take() else {
		return;
	};
	tracing::debug!(pane = w.pane, tries = w.tries, "pane warmed up");
	let due = app.ui.now + WARM_GAP_MS;
	app.stage.warm_at = due;
	app.ui.wake_at(due);
	let Some(view) = app.stage.pane_mut(w.pane) else {
		return;
	};
	view.warm |= w.tries > 0;
	let root = view.root;
	app.ui.remove_class(root, "still");
	retime_still(&mut app.ui, root);
}

/// The pane its program's composer shows as typed in: `focus`, unless a
/// press is just focusing it, or the keyboard of a touch client is down
/// ([`super::softkeys::may_focus`]) or comes up with the finger's press
/// under way ([`super::softkeys::engaging`]). A press keeps the composer
/// folded until it ends: unfolding grows the composer and moves the
/// transcript under the pointer, so the release would land beside what was
/// pressed (a block's Copy) and the click would miss it, and a hold would
/// open its menu over a composer on the move.
fn typed_in(app: &Tern, focus: Option<u64>) -> Option<u64> {
	let pressed = app
		.stage
		.pressed
		.filter(|_| app.ui.input().pressed().is_some());
	focus.filter(|&id| {
		pressed != Some(id) && super::softkeys::may_focus(app) && !super::softkeys::engaging(app)
	})
}

/// Evens out the active tab's splits once a block opened or closed in it
/// since it last showed, with Settings › Appearance › Panes › Balance splits
/// on ([`Settings::balance_splits`](crate::settings::Settings)). A tab first
/// seen (the window opening, a restored session) keeps its dividers.
fn balance(app: &mut Tern) {
	let Some((tab, count)) = app.session.tab().map(|t| (t.id, t.root.count())) else {
		return;
	};
	let before = app.stage.counts.insert(tab, count);
	if app.stage.counts.len() > app.session.tabs.len() {
		let tabs = &app.session.tabs;
		app.stage
			.counts
			.retain(|id, _| tabs.iter().any(|t| t.id == *id));
	}
	if app.session.settings.balance_splits && before.is_some_and(|n| n != count) {
		let floor = floor(app);
		app.session.equalize(tab, floor);
	}
}

/// A chat may print a banner first. Bound the wait for its first surface
/// without treating ordinary startup output as failure.
fn watch_chat_startup(ui: &mut stencil_ui::Document, root: NodeId, pane: &Pane) {
	const WAIT_MS: f64 = 30_000.0;
	if pane.watch_startup(ui.now + WAIT_MS) {
		let id = pane.id;
		ui.after_for(root, WAIT_MS, move |doc| {
			super::defer(doc, move |app| {
				app.stage.reclaim_terms(&mut app.session);
				let now = app.ui.now;
				if app
					.session
					.pane_mut(id)
					.is_some_and(|p| p.expire_startup(now))
				{
					app.render();
				}
			});
		});
	}
}

/// Syncs panes, layout, dividers, headers, cards and grids with the
/// session, and gives the focused pane keyboard focus.
fn sync(app: &mut Tern, change: Change) {
	let _span = tracing::trace_span!("stage_sync").entered();
	super::file::forget_removed_hosts(app);
	let full = change == Change::Full;
	let ripples = app.session.settings.ripples;
	let heading = std::mem::take(&mut app.stage.heading);
	sync_face(app);
	if full {
		balance(app);
		app.session.fit(floor(app));
		// The headers' git parts: read the directories now on screen.
		app.session.watch_git();
	}
	let alive: Vec<u64> = app.session.panes.iter().map(|p| p.id).collect();
	let tab = shown(app).cloned();
	// The phone shell shows a split tab a pane at a time: the focused one,
	// as a zoom would (its drawer lists the others). The session hears it:
	// what it announces depends on which panes are in sight.
	let one = super::phone::on(app);
	app.session.solo = one;
	let (rects, dividers) = tab.as_ref().map_or_default(|t| arrangement(t, one));
	// PiPs: which tree panes popped out, which PiPs docked (their entrance
	// is the PiP view's, from where they floated).
	let before: Vec<(u64, Rect)> = app.stage.laid.as_ref().map_or_default(|l| l.panes.clone());
	super::pip::note_popped(app, &before);
	let docked = super::pip::docked(app);
	let laid = tab.as_ref().map(|t| Laid {
		tab:      t.id,
		zoomed:   t.zoomed || one,
		panes:    rects.clone(),
		dividers: dividers
			.iter()
			.map(|d| (d.split, d.axis, d.at(t.root.ratio(d.split).unwrap_or(0.5))))
			.collect(),
	});
	// A new arrangement animates when it rearranges the same tab: a
	// rearrangement under way retargets (every pane glides on from where it
	// shows); anything else lands the one under way at once.
	let mut paths: Paths = Vec::new();
	let mut exits: Paths = Vec::new();
	let mut flying = None;
	let mut rearranged = false;
	let mut slid = false;
	let mut kind_ms = MOVE_MS;
	if laid != app.stage.laid {
		// A slide under way hands the next its tab where it stands (and
		// the Files pane it took away, still away: [`start_slide`]).
		let carried = app
			.stage
			.motion
			.as_ref()
			.and_then(|m| m.slide)
			.map(|s| s.at(app.ui.now));
		let same_tab = app.stage.drag.is_none()
			&& matches!((&app.stage.laid, &laid), (Some(old), Some(new)) if old.tab == new.tab);
		let retained = if same_tab && app.stage.motion.as_ref().is_some_and(|m| m.slide.is_none()) {
			let stage_root = app.stage.root();
			let mut motion = app.stage.motion.take();
			if let Some(timer) = motion.as_mut().and_then(|m| m.timer.take()) {
				app.ui.cancel_timer_for(stage_root, timer);
			}
			motion
		} else {
			end_motion(app);
			None
		};
		let before = app.stage.laid.take();
		// A tab leaving the stage keeps the frame it last showed as its
		// thumbnail: its panes paint once more, out of sight (`.still`).
		if let Some(old) = &before
			&& laid.as_ref().is_none_or(|new| new.tab != old.tab)
		{
			super::thumbs::take(app, old.tab, &old.panes);
		}
		if let (Some(old), Some(new)) = (&before, &laid)
			&& same_tab
		{
			// Zooming: the zoomed pane's place in the split, and which way.
			let zoom = (old.zoomed != new.zoomed)
				.then(|| {
					let (multi, single) = if new.zoomed { (old, new) } else { (new, old) };
					let focus = single.panes.first()?.0;
					multi
						.panes
						.iter()
						.find(|(id, _)| *id == focus)
						.map(|&(_, r)| (r, new.zoomed))
				})
				.flatten();
			(paths, exits) = plan(&old.panes, &new.panes, &alive, zoom);
			kind_ms = if old.zoomed != new.zoomed {
				ZOOM_MS
			} else if old.panes.len() != new.panes.len() {
				SPLIT_MS
			} else {
				MOVE_MS
			};
			// Panes still gliding from the motion under way glide on to
			// their places from where they show ([`present`]); a pane closed
			// on the way slides out of the box it is laid out in.
			if let Some(motion) = &retained {
				for &(id, to) in &new.panes {
					if motion.moving.contains(&id) && !paths.iter().any(|(p, _)| *p == id) {
						paths.push((id, Path::kept(to, to)));
					}
				}
				for (id, p) in &mut exits {
					if let Some(&(_, at)) = motion.held.iter().find(|(h, _)| h == id) {
						p.layout = at;
					}
				}
			}
			paths.retain(|(id, _)| !docked.contains(id));
			// A moved, swapped or dropped pane (the focused one) travels
			// over its neighbors. A resize (the same splits holding the same
			// panes, only the dividers moved) crosses nothing: every pane
			// stays glass.
			let resized = old
				.panes
				.iter()
				.map(|p| p.0)
				.eq(new.panes.iter().map(|p| p.0))
				&& old
					.dividers
					.iter()
					.map(|d| (d.0, d.1))
					.eq(new.dividers.iter().map(|d| (d.0, d.1)));
			if old.zoomed == new.zoomed && old.panes.len() == new.panes.len() && !resized {
				flying = tab
					.as_ref()
					.map(|t| t.focus)
					.filter(|f| paths.iter().any(|(id, _)| id == f));
			}
		} else if let (Some(old), Some(new)) = (&before, &laid)
			&& old.tab != new.tab
			&& let Some(sign) = slide_way(app, old, new, heading)
		{
			let w = app.ui.box_size(app.stage.root).w;
			if w > 0.0 {
				let (from, v) = heading
					.from
					.map(|x| (x, 0.0))
					.or(carried)
					.unwrap_or((0.0, 0.0));
				let (left, right) = columns(app);
				let to = -sign * (w + left + right);
				let slide = Slide { start: app.ui.now, from, to, v };
				let cards = app
					.session
					.tab_by_id(old.tab)
					.map_or_default(|t| t.plane_panes().collect());
				app.stage.motion = Some(Motion {
					held: old.panes.clone(),
					slide: Some(slide),
					cards,
					..Motion::default()
				});
				slid = true;
			}
		}
		app.stage.laid.clone_from(&laid);
		let size = app.ui.box_size(app.stage.root);
		present(app, retained.as_ref(), &mut paths, size);
		present(app, retained.as_ref(), &mut exits, size);
		rearranged = !paths.is_empty() || !exits.is_empty() || retained.is_some();
		if rearranged {
			let mut motion = retained.unwrap_or_default();
			motion.held = paths
				.iter()
				.filter(|(_, p)| p.layout != p.to)
				.map(|&(id, p)| (id, p.layout))
				.collect();
			app.stage.motion = Some(motion);
		}
	}
	let alive_set: HashSet<u64> = alive.iter().copied().collect();
	// A pane whose body another registration takes now retires its old view
	// before the new one mounts in the same pane below, never both: a
	// provisional file view once its host binds a more specific block, a
	// plugin pane gaining or losing its direct bundle.
	let replaced: Vec<u64> = app
		.stage
		.panes
		.iter()
		.filter_map(|view| {
			let pane = app.session.pane(view.id)?;
			let wanted = super::block::factory(&app.session, pane);
			let changed = match &view.body {
				BodyView::Registered(b) => wanted.is_none_or(|w| !std::ptr::eq(w, b.factory)),
				BodyView::Grid(..) => wanted.is_some_and(|w| std::ptr::eq(w, &super::replica::FACTORY)),
			};
			changed.then_some(view.id)
		})
		.collect();
	let keep_pane = |id| alive_set.contains(&id) && !replaced.contains(&id);
	app.stage.mounted.clone().detach_missing(app, keep_pane);
	let ui = &mut app.ui;
	let mut ghosts = Vec::new();
	app.stage.retain_panes(|v| {
		let keep = keep_pane(v.id);
		if !keep {
			// A closed pane's last frame stays to slide out.
			tracing::debug!(id = v.id, "pane view closed");
			if exits.iter().any(|(id, _)| *id == v.id) {
				ghosts.push((v.id, v.root));
			} else {
				// A pane holds a whole transcript or file: its nodes' storage
				// goes over the next frames, not inside this turn.
				ui.discard(v.root);
			}
		}
		keep
	});
	// A closed pane's surface views went without unmounting their slots.
	super::surface_media::keep_panes(app, &alive);
	for id in alive {
		if app.stage.pane_root(id).is_none() {
			mount_isolated(app, id);
		}
	}
	publish_edge_bars(app);
	sync_profiles(app);
	let empty = tab.is_none();
	app.ui.toggle_class(app.stage.root, "empty", empty);
	// `multi` and `lone` go on the panes shown (and the closed ones sliding
	// out), not the stage: a class on the stage would restyle every hidden
	// tab's panes whenever a split comes or goes.
	let mut look = Look::of(app, tab.as_ref());
	// The front summoned pane has the keys over the tab ([`super::summon`]).
	let front = app.session.summoned().first().copied();
	if front.is_some() {
		look.focus = front;
		look.typed = typed_in(app, front);
	}
	let warm = warm_place(app, one);
	let glimpse = tab.as_ref().and_then(|t| t.glimpse).map(|g| g.pane);
	let peeked = super::phone_peek::peeked(app);
	super::pip::plan(app);
	// What lies on the shown tab's Workplane shows where its camera says.
	let plane = super::workplane::plan(app, tab.as_ref());
	let on_workplane = tab.as_ref().is_some_and(
		|t| matches!(t.root, Node::Leaf(id) if app.session.pane(id).is_some_and(Pane::is_workplane)),
	);
	app.ui.toggle_class(app.stage.root, "wp", on_workplane);
	for &(_, root) in &ghosts {
		app.ui.toggle_class(root, "multi", look.multi);
		app.ui.toggle_class(root, "lone", look.lone);
	}
	let focus = tab.as_ref().map(|t| (t.id, look.focus.unwrap_or(t.focus)));
	let refocused = app.stage.focus != focus;
	hand_off_focus(app, focus, &rects);
	sync_dividers(app, &dividers, tab.as_ref().map(|t| &t.root));
	let held = app.stage.motion.as_ref().map_or_default(|m| m.held.clone());
	let sliding = app.stage.motion.as_ref().is_some_and(|m| m.slide.is_some());
	let held_cards = app
		.stage
		.motion
		.as_ref()
		.map_or_default(|m| m.cards.clone());
	let grid_style = GridStyle::of(&app.session.settings, one);
	let studio = super::shell::layout(app) == Some(crate::settings::Layout::Studio);
	let pacing = *FOCUS_PACE;
	let dim = app.session.settings.unfocused_dim;
	let shown = super::surface::Cx::of(app, true);
	let hidden = warm
		.is_some()
		.then(|| shown.hidden(super::surface::Hidden::Warm));
	let mut unfloated = Vec::new();
	// Panes that have waited on you long enough to wear the attention ring
	// while they show unfocused (the needs-you ladder, `inbox::RING_MS`).
	let now = app.ui.now;
	let ringing: Vec<u64> = app
		.stage
		.panes
		.iter()
		.map(|v| v.id)
		.filter(|&id| {
			app.needs
				.model
				.waiting_since(id)
				.is_some_and(|since| now - since >= super::inbox::RING_MS)
		})
		.collect();
	// The panes typing in the focused terminal reaches, which wear the mark.
	let broadcasting = super::broadcast::members(app);
	let Tern { ui, session, stage, pip, recorder, .. } = app;
	// The rows' room off the stage's foot, for what clears the home
	// indicator, and the unfocused panes' wash (stage.css).
	ui.style(stage.root)
		.var("--tn-pad-y", Length::Px(grid_style.options.padding.y))
		.var("--tn-dim", f32::from(dim) / 100.0);
	let window_focused = session.window_focused;
	let tick = stage.ticks;
	let in_tick = stage.in_tick;
	for view in &mut stage.panes {
		// A pane on its way out of sight (zooming in) shows until the
		// motion ends.
		let me = view.id;
		// In sight or not: its host may be back before it shows again.
		if let Some(pane) = session.pane_mut(me).filter(|p| p.keeps_text()) {
			let shown = pane.unsent_shown.take();
			if let Some(term) = pane.navigable_mut() {
				view.surfaces.drop_input(term, shown.as_ref(), ui.now);
			}
			pane.unsent_shown = shown;
		}
		let summoned = front == Some(me);
		let session_pip = session.is_pip(me);
		let floating = !summoned && (session_pip || pip.shows(me));
		let glimpsed = glimpse == Some(me);
		// Over the tab, undimmed and alone: the glimpse or the front
		// summoned pane.
		let standing = glimpsed || summoned;
		// A sheet or tile of the shown Workplane: its box is the plane's to
		// write ([`super::workplane::sync`]).
		let lying = plane.of(me).filter(|_| !glimpsed).copied();
		let placed =
			move |list: &[(u64, Rect)]| list.iter().find(|(id, _)| *id == me).map(|(_, r)| *r);
		// Where a pane in flight lands; `None` for one not in flight.
		let mut lands = None;
		let rect = if summoned {
			Some(super::summon::RECT)
		} else if glimpsed {
			Some(super::glimpse::RECT)
		} else if lying.is_some() || held_cards.contains(&me) {
			// A card of the shown plane, or of the one sliding out, which
			// keeps the box its Workplane last wrote.
			Some(crate::layout::FULL)
		} else if floating {
			pip.shows(me).then_some(crate::layout::FULL)
		} else if peeked == Some(me) {
			Some(crate::layout::FULL)
		} else {
			// A pane in flight stays laid out where its motion holds it.
			lands = placed(&held).and_then(|_| placed(&rects));
			placed(&held).or_else(|| placed(&rects))
		};
		// The pane warming up lays out at its place in its own tab, out of
		// sight, wearing that tab's look.
		let warming = warm.as_ref().filter(|(id, ..)| rect.is_none() && *id == me);
		let (rect, worn) = match warming {
			Some((_, r, warm_look)) => (Some(*r), warm_look),
			None => (rect, &look),
		};
		view.placed = rect.is_some();
		let visible = rect.is_some() && warming.is_none();
		ui.toggle_class(view.root, "off", !visible);
		if pacing {
			view
				.pace
				.set(ui, view.root, visible, worn.focus == Some(me));
		}
		// Park owns the pause on the body, not the root: phone watch and tab
		// thumbnails may independently pause the root during a recording.
		// Only the capture box toggles as a parked face is refreshed.
		let parked = rect.is_none() && session.parked(me);
		if ui.has_class(view.root, "pk-parked") != parked {
			ui.toggle_class(view.root, "pk-parked", parked);
			ui.toggle_class(view.inner, "sf-paused", parked);
		}
		if warming.is_some() {
			ui.add_class(view.root, "still");
		} else {
			view.warm |= rect.is_some();
		}
		retime_still(ui, view.root);
		let Some(r) = rect else {
			view.surfaces.leave();
			if let Some(pane) = session.pane_mut(view.id) {
				watch_chat_startup(ui, stage.root, pane);
				// A turn that ends out of sight marks the tab, not the
				// pane's edge once its tab shows.
				view.turns = pane.signals.turns;
				if let Some(term) = pane.term.as_mut() {
					super::surface::hide(&mut view.surfaces, term, ui.now);
				}
				super::tmux::hide(ui, &mut view.tmux, pane);
			}
			continue;
		};
		view.lets_go = None;
		// A sleeping pane coming into sight rebuilds its tail and dock from
		// what its daemon showed of it.
		if session
			.pane(me)
			.is_some_and(|p| p.hibernated && p.term.is_none())
		{
			session.hydrate_hibernated_pane(me);
		}
		// A wake that failed says so once; the frozen transcript stays.
		let wake_error = session.pane(me).and_then(|p| p.wake_error.as_deref());
		if wake_error.is_some() != view.wake_told {
			view.wake_told = wake_error.is_some();
			let toast = wake_error.map(|err| crate::session::Toast {
				level: stencil_kit::ToastLevel::Error,
				text:  tr!("stage.pane.wake_failed").into_owned(),
				sub:   err.to_owned(),
				pane:  Some(me),
			});
			if let Some(toast) = toast {
				session.out.toast(toast);
			}
		}
		// Its program's sleep, worn drained to grey.
		if let (Some(grid), Some(p)) = (view.body.grid_handle(), session.pane(me)) {
			let sleep = if p.waking {
				super::asleep::Sleep::Waking
			} else if p.hibernated {
				super::asleep::Sleep::Asleep
			} else {
				super::asleep::Sleep::Awake
			};
			view
				.asleep
				.sync(ui, view.root, grid.root(), sleep, now, visible);
		}
		// The tab sliding out keeps the look it last showed.
		if sliding && placed(&rects).is_none() && lying.is_none() {
			continue;
		}
		let on = worn.focus == Some(view.id);
		ui.toggle_class(view.root, "on", on);
		let reached = broadcasting.contains(&view.id);
		if ui.has_class(view.root, "broadcast") != reached {
			ui.toggle_class(view.root, "broadcast", reached);
			// Named with the chord that ends it, as it is now.
			if reached && let Some(mark) = view.bcast {
				ui.set_attr(mark, "title", Command::BroadcastInput.title());
			}
		}
		ui.toggle_class(view.root, "glimpse", glimpsed);
		ui.toggle_class(view.root, "terminal-glimpse", glimpsed && session.is_terminal_glimpse(me));
		ui.toggle_class(view.root, "summoned", summoned);
		ui.toggle_class(view.root, "sheet", lying.is_some_and(|p| !p.tile));
		ui.toggle_class(view.root, "tile", lying.is_some_and(|p| p.tile));
		if lying.is_some() {
			// A card on the plane: its own look, no split's, and no longer
			// the picture in picture it may have been.
			if ui.has_class(view.root, "pip") {
				unfloated.push((view.root, view.id));
			}
			ui.toggle_class(view.root, "dim", dim > 0 && !on);
			ui.toggle_class(view.root, "multi", false);
			ui.toggle_class(view.root, "lone", false);
			edges(ui, view.root, None);
		} else if floating {
			// Its box, classes and motion are the PiP view's.
			ui.toggle_class(view.root, "dim", false);
			ui.toggle_class(view.root, "multi", false);
			ui.toggle_class(view.root, "lone", false);
			edges(ui, view.root, None);
		} else {
			if ui.has_class(view.root, "pip") {
				unfloated.push((view.root, view.id));
			}
			let (x, y, w, h) = (r.x * 100.0, r.y * 100.0, r.w * 100.0, r.h * 100.0);
			ui.set_style(
				view.root,
				InlineStyle::new()
					.with(Property::Left, Length::Percent(x))
					.with(Property::Top, Length::Percent(y))
					.with(Property::Width, Length::Percent(w))
					.with(Property::Height, Length::Percent(h)),
			);
			let veiled = worn.multi || worn.pip_focused;
			ui.toggle_class(view.root, "dim", dim > 0 && veiled && !on && !standing);
			ui.toggle_class(view.root, "multi", worn.multi && !standing);
			ui.toggle_class(view.root, "lone", worn.lone && !standing);
			// Where it lands counts, not the box a motion holds it in (as
			// tall as it was and will be).
			edges(ui, view.root, Some(lands.unwrap_or(r)));
		}
		let git = session.git_of(view.id).cloned();
		let _ = view.meta.refresh(session, view.id);
		let grid = view.body.grid_handle().and_then(|handle| {
			if !pacing || warming.is_some() || view.pace.sample(ui.now, tick, in_tick) {
				if warming.is_none() {
					view.pace.deferred = false;
				}
				Some(handle)
			} else {
				view.pace.deferred = true;
				view.pace.wake(ui);
				None
			}
		});
		let wait = wait_of(session, view.id);
		let reconnects = session.retry_reconnects(view.id);
		let Some(pane) = session.pane_mut(view.id) else {
			continue;
		};
		watch_chat_startup(ui, stage.root, pane);
		// A card on a plane always wears its header, its handle; the
		// Workplane under them wears none, its tab names it.
		let headed = lying.is_some() || (!floating && worn.headed && !pane.is_workplane());
		ui.toggle_class(view.root, "headed", standing || headed);
		let mut meta = std::mem::take(&mut view.meta);
		if let Some(handle) = grid {
			let dir = std::mem::take(&mut meta.dir);
			let me = meta.pane_cx(view.id, worn.typed == Some(view.id), dir);
			let cx = if warming.is_some() {
				hidden.as_ref().unwrap_or(&shown)
			} else {
				&shown
			};
			handle.with_grid(ui, |grid, doc| {
				view.sync_grid(doc, grid, pane, &me, cx, Some(grid_style));
			});
			meta.dir = me.dir;
			if warming.is_none() {
				view.pace.follow(ui, false);
			}
		}
		let float = session_pip.then_some(pip.expanded_is(me));
		let zoomed = worn.zoomed && on && !session_pip;
		let lone = worn.lone && lying.is_none();
		sync_head(ui, view, pane, &meta.place, git, zoomed, lone, studio, float);
		let card = if one {
			Card::Phone { reconnects }
		} else {
			Card::Desktop
		};
		sync_card(ui, view, pane, &meta.place, card);
		view.meta = meta;
		sync_wait(ui, view.inner, wait);
		// A program drawing a live surface shows its own progress (omp's
		// composer takes the live tint): the bar steps aside.
		let own = pane
			.term
			.as_ref()
			.is_some_and(|t| view.surfaces.live(t).is_some());
		sync_progress(ui, view.inner, pane.progress().filter(|_| !own));
		// An agent's turn that ended where the user wasn't looking (not the
		// focused pane of the focused window) closes its edge ring; in sight,
		// the glow just fades. A new turn under the glow ends the ring. Out
		// of sight (warming up), it marks the tab, as for any hidden pane.
		if pane.signals.turns != view.turns {
			view.turns = pane.signals.turns;
			if !(on && window_focused) && warming.is_none() {
				finish(ui, view.root);
			}
		} else if pane.carly_working() {
			end_finish(ui, view.root);
		}
		ui.toggle_class(view.root, "working", pane.carly_working());
		ui.toggle_class(view.root, "zoomed", zoomed);
		let ringed = ringing.contains(&me) && !(on && window_focused);
		ui.toggle_class(view.root, "attn-waiting", ringed);
		// A bell rung out of sight ripples once the pane shows.
		if pane.signals.bells > view.bells && warming.is_none() {
			view.bells = pane.signals.bells;
			let cursor = pane
				.term
				.as_ref()
				.and_then(|t| t.screen().cursor())
				.and_then(|(row, col)| view.body.grid(ui)?.cell_rect(ui, row, col, 1))
				.map(|c| c.center());
			ripple(ui, view, Ripple::Bell, cursor, ripples);
		}
		// A recording's red edge (over the agent's glow) and its control.
		super::record::sync_pane(ui, view.root, &mut view.rec, me, session, recorder);
	}
	keep_whole(app);
	linger(app);
	reactive::through(app, Phase::Documents);
	super::quicklook::sync(app);
	if full {
		reactive::blocks(app);
		#[cfg(native)]
		crate::plugins::cx::cap::publish(app);
	}
	super::termlinks::sync(app);
	for (root, id) in unfloated {
		super::pip::unfloat(app, root, id);
	}
	let ms = if rearranged || !ghosts.is_empty() {
		start_motion(app, &paths, &exits, &ghosts, pane_glide(kind_ms), flying);
		kind_ms
	} else {
		0.0
	};
	if slid {
		start_slide(app);
	} else if app.stage.motion.as_ref().is_none_or(|m| m.slide.is_none()) {
		// No carousel under way: a Files pane a slide took away comes back.
		super::files::land(app);
	}
	super::pip::sync(app, (!paths.is_empty()).then_some(ms));
	super::glimpse::sync(app);
	super::summon::show(app);
	super::draft::sync(app);
	// A chrome control the keyboard moved to keeps the keys until another tab
	// or pane takes the focus: a shell reporting a job done must not take them.
	if refocused || !super::tabbar::keyed_on_chrome(app) {
		focus_grid(app);
	}
	// The find bar closes with its pane, now that the panes and `PiPs` are
	// placed: the tab bar, synced after the stage, reads whether it is open
	// (its Find tool's pressed look) and must never read a bar on its way out.
	find::sync(app);
}

/// Passes the focus stripe along when focus moves between two panes of the
/// split on screen (`now`: the tab and its focused pane): the old pane's
/// stripe drains toward the new pane as the new one's fills in from the
/// old one's side (`.was` on the old pane, `go-l`/`go-r`/`go-c` on both,
/// stage.css). A move mostly up or down shrinks the old stripe to its
/// middle as the new one grows from its own.
fn hand_off_focus(app: &mut Tern, now: Option<(u64, u64)>, rects: &[(u64, Rect)]) {
	let was = std::mem::replace(&mut app.stage.focus, now);
	let (Some((tab_was, from)), Some((tab, to))) = (was, now) else {
		return;
	};
	if tab != tab_was || from == to {
		return;
	}
	let at = |id: u64| rects.iter().find(|(p, _)| *p == id).map(|&(_, r)| r);
	let (Some(a), Some(b)) = (at(from), at(to)) else {
		return;
	};
	let (Some(old), Some(new)) = (app.stage.pane_root(from), app.stage.pane_root(to)) else {
		return;
	};
	let d = b.center() - a.center();
	let go = if d.x.abs() <= d.y.abs() {
		"go-c"
	} else if d.x > 0.0 {
		"go-r"
	} else {
		"go-l"
	};
	for view in &app.stage.panes {
		for class in HANDOFF {
			app.ui.remove_class(view.root, class);
		}
	}
	app.ui.add_class(old, "was");
	app.ui.add_class(old, go);
	app.ui.add_class(new, go);
	app.stage.handoffs += 1;
	let handoff = app.stage.handoffs;
	let stage_root = app.stage.root;
	app.ui.after_for(stage_root, HANDOFF_MS, move |doc| {
		super::defer(doc, move |app| {
			if app.stage.handoffs == handoff {
				for root in [old, new] {
					for class in HANDOFF {
						app.ui.remove_class(root, class);
					}
				}
			}
		});
	});
}

/// How each pane of a tab rearranged from `old` to `new` gets there
/// (`alive`: every open pane): the panes that moved or resized, new panes
/// from the edge of the pane they split, closed panes toward the edge of
/// the pane taking their space over. `zoom`: the zoomed pane's place in
/// the split and whether it zooms in; its siblings are pushed off the
/// edges as it grows (drawn from where they are, at their own size) and
/// come back the same way.
///
/// A pane that stays keeps its content to its moving top-left corner
/// (terminal text is anchored there), whether its box travels or glides
/// ([`Path::kept`]).
fn plan(
	old: &[(u64, Rect)],
	new: &[(u64, Rect)],
	alive: &[u64],
	zoom: Option<(Rect, bool)>,
) -> (Paths, Paths) {
	let near = |a: f32, b: f32| (a - b).abs() < EDGE_EPS;
	let same =
		|a: Rect, b: Rect| near(a.x, b.x) && near(a.y, b.y) && near(a.w, b.w) && near(a.h, b.h);
	let inside = |a: Rect, b: Rect| {
		a.x >= b.x - EDGE_EPS
			&& a.y >= b.y - EDGE_EPS
			&& a.x + a.w <= b.x + b.w + EDGE_EPS
			&& a.y + a.h <= b.y + b.h + EDGE_EPS
	};
	// The edge of `r` a new pane grows out of (`r` split into `n` and a
	// neighbor), or a closed pane `n` collapses into: `start` picks the
	// left/top edge. `None` when `n` isn't a side of `r`.
	let edge = |n: Rect, r: Rect| -> Option<(Rect, (Pin, Pin))> {
		if near(n.h, r.h) && n.w < r.w - EDGE_EPS {
			if near(n.x + n.w, r.x + r.w) {
				return Some((Rect { x: r.x + r.w, y: n.y, w: 0.0, h: n.h }, (Pin::Start, Pin::Start)));
			}
			if near(n.x, r.x) {
				return Some((Rect { x: r.x, y: n.y, w: 0.0, h: n.h }, (Pin::End, Pin::Start)));
			}
		}
		if near(n.w, r.w) && n.h < r.h - EDGE_EPS {
			if near(n.y + n.h, r.y + r.h) {
				return Some((Rect { x: n.x, y: r.y + r.h, w: n.w, h: 0.0 }, (Pin::Start, Pin::Start)));
			}
			if near(n.y, r.y) {
				return Some((Rect { x: n.x, y: r.y, w: n.w, h: 0.0 }, (Pin::Start, Pin::End)));
			}
		}
		None
	};
	let mut paths = Vec::new();
	// Zoom: the siblings, where they'd be with the zoomed pane's place
	// stretched over the whole tab, kept flush against it (pinned to the
	// edge that faces it).
	if let Some((f, zooming_in)) = zoom {
		let multi = if zooming_in { old } else { new };
		for &(id, s) in multi.iter().filter(|&&(_, s)| !same(s, f)) {
			let away = Rect::from_origin_size(
				(s.origin() - f.origin()) / Vec2::from(f.size()),
				s.size() / f.size(),
			);
			let facing = |before: bool| if before { Pin::End } else { Pin::Start };
			let pin = (facing(s.x + s.w <= f.x + EDGE_EPS), facing(s.y + s.h <= f.y + EDGE_EPS));
			let (from, to) = if zooming_in { (s, away) } else { (away, s) };
			paths.push((id, Path::reveal(from, to, s, pin)));
		}
	}
	for &(id, to) in new {
		if paths.iter().any(|(p, _)| *p == id) {
			continue;
		}
		let path = if let Some(&(_, from)) = old.iter().find(|(o, _)| *o == id) {
			if same(from, to) {
				continue;
			}
			Path::kept(from, to)
		} else {
			// A new pane rides in from the edge of the pane it split.
			let source = old
				.iter()
				.map(|&(_, r)| r)
				.filter(|&r| inside(to, r))
				.find_map(|r| edge(to, r));
			let Some((from, pin)) = source else {
				continue;
			};
			Path::reveal(from, to, to, pin)
		};
		paths.push((id, path));
	}
	let mut exits = Vec::new();
	for &(id, from) in old {
		if alive.contains(&id) || paths.iter().any(|(p, _)| *p == id) {
			continue;
		}
		// The neighbor that takes the space over grows away from the
		// edge the closed pane leaves by.
		let exit = new
			.iter()
			.map(|&(_, r)| r)
			.filter(|&r| inside(from, r))
			.find_map(|r| edge(from, r));
		if let Some((to, pin)) = exit {
			exits.push((id, Path::reveal(from, to, from, pin)));
		}
	}
	(paths, exits)
}

/// Starts (or retargets) a rearrangement on `spring`: every pane on its
/// [`Path`], the closed panes' `ghosts` sliding out and the dividers
/// traveling with the panes after them, `flying` (the pane moved) over the
/// rest; [`end_motion`] when the last lands. Returns how long that takes
/// (ms).
fn start_motion(
	app: &mut Tern,
	paths: &[(u64, Path)],
	exits: &[(u64, Path)],
	ghosts: &[(u64, NodeId)],
	spring: Glide,
	flying: Option<u64>,
) -> f64 {
	// The stage's own box, as last laid out: a rearrangement doesn't change
	// it, so the key's frame lays the panes out once, in its own pass,
	// rather than here as well (a grow from the Files pane's room measured
	// the stage already, [`grow_from`]).
	let (w, h) = {
		let size = app.ui.box_size(app.stage.root);
		(size.w, size.h)
	};
	if w <= 0.0 || h <= 0.0 {
		end_motion(app);
		return 0.0;
	}
	let px =
		|r: Rect| Rect::from_origin_size(r.origin() * Vec2::new(w, h), r.size() * Size::new(w, h));
	let go = |doc: &mut Document, root: NodeId, p: &Path| {
		glide(doc, root, px(p.layout), px(p.from), px(p.to), spring.pin(p.pin.0, p.pin.1))
	};
	let mut anims = Vec::new();
	let mut span = 0.0_f64;
	// Only the pane moved crosses others: it rides above them lifted, as
	// does one the motion this retargets still carries. Every other path
	// keeps an edge with its neighbors' (a split, a close, zoom).
	let raised = flying.and_then(|id| app.stage.pane_root(id));
	let was = app
		.stage
		.motion
		.as_mut()
		.map_or_default(|m| std::mem::take(&mut m.lifted));
	let mut lifted = Vec::new();
	let mut glides = Vec::new();
	let mut travels = Vec::new();
	for (id, p) in paths {
		let Some(root) = app.stage.pane_root(*id) else {
			continue;
		};
		let travels_box = p.travels_box(|| {
			app.session
				.pane(*id)
				.and_then(|pane| pane.term.as_ref())
				.is_some_and(|term| term.screen().alt_screen())
		});
		// What moved it before goes (sampled already, [`present`]): a
		// travel's box, a glide's transform and crop.
		let before = app
			.stage
			.motion
			.as_mut()
			.map(|m| (m.travels.remove(id), m.glides.remove(id)));
		if let Some((was_travel, was_glide)) = before {
			if let Some(t) = was_travel {
				app.ui.anim_cancel(t.anim);
			}
			// A glide carries on from where it shows itself, unless the
			// pane now travels its box.
			if let Some(anim) = was_glide.filter(|_| travels_box) {
				app.ui.anim_cancel(anim);
			}
		}
		if travels_box {
			let (t, ms) = travel(&mut app.ui, root, p, spring.spring, Size::new(w, h));
			anims.push(t.anim);
			span = span.max(ms);
			travels.push((*id, t));
		} else {
			let (anim, ms) = go(&mut app.ui, root, p);
			anims.push(anim);
			span = span.max(ms);
			glides.push((*id, anim));
		}
		if Some(root) == raised || was.contains(&root) {
			lifted.push(root);
		}
	}
	let mut gone = Vec::new();
	for &(id, root) in ghosts {
		if let Some((_, p)) = exits.iter().find(|(e, _)| *e == id) {
			app.ui.add_class(root, "leaving");
			let (anim, ms) = go(&mut app.ui, root, p);
			anims.push(anim);
			span = span.max(ms);
			gone.push(root);
		}
	}
	// A divider sits on the leading edge of the pane after it: it starts
	// where that pane's rectangle shows. One still traveling from a motion
	// under way glides on from where it shows.
	let laid = app
		.stage
		.laid
		.as_ref()
		.map_or(&[][..], |laid| laid.dividers.as_slice());
	for &(split, axis, at) in laid {
		let Some(node) = app
			.ui
			.children(app.stage.root)
			.iter()
			.copied()
			.find(|&node| {
				app.ui
					.component_state::<Grip>(node)
					.is_some_and(|d| d.split == split)
			})
		else {
			continue;
		};
		let after = paths.iter().find(|(_, p)| match axis {
			Axis::Row => (p.to.x - at).abs() < EDGE_EPS,
			Axis::Column => (p.to.y - at).abs() < EDGE_EPS,
		});
		if after.is_none() && presented(&app.ui, node).is_none() {
			continue;
		}
		// Its place along the stage in stage px (one space for every glide
		// of it), at a unit size: it only travels.
		let place = |along: f32| match axis {
			Axis::Row => Rect::new(along * w, 0.0, 1.0, 1.0),
			Axis::Column => Rect::new(0.0, along * h, 1.0, 1.0),
		};
		let to = place(at);
		let from = after.map_or(to, |(_, p)| {
			place(match axis {
				Axis::Row => p.from.x,
				Axis::Column => p.from.y,
			})
		});
		let (anim, ms) = glide(&mut app.ui, node, to, from, to, spring);
		anims.push(anim);
		span = span.max(ms);
	}
	let stage_root = app.stage.root;
	let timer = app.ui.after_for(stage_root, span, |doc| {
		super::defer(doc, |app| {
			end_motion(app);
			app.render();
		});
	});
	// A retargeted motion's lifted pane that no longer moves comes down.
	for &root in was.iter().filter(|r| !lifted.contains(r)) {
		if app.ui.contains(root) {
			app.ui.remove_class(root, "flying");
		}
	}
	for &root in &lifted {
		app.ui.add_class(root, "flying");
	}
	let motion = app.stage.motion.get_or_insert_default();
	motion.lifted = lifted;
	motion.anims.extend(anims);
	motion.glides.extend(glides);
	motion.travels.extend(travels);
	motion.ghosts.extend(gone);
	motion.moving = paths.iter().map(|&(id, _)| id).collect();
	motion.timer = Some(timer);
	span
}

/// Takes each of `paths`' `from` and speed from where its pane shows now,
/// while `motion` (the one under way) moves it: its box's travel
/// ([`Travel::at`]) or its glide ([`presented`], stage px into fractions).
/// A change during a motion carries on from there, at the speed it had.
/// A pane that stays ([`Path::kept`]) then grows, moves or shrinks from
/// where it shows. `size` is the stage's box the motion under way set off
/// in (its glides' px are fractions of it).
fn present(app: &Tern, motion: Option<&Motion>, paths: &mut Paths, size: Size) {
	if size.w <= 0.0 || size.h <= 0.0 {
		return;
	}
	for (id, p) in paths.iter_mut() {
		let travel = motion.and_then(|m| m.travels.get(id));
		let shown = match travel {
			Some(t) => Some(t.at(app.ui.now)),
			None => app
				.stage
				.pane_root(*id)
				.and_then(|root| presented(&app.ui, root))
				.map(|s| {
					let r = s.rect;
					let (w, h) = (f64::from(size.w), f64::from(size.h));
					let [vx, vy, vw, vh] = s.velocity;
					(Rect::new(r.x / size.w, r.y / size.h, r.w / size.w, r.h / size.h), [
						vx / w,
						vy / h,
						vw / w,
						vh / h,
					])
				}),
		};
		let Some((from, v)) = shown else {
			continue;
		};
		*p = if p.fit {
			Path { v, ..Path::kept(from, p.to) }
		} else {
			Path { from, v, ..*p }
		};
	}
}

/// Has pane `root`'s box itself travel `path` (fractions of a stage of
/// `size` px) on `spring`, from its speed: `left`/`top`/`width`/`height`
/// keyframes, one per 120 Hz frame, until the spring is within half a
/// pixel of rest and all but still (so the last step is under half a
/// pixel), the last exactly `path.to`. Full-screen programs follow the box;
/// shell grids wait for it to settle ([`fit`]). Returns the travel and how
/// long it plays (ms).
fn travel(
	doc: &mut Document,
	root: NodeId,
	path: &Path,
	spring: SpringParams,
	size: Size,
) -> (Travel, f64) {
	let (from, to) = (path.from, path.to);
	let x0 = [from.x - to.x, from.y - to.y, from.w - to.w, from.h - to.h].map(f64::from);
	let px = [size.w, size.h, size.w, size.h].map(f64::from);
	let end = (0..4)
		.map(|i| spring.settle_time(x0[i] * px[i], path.v[i] * px[i], SAMPLE_HZ))
		.fold(0.0, f64::max);
	#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "≤ 2 s of frames")]
	let n = (end * SAMPLE_HZ).ceil().max(1.0) as usize;
	let pct = |v: f64| Length::Percent(((v * 100.0 * 10_000.0).round() / 10_000.0) as f32);
	let frame = |r: [f64; 4]| {
		Keyframe::new()
			.set(Property::Left, pct(r[0]))
			.set(Property::Top, pct(r[1]))
			.set(Property::Width, pct(r[2]))
			.set(Property::Height, pct(r[3]))
	};
	let target = [to.x, to.y, to.w, to.h].map(f64::from);
	let mut keys = Vec::with_capacity(n + 1);
	for i in 0..n {
		#[expect(clippy::cast_precision_loss, reason = "small frame counts")]
		let t = i as f64 / SAMPLE_HZ;
		let mut r = target;
		for (k, at) in r.iter_mut().enumerate() {
			*at += spring.eval(x0[k], path.v[k], t).0;
		}
		keys.push(frame(r));
	}
	keys.push(frame(target));
	#[expect(clippy::cast_precision_loss, reason = "small frame counts")]
	let ms = n as f64 / SAMPLE_HZ * 1000.0;
	let anim = doc.animate(root, keys, timing(ms, TimingFunction::Linear, Fill::Forwards));
	(Travel { anim, to, x0, v0: path.v, start: doc.now, spring }, ms)
}

/// Starts the tab switch's [`Slide`] that [`sync`] set up: the tab leaving
/// (the held panes and the Files pane, [`super::files::depart`]) and the
/// tab shown travel together, clipped to the stage, the Files pane's and
/// the Agent Inspector's room (the tab column stays clear, the inspector
/// stays in place over the panes passing under it); [`end_motion`] when it
/// ends, and the Files pane lands ([`super::files::land`]).
fn start_slide(app: &mut Tern) {
	let Some(motion) = &app.stage.motion else {
		return;
	};
	let Some(slide) = motion.slide else {
		return;
	};
	let roots = |panes: &[(u64, Rect)]| -> Vec<NodeId> {
		panes
			.iter()
			.filter_map(|&(id, _)| app.stage.pane_root(id))
			.collect()
	};
	let leaving = roots(&motion.held);
	let coming = roots(
		app.stage
			.laid
			.as_ref()
			.map_or_default(|l| l.panes.as_slice()),
	);
	// What lies on either tab's plane slides with it.
	let leaving_cards: Vec<NodeId> = motion
		.cards
		.iter()
		.filter_map(|&id| app.stage.pane_root(id))
		.collect();
	let coming_cards: Vec<NodeId> = app.session.tab().map_or_default(|t| {
		t.plane_panes()
			.filter_map(|id| app.stage.pane_root(id))
			.collect()
	});
	let files = super::files::depart(app);
	// The tab coming in on the panes' spring from where it stands and how
	// fast it moved (a switch during a slide), a keyframe per 120 Hz frame
	// played linearly; the tab leaving keeps a tab ahead of it.
	let spring = slide_spring();
	let (x0, v0) = (f64::from(slide.from - slide.to), slide.v);
	let settle = spring.settle_time(x0, v0, SAMPLE_HZ);
	#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "≤ 2 s of frames")]
	let samples = (settle * SAMPLE_HZ).ceil().max(1.0) as usize;
	#[expect(clippy::cast_precision_loss, reason = "small frame counts")]
	let curve: Vec<f64> = (0..samples)
		.map(|i| spring.eval(x0, v0, i as f64 / SAMPLE_HZ).0)
		.chain([0.0])
		.collect();
	#[expect(clippy::cast_precision_loss, reason = "small frame counts")]
	let ms = samples as f64 / SAMPLE_HZ * 1000.0;
	let t = timing(ms, TimingFunction::Linear, Fill::Both);
	let go = |doc: &mut Document, node: NodeId, base: f32| {
		let at = |x: &f64| {
			Keyframe::new().set(Property::Transform, Transform::translate(f64::from(base) + x, 0.0))
		};
		doc.animate(node, curve.iter().map(at).collect(), t)
	};
	// A card wears its plane's zoom as its transform: it slides by its
	// `translate`, which carries that along.
	let go_card = |doc: &mut Document, node: NodeId, base: f32| {
		let at = |x: &f64| {
			Keyframe::new().set(Property::Translate, Transform::translate(f64::from(base) + x, 0.0))
		};
		doc.animate(node, curve.iter().map(at).collect(), t)
	};
	let mut anims =
		Vec::with_capacity(leaving.len() + coming.len() + leaving_cards.len() + coming_cards.len());
	for node in leaving.into_iter().chain(files) {
		anims.push(go(&mut app.ui, node, slide.to));
	}
	for node in coming {
		anims.push(go(&mut app.ui, node, 0.0));
	}
	for node in leaving_cards {
		anims.push(go_card(&mut app.ui, node, slide.to));
	}
	for node in coming_cards {
		anims.push(go_card(&mut app.ui, node, 0.0));
	}
	let (left, right) = columns(app);
	let clip = InsetRect {
		top:    Length::ZERO,
		right:  Length::Px(-right),
		bottom: Length::ZERO,
		left:   Length::Px(-left),
		radii:  InsetRect::SQUARE,
	};
	app.ui.style(app.stage.root).set(Property::ClipPath, clip);
	let stage_root = app.stage.root;
	let timer = app.ui.after_for(stage_root, ms, |doc| {
		super::defer(doc, |app| {
			end_motion(app);
			super::files::land(app);
			app.render();
		});
	});
	if let Some(motion) = &mut app.stage.motion {
		motion.anims = anims;
		motion.timer = Some(timer);
	}
}

/// The room (px) the columns beside the stage take at its left and right:
/// the Files pane on its side, the Agent Inspector at the right.
fn columns(app: &Tern) -> (f32, f32) {
	let (left, right) = super::files::room(app);
	(left, right + super::inspector_dock::room(app))
}

/// Gives the columns beside the stage their room as its margins, one beyond
/// the other; each column calls it as its own room changes.
///
/// Margins, not custom properties: a custom property changing on the stage
/// restyles every element under it (the columns and the terminals included),
/// a margin restyles the stage alone.
pub fn make_room(app: &mut Tern) {
	let (left, right) = columns(app);
	app.ui
		.style(app.stage.root)
		.set(Property::MarginLeft, left)
		.set(Property::MarginRight, right);
	super::files::stand_past(app, super::inspector_dock::room(app));
}

/// Moves the panes on screen out of the stage's old box `was` (viewport
/// px) into the one it now has, over `ms` ([`glide_spring`]).
///
/// The Files pane took its room or gave it back. Beside a split's new
/// pane, each pane gives way, its box traveling. Into a closed neighbor's
/// room, shell grids take their new size once and are uncovered from where
/// they stood; full-screen programs follow the traveling box instead.
/// The dividers travel with them. A rearrangement under way lands first,
/// the panes setting off from where it showed them (a slide turning
/// around); [`end_motion`] lands this one.
pub fn resize_from(app: &mut Tern, was: gfx::Rect, ms: f64) {
	let now = app.ui.rect(app.stage.root).raw();
	if was == now {
		return;
	}
	// Where each pane shows in the old box: its place there, or where a
	// resize under way has it (one turning around).
	let mut paths: Paths = app.stage.laid.as_ref().map_or_default(|laid| {
		laid
			.panes
			.iter()
			.map(|&(id, to)| (id, Path::kept(to, to)))
			.collect()
	});
	present(app, app.stage.motion.as_ref(), &mut paths, was.size());
	end_motion(app);
	if paths.is_empty() || now.w <= 0.0 || now.h <= 0.0 {
		return;
	}
	// The same, in fractions of the stage now. From rest, as the Files
	// pane's slide beside them, so their edges stay together.
	let scale = Vec2::from(was.size()) / Vec2::from(now.size());
	let off = (was.origin() - now.origin()) / Vec2::from(now.size());
	for (_, p) in &mut paths {
		let from =
			Rect::from_origin_size(off + p.from.origin() * scale, p.from.size() * Size::from(scale));
		*p = Path::kept(from, p.to);
	}
	start_motion(app, &paths, &[], &[], pane_glide(ms), None);
}

/// The spring [`resize_from`] moves the panes on over `ms`, as stiffness
/// and damping: the Files pane's slide rides it beside them, so its edge
/// and theirs stay together.
pub fn glide_spring(ms: f64) -> (f64, f64) {
	let SpringParams { k, c } = pane_glide(ms).spring;
	(k, c)
}

/// What sets a pane's ripple off ([`ripple`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ripple {
	/// Its program rang the bell: the edge flash, and the terminal ripples
	/// from its cursor.
	Bell,
	/// Files dropped onto its terminal: a smaller ripple from the drop.
	Drop,
}

impl Ripple {
	/// The `.tn-body` class running it (stage.css).
	const fn class(self) -> &'static str {
		match self {
			Self::Bell => "rip-bell",
			Self::Drop => "rip-drop",
		}
	}

	/// How long it runs (ms).
	const fn ms(self) -> f64 {
		match self {
			Self::Bell => BELL_MS,
			Self::Drop => DROP_MS,
		}
	}
}

/// Per-pane effect timers stored on `.tn-pane`.
#[derive(Default)]
struct PaneEffects {
	ripple: Option<TimerId>,
	finish: Option<TimerId>,
}

fn set_ripple_timer(doc: &mut stencil_ui::Document, root: NodeId, timer: Option<TimerId>) {
	if let Some(effects) = doc.state_mut::<PaneEffects>(root) {
		effects.ripple = timer;
	} else if let Some(t) = timer {
		doc.set_state(root, PaneEffects { ripple: Some(t), finish: None });
	}
}

fn set_finish_timer(doc: &mut stencil_ui::Document, root: NodeId, timer: Option<TimerId>) {
	if let Some(effects) = doc.state_mut::<PaneEffects>(root) {
		effects.finish = timer;
	} else if let Some(t) = timer {
		doc.set_state(root, PaneEffects { ripple: None, finish: Some(t) });
	}
}

/// Ripples `view`'s terminal from viewport point `at` (`None`: the body's
/// middle) for `kind` as hard as `ripples` lets it, restarting one under
/// way; a bell also flashes the pane's edge, the whole of it in a pane with
/// no grid. The center goes in as `--tn-rx`/`--tn-ry` on `.tn-body`, and
/// [`Ripples::Subtle`] adds `.rip-soft`; one timer takes classes and center
/// away. A bell below [`Ripples::Full`] is the flash alone.
fn ripple(
	doc: &mut stencil_ui::Document,
	view: &PaneView,
	kind: Ripple,
	at: Option<Vec2>,
	ripples: Ripples,
) {
	let root = view.root;
	let inner = view.inner;
	let has_grid = view.body.grid_handle().is_some();
	let restarting = doc
		.state::<PaneEffects>(root)
		.and_then(|e| e.ripple)
		.is_some();
	end_ripple(doc, root, inner);
	let distort = has_grid
		&& match ripples {
			Ripples::Off => false,
			Ripples::Subtle => kind == Ripple::Drop,
			Ripples::Full => true,
		};
	let ms = if distort { kind.ms() } else { FLASH_MS };
	let apply = move |doc: &mut stencil_ui::Document| {
		if kind == Ripple::Bell {
			doc.add_class(root, "bell");
		}
		if distort {
			let b = doc.rect(inner).raw();
			let at = at.unwrap_or_else(|| b.center());
			doc.style(inner)
				.var("--tn-rx", Length::Px(at.x - b.x))
				.var("--tn-ry", Length::Px(at.y - b.y));
			doc.add_class(inner, kind.class());
			doc.toggle_class(inner, "rip-soft", ripples == Ripples::Subtle);
		}
		let timer = doc.after_for(root, ms, move |doc| {
			end_ripple(doc, root, inner);
		});
		set_ripple_timer(doc, root, Some(timer));
	};
	if restarting {
		// Defer one turn so the removed classes settle before re-adding them.
		let timer = doc.after_for(root, 0.0, apply);
		set_ripple_timer(doc, root, Some(timer));
	} else {
		apply(doc);
	}
}

/// Makes the close button at the end of a block's own toolbar close pane
/// `id` as the header's does. Where the header shows, the toolbar button
/// hides (`.tn-bar-x` in shell.css).
pub(super) fn closes(doc: &mut Document, button: NodeId, id: u64) {
	doc.add_class(button, "tn-bar-x");
	doc.on_event(button, EventKind::PointerDown, |_, ev| ev.stop());
	doc.on_event(button, EventKind::Click, move |doc, _| {
		super::defer(doc, move |app| {
			super::guard::close(app, super::guard::Target::Pane(id));
		});
	});
}

/// Closes `root`'s edge ring: its agent finished a turn (stage.css
/// `.tn-pane.finished`), restarting one under way; a timer takes it away.
fn finish(doc: &mut stencil_ui::Document, root: NodeId) {
	let restarting = doc
		.state::<PaneEffects>(root)
		.and_then(|e| e.finish)
		.is_some();
	end_finish(doc, root);
	let apply = move |doc: &mut stencil_ui::Document| {
		doc.add_class(root, "finished");
		let timer = doc.after_for(root, FINISH_MS, move |doc| {
			end_finish(doc, root);
		});
		set_finish_timer(doc, root, Some(timer));
	};
	if restarting {
		// Defer one turn so the removed class settles before re-adding it.
		let timer = doc.after_for(root, 0.0, apply);
		set_finish_timer(doc, root, Some(timer));
	} else {
		apply(doc);
	}
}

/// Takes `root`'s finished turn's ring away early.
fn end_finish(doc: &mut stencil_ui::Document, root: NodeId) {
	if let Some(timer) = doc
		.state_mut::<PaneEffects>(root)
		.and_then(|e| e.finish.take())
	{
		doc.cancel_timer_for(root, timer);
	}
	doc.remove_class(root, "finished");
}

/// Takes `root`'s ripple and bell flash away.
fn end_ripple(doc: &mut stencil_ui::Document, root: NodeId, inner: NodeId) {
	if let Some(timer) = doc
		.state_mut::<PaneEffects>(root)
		.and_then(|e| e.ripple.take())
	{
		doc.cancel_timer_for(root, timer);
	}
	doc.remove_class(root, "bell");
	for class in [Ripple::Bell.class(), Ripple::Drop.class(), "rip-soft"] {
		doc.remove_class(inner, class);
	}
	doc.style(inner).clear_var("--tn-rx").clear_var("--tn-ry");
}

/// Ripples pane `id`'s terminal from viewport point (`x`, `y`), where
/// files dropped onto it went in ([`super::files::drag`]); with
/// [`Ripples::Off`] nothing happens, so a bell's flash under way stays.
pub fn drop_ripple(app: &mut Tern, id: u64, x: f32, y: f32) {
	let Tern { ui, stage, session, .. } = app;
	let ripples = session.settings.ripples;
	if ripples == Ripples::Off {
		return;
	}
	if let Some(view) = stage.pane_mut(id) {
		ripple(ui, view, Ripple::Drop, Some(Vec2::new(x, y)), ripples);
	}
}

/// Lands the rearrangement under way: the held panes take their new boxes
/// at the next sync, the ghosts go, the animations end.
pub fn end_motion(app: &mut Tern) {
	let Some(motion) = app.stage.motion.take() else {
		return;
	};
	let stage_root = app.stage.root();
	if let Some(timer) = motion.timer {
		app.ui.cancel_timer_for(stage_root, timer);
	}
	for anim in motion.anims {
		app.ui.anim_cancel(anim);
	}
	for root in motion.lifted {
		if app.ui.contains(root) {
			app.ui.remove_class(root, "flying");
		}
	}
	for ghost in motion.ghosts {
		app.ui.discard(ghost);
	}
	if motion.slide.is_some() {
		app.ui.style(app.stage.root).clear(Property::ClipPath);
	}
}

/// Marks the stage's edges pane `root` reaches where it lands (`at`, in
/// fractions of the stage; `None`: none, off the split): `.edge-l`,
/// `.edge-t`, `.edge-r` and `.foot`. A card's corners round there only,
/// square between two panes (`style.css`), and the dock layout runs a pane's
/// wash on down under the dock from the foot (`dock.css`).
fn edges(doc: &mut Document, root: NodeId, at: Option<Rect>) {
	let reach = |f: fn(Rect) -> bool| at.is_some_and(f);
	doc.toggle_class(root, "edge-l", reach(|r| r.x < 1e-3));
	doc.toggle_class(root, "edge-t", reach(|r| r.y < 1e-3));
	doc.toggle_class(root, "edge-r", reach(|r| r.x + r.w > 1.0 - 1e-3));
	doc.toggle_class(root, "foot", reach(|r| r.y + r.h > 1.0 - 1e-3));
}

/// Every split owns its grip, including pointer capture and motion. The
/// adjacent pane mounts and departing ghosts aren't part of this key scope.
fn sync_dividers(app: &mut Tern, dividers: &[Divider], root: Option<&Node>) {
	let stage = app.stage.root;
	if let Some(drag) = app
		.stage
		.drag
		.take_if(|drag| !dividers.iter().any(|d| d.split == drag.divider.split))
	{
		drag_finish(app, drag);
	}
	let grips = dividers
		.iter()
		.map(|d| (*d, root.and_then(|r| r.ratio(d.split)).unwrap_or(0.5)));
	ui!(patch &mut app.ui, stage =>
		<div>
			for (d, ratio) in grips, key = d.split {
				<Grip props={(d, ratio)} memo={(d, ratio, stencil_i18n::revision())}/>
			}
		</div>
	);
}

struct Grip;

impl RetainedComponent for Grip {
	type Action = std::convert::Infallible;
	type Props<'a> = (Divider, f32);
	type State = Divider;

	fn mount(doc: &mut Document, parent: NodeId, props: (Divider, f32)) -> (NodeId, Divider) {
		let node = doc.create(Tag::Div);
		doc.append(parent, node);
		// Web pages leave the grip's sliver live instead of blurring it.
		doc.set_native_hole(node, true);
		let mut divider = props.0;
		Self::patch(doc, node, &mut divider, props);
		(node, divider)
	}

	fn patch(doc: &mut Document, node: NodeId, divider: &mut Divider, (d, ratio): (Divider, f32)) {
		*divider = d;
		let split = d.split;
		ui!(patch doc, node =>
			<div class="tn-div" class:row={d.axis == Axis::Row} class:col={d.axis == Axis::Column}
				title={tr!("stage.stage.drag_to_resize_double_click_to_even")}
				on:pointerdown={|doc, ev| {
					if ev.button != stencil_ui::PointerButton::Primary {
						return;
					}
					ev.prevent();
					ev.stop();
					let current = ev.current;
					doc.set_pointer_capture(current);
					super::defer_tracked(doc, move |app| drag_start(app, current));
				}}
				on:pointermove={|doc, ev| {
					if doc.input().pressed() == Some(stencil_ui::PointerButton::Primary) {
						let (current, x, y) = (ev.current, ev.x, ev.y);
						super::defer_tracked(doc, move |app| drag_move(app, current, x, y));
					}
				}}
				on:pointerup={|doc, ev| {
					if ev.button == stencil_ui::PointerButton::Primary {
						release_grip(doc, ev);
					}
				}}
				on:pointercancel={|doc, ev| release_grip(doc, ev)}
				on:lostpointercapture={|doc, ev| release_grip(doc, ev)}
				on:dblclick={move |doc, _| super::defer_tracked(doc, move |app| {
					let floor = floor(app);
					if app.session.by_hand(|s| {
						if let Some(id) = s.tab().map(|t| t.id) {
							s.set_tab_ratio(id, split, 0.5, floor);
						}
					}) {
						app.edited();
					}
				})}/>
		);
		let at = d.at(ratio) * 100.0;
		let a = d.area;
		let style = match d.axis {
			Axis::Row => InlineStyle::new()
				.with(Property::Left, Length::Percent(at))
				.with(Property::Top, Length::Percent(a.y * 100.0))
				.with(Property::Height, Length::Percent(a.h * 100.0)),
			Axis::Column => InlineStyle::new()
				.with(Property::Top, Length::Percent(at))
				.with(Property::Left, Length::Percent(a.x * 100.0))
				.with(Property::Width, Length::Percent(a.w * 100.0)),
		};
		doc.set_style(node, style);
	}
}

fn release_grip(doc: &mut Document, event: &mut Event) {
	let current = event.current;
	super::defer_tracked(doc, move |app| drag_end(app, current));
}

/// The smallest pane as a [`Floor`] of the stage at its last layout.
///
/// [`MIN_COLS`] by [`MIN_ROWS`] cells of the focused grid's measure (else
/// any grid's) plus the tallest header the active tab's panes show; none
/// before a grid measured its cell or the stage was laid out.
pub fn floor(app: &Tern) -> Floor {
	let Some(cell) = cell(app) else {
		return Floor::NONE;
	};
	let tab = app.session.tab();
	let head = app
		.stage
		.panes
		.iter()
		.filter(|v| tab.is_some_and(|t| t.root.contains(v.id)))
		.filter_map(|v| resolve(&app.ui, v.root, Slot::Header))
		.map(|bar| app.ui.box_size(bar).h)
		.fold(0.0, f32::max);
	let gfx::Size { w, h } = app.ui.box_size(app.stage.root);
	Floor::new(
		gfx::Size::new(MIN_COLS * cell.w, MIN_ROWS.mul_add(cell.h, head)),
		gfx::Size::new(w, h),
	)
}

/// Makes room for panes at their floor before their grids follow layout.
pub fn fit_floor(app: &mut Tern) {
	if app.session.fit(floor(app)) {
		app.render_screens();
	}
}

/// The cell a grid measured: the focused grid's, else any grid's.
///
/// None before one did. A grid that never laid out draws nothing until it
/// has a cell, and showing it measures its own: one laid out out of sight
/// (a pane warming up, a parked pane sitting for its card's face) takes
/// this one ([`Grid::adopt_cell`]), as the overview's darkroom does
/// (`thumbs`).
pub fn measured(app: &Tern) -> Option<Cell> {
	app.session
		.focus_id()
		.and_then(|id| app.stage.grid(&app.ui, id))
		.and_then(Grid::cell)
		.or_else(|| {
			app.stage
				.panes
				.iter()
				.find_map(|v| v.body.grid(&app.ui)?.cell())
		})
}

/// The terminal cell (width, height px) a grid measured ([`measured`]).
pub fn cell(app: &Tern) -> Option<Size> {
	measured(app).map(Cell::size)
}

/// One terminal cell in fractions of the stage's width and height at its
/// last layout, the tab's units: pane `pane`'s measured cell, else the
/// measured [`cell`], else one guessed from the font size; an 80 by 24 cell
/// tab before the stage was laid out. Steady between frames, however the
/// panes' grids lag behind the layout.
pub fn cell_share(app: &Tern, pane: u64) -> Size {
	let stage = app.ui.box_size(app.stage.root);
	if stage.w <= 0.0 || stage.h <= 0.0 {
		return Size::new(1.0 / 80.0, 1.0 / 24.0);
	}
	let cell = app
		.stage
		.grid(&app.ui, pane)
		.and_then(Grid::cell)
		.map(Cell::size)
		.or_else(|| cell(app))
		.unwrap_or_else(|| super::replica::metrics(&app.session));
	Size::new(cell.w / stage.w, cell.h / stage.h)
}

/// Start from the split geometry displayed when the pointer took the grip.
fn drag_start(app: &mut Tern, current: NodeId) {
	let Some(d) = app.ui.component_state::<Grip>(current).copied() else {
		return;
	};
	// During a lagged tab switch the old tab can still be on screen.
	let Some(tab) = app
		.session
		.tab()
		.filter(|tab| tab.root.ratio(d.split).is_some())
	else {
		return;
	};
	let (tab, before) = (tab.id, tab.root.ratios());
	app.ui.add_class(current, "dragging");
	// `.sizing`: the panes' grid sizes show while it drags (stage.css).
	app.ui.add_class(app.stage.root, "sizing");
	app.stage.drag =
		Some(Drag { grip: current, divider: d, tab, before, moved: Vec::new(), to: None });
}

/// Follows the pointer with the dragged divider: notes the ratio for the
/// next frame ([`drag_apply`]). Reads the stage's box as last laid out, so
/// the moves queued between frames lay nothing out.
fn drag_move(app: &mut Tern, current: NodeId, x: f32, y: f32) {
	let Some(drag) = app.stage.drag.as_mut().filter(|d| d.grip == current) else {
		return;
	};
	let r = app.ui.rect_now(app.stage.root).raw();
	if r.w <= 0.0 || r.h <= 0.0 {
		return;
	}
	let d = drag.divider;
	drag.to = Some(match d.axis {
		Axis::Row => ((x - r.x) / r.w - d.area.x) / d.area.w,
		Axis::Column => ((y - r.y) / r.h - d.area.y) / d.area.h,
	});
}

/// A pointer past the pane floor can keep moving while the split stands still.
fn move_split(app: &mut Tern, split: u64, ratio: f32) -> bool {
	let Some((tab, before)) = app
		.session
		.tab()
		.and_then(|tab| Some((tab.id, tab.root.ratio(split)?)))
	else {
		return false;
	};
	if before == ratio {
		return false;
	}
	let floor = floor(app);
	app.session.set_tab_ratio(tab, split, ratio, floor);
	app.session.tab().and_then(|tab| tab.root.ratio(split)) != Some(before)
}

/// Moves the dragged divider to the ratio its pointer last asked for.
fn drag_apply(app: &mut Tern) {
	let Some((tab, split, ratio)) = app
		.stage
		.drag
		.as_mut()
		.and_then(|d| Some((d.tab, d.divider.split, d.to.take()?)))
	else {
		return;
	};
	let before = app.session.split_ratios(tab);
	if move_split(app, split, ratio) {
		let after = app.session.split_ratios(tab);
		if let Some(drag) = &mut app.stage.drag {
			for (id, ratio) in after {
				if before.iter().any(|&(was, old)| was == id && old != ratio) {
					drag.moved.retain(|&(was, _)| was != id);
					drag.moved.push((id, ratio));
				}
			}
		}
		app.render_screens();
	}
}

/// Ends a divider drag (released or canceled) where the pointer last took
/// it.
fn drag_end(app: &mut Tern, current: NodeId) {
	if app.stage.drag.as_ref().is_none_or(|d| d.grip != current) {
		return;
	}
	// Still dragging: the last move lands without the arrangement's motion.
	drag_apply(app);
	if let Some(drag) = app.stage.drag.take() {
		drag_finish(app, drag);
	}
}

/// Finishes divider drag `drag`, let go of or its grip gone (a tab switch,
/// a zoom): publishes and tells the plugins the splits it moved.
fn drag_finish(app: &mut Tern, drag: Drag) {
	app.ui.remove_class(drag.grip, "dragging");
	app.ui.remove_class(app.stage.root, "sizing");
	let Drag { tab, mut before, moved, .. } = drag;
	let now = app.session.split_ratios(tab);
	// A split another writer set after the drag's last move is theirs.
	before.retain(|(id, _)| moved.iter().any(|m| m.0 == *id && now.contains(m)));
	if app.session.tell_resized(tab, &before) {
		app.edited();
	}
}

/// Refreshes the file blocks' toolbar facts (`Ln 12, Col 4`, the image
/// size) after a caret or selection moved: only the facts slot changes,
/// so no full stage sync runs on the typing path.
pub fn sync_heads(app: &mut Tern) {
	let _span = tracing::trace_span!("pane_heads").entered();
	let Tern { ui, stage, .. } = app;
	for view in &mut stage.panes {
		let Some((_, facts)) = view.body.head(ui) else {
			continue;
		};
		view.body.show_facts(ui, &facts);
	}
}

/// Syncs a pane's header (`studio`: titled as a window title, like the
/// studio layout's tabs, [`Pane::caption`]): the title, the directory as
/// `place` names it unless the title already says it (a `lone` pane's
/// hidden title says nothing), and the directory's `git` part.
fn sync_head(
	ui: &mut Document,
	view: &mut PaneView,
	pane: &Pane,
	place: &Place,
	git: Option<Summary>,
	zoomed: bool,
	lone: bool,
	studio: bool,
	float: Option<bool>,
) {
	let size = pane
		.term
		.as_ref()
		.map_or_default(|t| (t.screen().cols(), t.screen().rows()));
	// A browser block's header names its site where a shell's names its
	// directory.
	let web = pane.page();
	let (saving, facts) = view.body.head(ui).unwrap_or_default();
	if pane.file().is_some() {
		view.body.show_facts(ui, &facts);
	}
	let file =
		pane
			.file()
			.map(|b| FileHead { dirty: b.dirty, preview: b.preview, saving, icon: b.icon() });
	// The process table and Carly have no directory to name; a file block's
	// toolbar names its location, a git block's its branch, a SQLite block's
	// its database. A file's page without a title goes by the file's name.
	let site = web.map(|page| page.site());
	let (cwd, path) = if pane.file().is_some()
		|| pane.procs().is_some()
		|| pane.screen().is_some()
		|| pane.is_carly()
		|| pane.git().is_some()
		|| pane.sqlite().is_some()
		|| pane.notebook().is_some()
		|| pane.profile().is_some()
		|| pane.disasm().is_some()
		|| web.is_some_and(|page| page.title.is_empty() && page.url.starts_with("file:"))
	{
		("", "")
	} else if let Some(site) = site.as_deref() {
		(site, site)
	} else {
		(place.label.as_str(), place.path.as_str())
	};
	let head = Head {
		title: if studio {
			pane.caption(&place.label)
		} else {
			pane.label()
		},
		cwd,
		path,
		size,
		busy: pane.busy(),
		failed: pane
			.commands
			.last
			.as_ref()
			.map(|l| l.status)
			.filter(|&s| s != 0 && pane.commands.running.is_none()),
		zoomed,
		float,
		lone,
		agent: pane.is_agent(),
		git: git.filter(|_| pane.body.is_program()),
		file,
	};
	ui.toggle_class(view.root, "agent", head.agent);
	let label = match &head.file {
		Some(f) if f.dirty => tr!("stage.stage.file_block_edited", head_title = head.title.as_str()),
		Some(_) => tr!("stage.stage.file_block", head_title = head.title.as_str()),
		None if web.is_some() => tr!("stage.stage.browser_block").into_owned(),
		None if pane.procs().is_some() => tr!("stage.stage.task_manager_block").into_owned(),
		None if pane.screen().is_some() => tr!("stage.stage.screen_block").into_owned(),
		None if pane.git().is_some() => tr!("stage.stage.git_block").into_owned(),
		None if pane.sqlite().is_some() => {
			tr!("stage.stage.sqlite_block", head_title = head.title.as_str(),)
		},
		None if pane.notebook().is_some() => {
			tr!("stage.stage.notebook_block", head_title = head.title.as_str(),)
		},
		None if pane.profile().is_some() => {
			tr!("stage.stage.profile_block", head_title = head.title.as_str(),)
		},
		None if pane.disasm().is_some() => format!("Disassembler: {}", head.title),
		None if pane.is_carly() => tr!("stage.stage.carly_block").into_owned(),
		None if pane.is_workplane() => tr!("stage.stage.workplane").into_owned(),
		None if pane.is_chooser() => tr!("stage.stage.block_chooser").into_owned(),
		None if head.agent => tr!("stage.stage.agent_block").into_owned(),
		None => tr!("stage.stage.shell_block").into_owned(),
	};
	ui.set_attr(view.root, "aria-label", label);
	let bar = resolve(ui, view.root, Slot::Header).expect("pane header");
	let locale = stencil_i18n::revision();
	let bindings = super::keymap::revision();
	let key = (
		(
			head.title.clone(),
			head.cwd.to_owned(),
			head.path.to_owned(),
			head.size,
			head.busy,
			head.failed,
		),
		(head.zoomed, head.float, head.lone, head.agent, head.git.clone(), head.file.clone()),
		locale,
		bindings,
	);
	let id = view.id;
	ui.memo::<HeaderMemo, _>(bar, key, |ui, _| {
		let glyph = patch_header(ui, bar, id, &head);
		if let Some(file) = &head.file {
			patch_glyph(ui, glyph, file.icon);
		}
	});
}

/// Marker type for memoizing a pane header patch on its `.tn-head` node.
struct HeaderMemo;

fn zoom_title(head: &Head<'_>) -> String {
	match head.float {
		Some(true) => {
			tr!("stage.stage.restore_picture_in_picture", keys = Command::Zoom.shortcut().as_str())
		},
		Some(false) => {
			tr!("stage.stage.expand_picture_in_picture", keys = Command::Zoom.shortcut().as_str())
		},
		None if head.zoomed => {
			tr!("stage.stage.restore_pane", keys = Command::Zoom.shortcut().as_str())
		},
		None => Command::Zoom.title(),
	}
}

fn patch_header(ui: &mut Document, bar: NodeId, id: u64, head: &Head<'_>) -> NodeId {
	// A caption (`~/dir - zsh`, `~/dir: make - make`) already names it.
	let said = !head.lone
		&& (head.title == head.cwd
			|| head
				.title
				.strip_prefix(head.cwd)
				.is_some_and(|rest| rest.starts_with(" - ") || rest.starts_with(": ")));
	let size = if head.file.is_none() && head.size.0 > 0 {
		format!("{}×{}", head.size.0, head.size.1)
	} else {
		String::new()
	};
	let live = if head.busy {
		HStatus::Busy
	} else if let Some(status) = head.failed {
		HStatus::Failed(status)
	} else {
		HStatus::None
	};
	let bindings = super::keymap::revision();
	let locale = stencil_i18n::revision();
	let restore = head.float.unwrap_or(head.zoomed);
	let floating = head.float.is_some();
	let preview = head.file.as_ref().is_some_and(|f| f.preview);
	let dot = head.file.as_ref().filter(|f| f.dirty || f.saving);
	let mut glyph = NodeId::default();
	let mut cwd = NodeId::default();
	let mut git = NodeId::default();
	ui!(patch ui, bar =>
		<header class="tn-head" title={head.title.as_str()} aria-label={head.title.as_str()}
			on:dblclick={move |doc, _| super::defer(doc, move |app| head_double_click(app, id))}
			on:pointerdown={move |doc, ev| {
				head_claim(doc, ev);
				let mut cloned = ev.clone();
				super::defer(doc, move |app| head_press(app, id, &mut cloned));
			}}>
			<div class="tn-focus" aria-hidden="true"/>
			<span ref={&mut glyph} class="tn-glyph" aria-hidden="true"/>
			<span class="tn-st" memo={(head.agent, live, locale, bindings.clone())}>
				if head.agent {
					<span class="tn-kind" title={tr!("stage.stage.agent_block_a", shortcut = super::keymap::shown_label(&super::keymap::Action::Run(Command::NewAgentBlock)))}>
						<i:sparkle/>{tr!("stage.stage.agent")}
					</span>
				}
				match live {
					HStatus::Busy => {
						<StatusDot state={DotState::Live} title={tr!("stage.stage.running").as_ref()}/>
					},
					HStatus::Failed(code) => {
						<span class="tn-exit">{tr!("stage.stage.exit", status = code)}</span>
					},
					HStatus::None => {},
				}
			</span>
			<span class="tn-title" class:preview={preview}>
				{head.title.as_str()}
				if let Some(f) = dot {
					<span class="tn-dirty" class:saving={f.saving} role="img"
						aria-label={if f.saving { tr!("stage.stage.saving") } else { tr!("stage.stage.edited") }}
						title={if f.saving { tr!("stage.stage.saving_progress") } else { tr!(
							"stage.stage.unsaved_changes",
							shortcut = super::keymap::shown_label(&super::keymap::Action::Run(Command::Save))
						).into() }}/>
				}
			</span>
			<span ref={&mut cwd} class="tn-cwd" title={head.path}/>
			<span ref={&mut git} class="tn-git" class:sep={!said}/>
			<span class="tn-sp"/>
			<span class="tn-size">{size}</span>
			<button class="icon-btn tn-hb tn-split" memo={(locale, bindings.clone())}
				title={Command::SplitRight.title()} aria-label={tr!("stage.stage.split_right")}
				on:pointerdown={|_, ev| ev.stop()}
				on:click={HeaderAction::Run(Command::SplitRight)}><i:split/></button>
			<button class="icon-btn tn-hb tn-split" memo={(locale, bindings.clone())}
				title={Command::SplitDown.title()} aria-label={tr!("stage.stage.split_down")}
				on:pointerdown={|_, ev| ev.stop()}
				on:click={HeaderAction::Run(Command::SplitDown)}><i:split-down/></button>
			<button class="icon-btn tn-hb tn-pipb" memo={(locale, bindings.clone(), floating)}
				title={if floating {
					tr!("stage.stage.return_to_split", pip = Command::Pip.shortcut().as_str())
				} else { Command::Pip.title() }}
				aria-label={if floating {
					tr!("stage.stage.return_to_split_2")
				} else { tr!("stage.stage.picture_in_picture") }}
				data-tip-side="above" on:pointerdown={|_, ev| ev.stop()}
				on:click={HeaderAction::Run(Command::Pip)}>
				<i:{if floating { Icon::PipExit } else { Icon::Pip }}/>
			</button>
			<button class="icon-btn tn-hb tn-zoomb" class:on={restore}
				memo={(locale, bindings.clone(), floating, restore)}
				title={zoom_title(head)} aria-label={match head.float {
					Some(true) => tr!("stage.stage.restore_picture_in_picture_2"),
					Some(false) => tr!("stage.stage.expand_picture_in_picture_2"),
					None if head.zoomed => tr!("stage.stage.restore_pane_2"),
					None => tr!("stage.stage.zoom_block"),
				}}
				data-tip-side="above" on:pointerdown={|_, ev| ev.stop()}
				on:click={HeaderAction::Run(Command::Zoom)}>
				<i:{if restore { Icon::Shrink } else { Icon::Expand }}/>
			</button>
			<button class="icon-btn tn-hb tn-close" memo={(locale, bindings)}
				title={Command::ClosePane.title()} aria-label={tr!("stage.stage.close_block")}
				on:pointerdown={|_, ev| ev.stop()}
				on:click={HeaderAction::Close}><i:x/></button>
		</header>
	);
	super::place::path(ui, cwd, if said { "" } else { head.cwd });
	super::place::GitPart::mount(ui, git).sync(ui, head.git.as_ref());
	glyph
}

/// One template owns the glyph, including updates from mounted factories.
pub(super) fn patch_glyph(doc: &mut Document, glyph: NodeId, icon: Icon) {
	ui!(patch doc, glyph =>
		<span class="tn-glyph" aria-hidden="true"><i:{icon}/></span>
	);
}

fn card_host(doc: &mut Document, inner: NodeId) -> NodeId {
	ui!(retain doc, inner => <div class="tn-card-host"/>)
}

/// Which card an ended pane shows.
#[derive(Clone, Copy)]
enum Card {
	/// The desktop's, in the pane.
	Desktop,
	/// The phone shell's bar, whose Retry `reconnects` the pane's host or
	/// starts a program there.
	Phone { reconnects: bool },
}

/// Syncs a pane's exit or error card (an exit's detail: where, as `place`
/// names it). A lost program did not fail to start: the reason is its card's
/// title. On the phone shell the scrollback stays at full contrast and the card
/// is the exit line and recover bar instead ([`super::term_run::exit_card`]).
fn sync_card(ui: &mut Document, view: &PaneView, pane: &Pane, place: &Place, card: Card) {
	let phone = matches!(card, Card::Phone { .. });
	let ended = pane.error.is_some() || pane.exited.is_some();
	ui.toggle_class(view.root, "ended", ended);
	ui.toggle_class(view.root, "kept", pane.keeps_text());
	ui.toggle_class(view.root, "ta-exited", phone && ended);
	let id = view.id;
	let host = card_host(ui, view.inner);
	let desktop = if phone {
		None
	} else if let Some(error) = &pane.error {
		let (title, detail) = if pane.program_lost {
			(std::borrow::Cow::Borrowed(error.as_str()), None)
		} else if pane.plugin.is_some() {
			(tr!("stage.stage.could_not_start_block"), Some(error.as_str()))
		} else {
			(tr!("stage.stage.could_not_start_shell"), Some(error.as_str()))
		};
		Some((title, detail, tr!("stage.stage.retry")))
	} else {
		pane.exited.map(|status| {
			(
				std::borrow::Cow::Owned(tr!("stage.stage.shell_exited_with_code", status = status)),
				Some(place.label.as_str()),
				tr!("stage.stage.restart"),
			)
		})
	};
	// A phone exit owns its timestamp and entrance animation. Keep the
	// renderer alive until a different exit replaces it or the pane restarts.
	let exit = (phone && ended).then(|| (pane.exited, pane.error.clone()));
	let mut phone_slot = None;
	ui!(patch ui, host =>
		<div class="tn-card-host">
			for key in exit.into_iter(), key = key {
				<div ref={&mut phone_slot} style="display:contents"/>
			}
			if let Some((title, detail, retry)) = desktop {
				<div class="tn-card" role="alert">
					<span class="tn-card-ic"><i:warn/></span>
					<div class="tn-card-t">{title}</div>
					if let Some(detail) = detail {
						<div class="tn-card-s">{detail}</div>
					}
					<div class="tn-card-row">
						<button class="btn sm" on:click={move |doc, _| super::defer(doc, move |app| {
							app.session.retry(id);
							app.render();
						})}>
							<i:refresh/>{retry}<Kbds keys={&["↵"]}/>
						</button>
						<button class="btn sm quiet" on:click={move |doc, _| super::defer(doc, move |app| {
							super::guard::close(app, super::guard::Target::Pane(id));
						})}>
							{tr!("stage.stage.close")}<Kbds keys={&Command::ClosePane.keys()}/>
						</button>
					</div>
				</div>
			}
		</div>
	);
	if let (Some(slot), Card::Phone { reconnects }) = (phone_slot, card) {
		if ui.children(slot).is_empty() {
			super::term_run::exit_card(ui, slot, id, pane, pane.error.as_deref());
		}
		super::term_run::sync_exit_action(ui, slot, pane, reconnects);
		place_exit_line(ui, view, pane, slot);
	}
}

/// Puts the phone's exit line on the row where the ended screen's cursor
/// stopped, just under the shell's last words; with no cursor in sight it
/// sits low, over the recover bar (`.low`).
fn place_exit_line(ui: &mut Document, view: &PaneView, pane: &Pane, slot: NodeId) {
	let Some(line) = ui
		.children(slot)
		.first()
		.copied()
		.filter(|&n| ui.has_class(n, "ta-exit-line"))
	else {
		return;
	};
	let row = pane
		.ended
		.as_ref()
		.and_then(|t| t.screen().cursor_cell())
		// Under the row the cursor stopped on, which the shell's last prompt
		// may hold.
		.map(|(row, _)| row.saturating_add(1));
	let origin = ui.rect(view.root).raw().y;
	let top = row
		.zip(view.body.grid(ui))
		.and_then(|(row, grid)| grid.cell_rect(ui, row, 0, 1))
		.map(|cell| cell.y - origin);
	ui.toggle_class(line, "low", top.is_none());
	if let Some(top) = top {
		ui.style(line).set(Property::Top, top);
	}
}

/// What remote program pane `id` waits on from its host: its screen, which
/// streams in after the host attached (a long agent session's takes a
/// while), or the host itself while its link is stalled or reconnecting
/// (the pane keeps showing what it had, the latest message and the composer
/// included). Nothing for a local pane, an ended one or a block.
fn wait_of(session: &Session, id: u64) -> Option<Wait> {
	use crate::session::hosts::HostState;
	let host = session.remote_host_of(id)?;
	let pane = session
		.pane(id)
		.filter(|p| p.body.is_program() && p.alive())?;
	let screen = pane.term.is_none() || pane.unloaded();
	let link = matches!(host.link.state, HostState::Stalled | HostState::Reconnecting { .. });
	(screen || link).then(|| Wait { host: host.name.clone(), screen, link })
}

/// Syncs what a pane waits on from its host (`.tn-wait`): placeholder lines
/// where its screen has not come, and a chip naming the work. Both show
/// after a beat (`stage.css`), so a quick answer never flashes them.
fn sync_wait(doc: &mut Document, inner: NodeId, wait: Option<Wait>) {
	let wait = wait.map(|w| {
		let say = if w.link {
			tr!("stage.stage.reconnecting_to", w_host = w.host.as_str())
		} else {
			tr!("stage.stage.loading_from", w_host = w.host.as_str())
		};
		(w, say)
	});
	ui!(retain doc, inner =>
		<div class="tn-wait">
			if let Some((w, say)) = wait {
				if w.screen {
					<div class="tn-wait-sk" aria-hidden="true">
						<span class="sk"/><span class="sk"/><span class="sk"/>
						<span class="sk"/><span class="sk"/><span class="sk"/>
					</div>
				}
				<div class="tn-wait-chip" class:link={w.link} role="status" title={say.as_str()}>
					<span class="tn-hdot busy" aria-hidden="true"/>
					<span class="tn-wait-say">{say}</span>
				</div>
			}
		</div>
	);
}

/// Syncs a pane's program status or legacy progress bar.
fn sync_progress(doc: &mut Document, inner: NodeId, progress: Option<(ProgressState, u8)>) {
	let state = progress.map(|(s, _)| s);
	let bar = ui!(retain doc, inner =>
		<div class="tn-prog" class:on={progress.is_some()} class:err={state == Some(ProgressState::Error)}
			class:paused={state == Some(ProgressState::Paused)} class:ind={state == Some(ProgressState::Indeterminate)}/>
	);
	let width = match progress {
		Some((ProgressState::Indeterminate, _)) => 30,
		Some((_, percent)) => percent.min(100),
		None => 0,
	};
	doc.style(bar)
		.set(Property::Width, Length::Percent(f32::from(width)));
}

/// Gives the keyboard back after a transient surface closes.
///
/// The surface is an overlay, popover, dialog or sheet. Focus goes to `prev`
/// (what held focus when it opened) while
/// it is still mounted and shown, else to the focused pane's grid
/// ([`focus_grid`]). A pane's own input always goes through [`focus_grid`]:
/// the focused pane may have changed.
pub fn return_focus(app: &mut Tern, prev: Option<NodeId>) {
	let back = prev.filter(|&n| {
		app.ui.contains(n)
			&& n != app.ui.body()
			&& app.ui.is_attached(n)
			&& !app.ui.has_class(n, "tv-input")
			&& app.ui.closest(n, "[hidden]").is_none()
			&& app.ui.rect(n).raw().w > 0.0
	});
	match back {
		Some(n) => stencil_kit::focus::focus(&mut app.ui, n),
		None => focus_grid(app),
	}
}

/// Whether an overlay over the panes (the palette, a menu, the find bar, an
/// open popover) needs the keyboard to stay in the overlay.
///
/// # Arguments
///
/// * `app` - The window to check.
pub(super) fn overlay_holds_keys(app: &Tern) -> bool {
	if super::account::is_shown(app)
		|| super::widgets::editing(app)
		|| palette::is_open(app)
		|| super::search::is_open(app)
		|| menus::is_open(app)
		|| find::has_focus(app)
		|| super::inbox::is_open(app)
		|| super::needs::focused(app)
		|| super::peek::is_open(app)
		|| super::park::raised(app)
		|| super::quicklook::is_open(app)
		|| super::draft::is_open(app)
		|| super::lightbox::is_open(app)
		|| super::annotate::is_open(app)
		|| super::hud::is_open(app)
		|| super::hosts::popover_open(app)
		|| super::prefs::has_focus(app)
		|| super::phone_sheet::is_open(app)
		|| super::term_run::holds_keys(app)
	{
		return true;
	}
	if super::carly::is_open(app)
		&& app
			.ui
			.focused()
			.is_some_and(|f| app.ui.closest(f, "#carly").is_some())
	{
		return true;
	}
	// A popover a control opened under `<body>` (a select's options, a
	// color picker) keeps the keys: taking them closes it.
	app.ui
		.focused()
		.is_some_and(|f| app.ui.closest(f, ".pop").is_some())
}

/// Gives the focused pane's grid keyboard focus unless an overlay or
/// another text field holds it.
pub fn focus_grid(app: &mut Tern) {
	if overlay_holds_keys(app)
		|| super::files::has_focus(app)
		|| super::inspector_dock::has_focus(app)
	{
		return;
	}
	// A touch client's keyboard is the user's to raise: its panes take
	// focus only while the user types (`softkeys`).
	if !super::softkeys::may_focus(app) {
		super::softkeys::let_go(app);
		return;
	}
	let Some(id) = app.session.focus_id() else {
		// An empty session has no pane to take focus from the last one's.
		super::softkeys::let_go(app);
		return;
	};
	// A shown field or dialog outside the panes (the find bar, a sheet, the
	// close question over the panel), or in the focused block, keeps the
	// keys; one left in another block (a task-manager block's filter) or
	// hidden with its surface gives them up.
	let mine = app.stage.pane_root(id);
	let held_elsewhere = app.ui.focused().is_some_and(|f| {
		let pane = app.ui.closest(f, ".tn-pane");
		let field = app.ui.closest(f, "input,textarea").is_some() && !app.ui.has_class(f, "tv-input");
		(field
			|| app
				.ui
				.closest(f, ".mdl-layer,[role='dialog'][aria-modal='true']")
				.is_some())
			&& (pane.is_none() || pane == mine)
			&& app.ui.rect(f).raw().w > 0.0
	});
	if held_elsewhere {
		return;
	}
	// A crashed page filling the pane takes the keys for its runner, whatever
	// block it covers; one in the transcript keeps them once clicked.
	if let Some(view) = app.stage.crash_page(id) {
		view.focus_crash(&mut app.ui);
		return;
	}
	if app
		.stage
		.surfaces(id)
		.is_some_and(|views| views.crash_focused(&app.ui))
	{
		return;
	}
	// A `doc` being edited (an omp plan) holds the keys until Escape or a
	// press outside ends the editing: a frame arriving meanwhile must not
	// take them back, which would end it.
	if app
		.stage
		.surfaces(id)
		.is_some_and(|views| views.doc_editing(&app.ui))
	{
		return;
	}
	// A chat's tray holds the keys once omp moved them there; a key it
	// leaves hands them back ([`super::surface::tray_key`]).
	if app
		.stage
		.surfaces(id)
		.is_some_and(|views| views.tray_focused(&app.ui))
	{
		return;
	}
	// omp's Work Tape keeps the keys while it shows, whatever took them (a
	// press beside its controls): its own ←→↑↓, ↵ and Esc, nothing for the
	// program under it.
	if app
		.stage
		.surfaces(id)
		.is_some_and(|views| views.hold_tape(&mut app.ui))
	{
		return;
	}
	// A registered block hands them to its view
	// ([`super::block::Factory::focus`]); one still loading has none to take
	// them yet, and gets them from the sync that shows it.
	let registered = app.stage.mounted.factory(id).and_then(|f| f.focus);
	if let Some(focus) = registered {
		focus(app, id);
	}
	let Tern { ui, stage, .. } = app;
	if registered.is_none()
		&& let Some(handle) = stage.grid_handle(id)
	{
		handle.with_grid(ui, |grid, doc| {
			if !grid.focused(doc) {
				grid.focus(doc);
			}
		});
	} else if ui.focused().is_some_and(|f| {
		// Left in another block, they would type there, and its queued
		// `FocusIn` ([`mount_pane`]) would claim the focus back. A click in a
		// browser page focuses its block, not an element, so the same goes
		// when a dialog over the page closes.
		(registered.is_none() && ui.has_class(f, "tv-input"))
			|| ui.closest(f, ".tn-pane").is_some_and(|p| Some(p) != mine)
	}) {
		ui.blur();
	}
}

/// Fits a frame once it is laid out ([`stencil_window::Doc::fit`]).
///
/// Fits every visible pane's views and grid ([`super::surface::fit`]) and file
/// block ([`super::block::Factory::fit`]); the tab bar shows a grid size that
/// changed in the same frame.
///
/// Every grid finds its size first ([`super::surface::plan`]) and the
/// terminals take theirs together ([`resize`]) before any pane draws: each
/// rewraps its whole scrollback, so a frame resizing several panes (a
/// window drag) waits for the slowest of them, not for all in turn.
pub fn fit(app: &mut Tern) {
	let _span = tracing::trace_span!("stage_fit").entered();
	let size = app.ui.box_size(app.stage.root);
	if size != app.stage.last_size {
		app.stage.last_size = size;
		resized(app, size);
	}
	super::banners::place(app);
	let visible = drawn(app);
	let typed = typed_in(app, keyed(app));
	let shown = super::surface::Cx::of(app, true);
	let mut asks = Vec::new();
	let mut resized = false;
	let Tern { ui, session, stage, .. } = app;
	let visible_set: HashSet<u64> = visible.iter().copied().collect();
	// The cards over the stage take the height it landed at after this fit:
	// terminals take their sizes in the next.
	let landed = std::mem::take(&mut stage.landed);
	if landed {
		ui.wake_at(ui.now);
	}
	let sliding = stage.sliding || landed;
	let motion = stage.motion.as_ref();
	let traveling = |id| motion.is_some_and(|m| m.travels.contains_key(&id));
	let mut plans = Vec::new();
	// Panes whose scrollback rewrap waits for the rearrangement to land.
	let mut postponed = Vec::new();
	for view in &mut stage.panes {
		let Some(handle) = view
			.body
			.grid_handle()
			.filter(|_| visible_set.contains(&view.id))
		else {
			view.surfaces.request_fit();
			continue;
		};
		let Some(pane) = session.pane(view.id) else {
			view.surfaces.request_fit();
			continue;
		};
		let Some(term) = pane.term.as_ref().or(pane.ended.as_ref()) else {
			view.surfaces.request_fit();
			continue;
		};
		// A shell can keep its old rows clipped until motion ends. A
		// full-screen program must hear each visible size so its redraw
		// lands inside the box, not at the old screen's clipped edge.
		let held = traveling(view.id) && !term.screen().alt_screen();
		if held && !sliding && view.surfaces.is_empty() {
			view.pace.unsettled = true;
			continue;
		}
		if !view
			.pace
			.plan_fit(ui, view.root, || handle.get(ui).is_none_or(|grid| grid.laid_out(ui)))
		{
			continue;
		}
		// A size under a sliding keyboard lasts one frame. Terminals and their
		// programs take the one it lands at. One without its pane's columns yet,
		// shown for the first time, takes a size at once: until it has one it
		// draws nothing, or as wide as on another device.
		let sizing = if sliding
			&& pane.term.is_some()
			&& handle.get(ui).is_some_and(|grid| grid.fits_columns(term))
		{
			Sizing::Covered
		} else if held {
			Sizing::Fixed
		} else if pane.hibernated || (pane.term.is_none() && pane.keeps_text()) {
			Sizing::Local
		} else if pane.term.is_none() {
			Sizing::Fixed
		} else {
			Sizing::Live
		};
		let run_code = super::runs::here(session, view.id);
		if let Some(mut planned) = view.surfaces.plan_visible(
			ui,
			handle,
			term,
			&shown,
			view.id,
			sizing,
			typed == Some(view.id),
			run_code,
		) {
			// Rewrapping a long scrollback takes a frame of its own: one in
			// the middle of a glide shows as a stall, one after it lands
			// does not. Any glide counts: the stall is the whole window's.
			if motion.is_some()
				&& let Some(resize) = planned.fit.resize
				&& resize.settles()
			{
				planned.fit.resize = resize.without_settle();
				postponed.push(view.id);
			}
			plans.push((view.id, planned, run_code));
		}
	}
	if !plans.is_empty() {
		resize(session, &plans);
	}
	for view in &mut stage.panes {
		let Some(handle) = view
			.body
			.grid_handle()
			.filter(|_| visible_set.contains(&view.id))
		else {
			continue;
		};
		if !view.pace.take_fit() {
			continue;
		}
		let planned = plans
			.iter()
			.find(|(id, ..)| *id == view.id)
			.map(|&(_, planned, _)| planned);
		if planned.is_some() {
			let _ = view.meta.refresh(session, view.id);
		}
		let Some(pane) = session.pane_mut(view.id) else {
			continue;
		};
		let focused = typed == Some(view.id);
		let gen_before = ui.generation();
		let mut laid_out = true;
		let mut meta = std::mem::take(&mut view.meta);
		handle.with_grid(ui, |grid, doc| {
			if let Some(planned) = planned {
				let dir = std::mem::take(&mut meta.dir);
				let me = meta.pane_cx(view.id, focused, dir);
				if let Some(term) = pane.term.as_mut().or(pane.ended.as_mut()) {
					resized |= super::surface::finish(
						doc,
						grid,
						&mut view.surfaces,
						term,
						&me,
						&shown,
						planned,
						&mut asks,
					);
				}
				meta.dir = me.dir;
			}
			super::tmux::fit(doc, &mut view.tmux, view.inner, grid, pane, focused, &shown, &mut asks);
			laid_out = grid.laid_out(doc);
		});
		view.meta = meta;
		let wrote = ui.generation() != gen_before;
		// Even a capped pane must take the final grid size on landing.
		let settled = laid_out
			&& !view.surfaces.folding()
			&& !(wrote && ui.needs_flush())
			&& !traveling(view.id)
			&& !sliding
			&& !postponed.contains(&view.id);
		view.pace.after_fit(ui, view.root, settled);
		view.pace.follow(ui, false);
	}
	super::surface::answer(app, asks);
	if app.stage.warming.is_some() {
		fit_warm(app, &shown.hidden(super::surface::Hidden::Warm));
	}
	if resized {
		super::tabbar::sync(app);
	}
	super::quicklook::fit(app);
	super::draft::fit(app);
	app.stage.mounted.clone().fit(app, &visible);
	// The composer as the frame laid it out, for the host's text system.
	super::composer::publish(app);
	// Then the typing held while an agent started goes into it.
	super::composer::release(app);
}

/// Gives the live panes the sizes their grids planned
/// ([`stencil_termview::Resize::apply`]). The caller starts rewrapping
/// immediately, with idle interactive workers helping when several panes
/// resize. A sleeping pane rewraps here alone
/// ([`stencil_termview::Resize::apply_local`]), its program none the
/// wiser, and its daemon keeps the size for the wake
/// ([`Session::resize_hibernated`]). So does a lost host's text, which no
/// daemon hears of.
fn resize(session: &mut Session, plans: &[(u64, super::surface::Planned, bool)]) {
	use stencil_thread::Qos;
	let mut asleep = Vec::new();
	let jobs: Vec<_> = session
		.panes
		.iter_mut()
		.filter_map(|pane| {
			let (_, planned, _) = plans.iter().find(|(id, ..)| *id == pane.id)?;
			let resize = planned.fit.resize?;
			if pane.hibernated {
				asleep.push(pane.id);
			}
			let local = pane.hibernated || pane.term.is_none();
			Some((pane.navigable_mut()?, resize, local))
		})
		.collect();
	let _span =
		(jobs.len() > 1).then(|| tracing::trace_span!("pane_resizes", count = jobs.len()).entered());
	stencil_thread::fan_out(Qos::Interactive, jobs, |(term, resize, local)| {
		if local {
			resize.apply_local(term);
		} else {
			resize.apply(term);
		}
	});
	for id in asleep {
		let Some(screen) = session
			.pane(id)
			.and_then(|p| p.term.as_ref())
			.map(Terminal::screen)
		else {
			continue;
		};
		let (w, h) = screen.text_area_px();
		let (cols, rows) = (screen.cols(), screen.rows());
		let px = |v: u32| u16::try_from(v).unwrap_or(u16::MAX);
		session.resize_hibernated(id, cols, rows, px(w), px(h));
	}
}

/// Whether a visible pane has surface work to run on the next frame drawn,
/// or a pane's output waits to be pumped: a background parse worker starts
/// a backlog between frames, and the tick pumps every frame while it holds
/// ([`stencil_term::Terminal::backlogged`]), also before the worker's wake
/// arrives. Terminals lent to their grids count as well.
pub(super) fn frame_pending(app: &Tern) -> bool {
	app.session.backlogged()
		|| app.stage.panes.iter().any(|view| {
			let lent = |slot: &TermSlot| {
				slot
					.try_borrow()
					.is_ok_and(|term| term.as_ref().is_some_and(Terminal::backlogged))
			};
			view.body.term_slot().is_some_and(lent)
				|| view.tmux.lent_any(lent)
				|| (!app.ui.has_class(view.root, "off")
					&& (view.pace.unsettled
						|| (!view.pace.armed
							&& !view.surfaces.is_empty()
							&& view.surfaces.frame_pending(&app.ui))))
		})
}

/// Advances the stage one tick; returns whether frames are needed.
///
/// Shows the session's tab once a lagging switch is due ([`catch_up`],
/// here before the frame's animation tick, so the strip's motion holds over
/// this frame), steps the grids
/// (blinks, glides, echo predictions) and syncs the visible panes' surface
/// views; returns whether frames are needed.
pub fn tick(app: &mut Tern) -> bool {
	let _span = tracing::trace_span!("stage_tick").entered();
	drag_apply(app);
	// The document clock reads the frame's time already.
	if app
		.stage
		.lag
		.as_ref()
		.is_some_and(|lag| app.ui.now >= lag.due)
	{
		catch_up(app);
	}
	let_go(app);
	let mut frames = warm(app);
	let visible = drawn(app);
	let visible_set: HashSet<u64> = visible.iter().copied().collect();
	let focus = keyed(app);
	let typed = typed_in(app, focus);
	let window = app.session.window_focused;
	let shown = super::surface::Cx::of(app, true);
	let pacing = *FOCUS_PACE;
	let touch = pacing && super::phone::on(app);
	let mut grid_style = None;
	let Tern { ui, session, stage, .. } = app;
	let tick = stage.ticks;
	for view in &mut stage.panes {
		if pacing {
			let showing = !ui.has_class(view.root, "off");
			view
				.pace
				.set(ui, view.root, showing, focus == Some(view.id));
		}
		let active = visible_set.contains(&view.id);
		// The stage can still show a pane outside the tab's live set (for
		// example, on its way out). Catch up a deferred draw without
		// starting its grid and surface clocks.
		if !active {
			// Hidden with the keyboard: its program hears so now.
			blur(ui, session, view);
		}
		if !active && !view.pace.deferred {
			continue;
		}
		if pacing && !view.pace.sample(ui.now, tick, true) {
			if !view.pace.armed && view.surfaces.frame_pending(ui) {
				view.pace.wake(ui);
			}
			continue;
		}
		let mut more = false;
		if active && let Some(cover) = &mut view.crash {
			let now = ui.now;
			match cover.view.tick(ui, now) {
				Some(due) if due <= now => more = true,
				Some(due) => ui.wake_at(due),
				None => {},
			}
			if !cover.view.crashed()
				&& let Some(cover) = view.crash.take()
			{
				drop(cover.view.unmount(ui));
				ui.remove(cover.root);
			}
		}
		let Some(handle) = view.body.grid_handle() else {
			frames |= view.pace.follow(ui, more);
			continue;
		};
		let redraw = std::mem::take(&mut view.pace.deferred);
		let style =
			redraw.then(|| *grid_style.get_or_insert_with(|| GridStyle::of(&session.settings, touch)));
		handle.with_grid(ui, |grid, doc| {
			if active {
				// Remote panes echo predictively while their link is slow,
				// never a password: its program doesn't echo it.
				let password = session
					.pane(view.id)
					.and_then(|p| p.term.as_ref())
					.is_some_and(Terminal::password_input);
				let echo = session
					.pane_rtt(view.id)
					.filter(|_| !password)
					.map(|rtt| stencil_termview::predict::Echo { srtt: rtt.as_secs_f64() * 1000.0 });
				grid.set_echo(echo);
				// This window's own PTYs (headless runs) say nothing when a prompt
				// starts; the daemon's panes wake the window ([`super::secure`]).
				grid.set_password_input(doc, password);
				let term = session.pane_mut(view.id).and_then(Pane::navigable_mut);
				more |= grid.tick(doc, term, window);
				if let Some(pane) = session.pane_mut(view.id) {
					let focused = typed == Some(view.id);
					more |= super::tmux::tick(doc, &mut view.tmux, pane, focused, window, &shown);
				}
			}
			// A pane without a live terminal, one that never had a surface, or
			// whose last one is dropped, has nothing to sync: its place, caption
			// and directory are not worked out.
			let surface_active = redraw
				|| session.pane(view.id).is_some_and(|pane| {
					pane
						.navigable()
						.is_some_and(|t| !view.surfaces.is_empty() || !t.screen().surfaces().is_empty())
				});
			if !surface_active {
				return;
			}
			if !view.meta.refresh(session, view.id) {
				return;
			}
			let mut meta = std::mem::take(&mut view.meta);
			if let Some(pane) = session.pane_mut(view.id) {
				let dir = std::mem::take(&mut meta.dir);
				let me = meta.pane_cx(view.id, typed == Some(view.id), dir);
				view.sync_grid(doc, grid, pane, &me, &shown, style);
				if active && let Some(term) = pane.navigable_mut() {
					more |= super::surface::tick(doc, grid, &mut view.surfaces, term, &me, &shown);
					view.bind_grid(doc, grid, Some(term));
				}
				meta.dir = me.dir;
			}
			view.meta = meta;
		});
		frames |= view.pace.follow(ui, more);
	}
	app.stage.in_tick = false;
	frames |= super::surface_media::tick(app);
	frames |= super::file::tick(app, &visible, window);
	frames |= super::sqlite::tick(app, window);
	frames |= super::notebook::tick(app, window);
	frames |= super::explorer::tick_all(app, window);
	frames
}

/// The grid size of every visible pane (automation state).
pub fn sizes(app: &Tern) -> Vec<(u64, u16, u16)> {
	drawn(app)
		.into_iter()
		.filter_map(|id| {
			let t = app.session.pane(id)?.term.as_ref()?;
			Some((id, t.screen().cols(), t.screen().rows()))
		})
		.collect()
}

#[cfg(test)]
pub(in crate::view) mod tests;
