//! The [`View`]: one surface document diffed into retained DOM.
//!
//! # Sync
//!
//! Every document node has a `version` (its own props, text or child list
//! changed) and a `subtree` stamp (anything at or below it changed). The view
//! keeps a [`Mounted`] record per node it drew with the stamps it drew, and
//! [`View::sync`] walks down from the three regions only into subtrees whose
//! stamp moved:
//!
//! - a new node gets its element (`.sf.sf-<kind>`, `data-id`, `data-role`) and
//!   its kind builds its insides ([`kinds::render`] with `first`);
//! - a node whose version moved gets its common props re-applied and its kind
//!   patches what changed (`props`);
//! - container kinds get their children reconciled into their slot (new ones
//!   mounted, gone ones dropped, moved ones re-inserted), and kinds that own
//!   their children (`list`, `status`) place them themselves through
//!   [`Cx::child`]. A node moved to another parent keeps its element, so its
//!   state and running motion, wherever the walk meets the two parents
//!   ([`release`]).
//! - a dropped node is removed with its element, except a dock node whose CSS
//!   declares an exit: its element stays as a [`Ghost`], out of the view's
//!   bookkeeping, until the exit is over; the line it held may glide its height
//!   shut, and a new dock child open ([`glide_in`]).
//!
//! The walk only writes: it reads the layout as last flushed and never
//! forces another. Once the host laid the frame out, [`View::fit`] runs the
//! **fit** pass for the nodes whose look depends on measured size:
//! truncation, priority dropping, preview clamps, mini terminal widths, and
//! windows of virtualized content (which also re-run when what their clip
//! viewport shows of them moves, or, for a sheet windowing its own
//! scroller, when its box changes size). Fits run deepest node first, so a card
//! clamps the body its children already fit; the texts at one depth share a
//! single layout (all shown whole, measured, then cut), so a resize lays out
//! once per depth rather than once per sibling. Output windows and carets
//! settle after the depth's geometry writes share a layout. A fit pass with
//! nothing due reads the layout and writes nothing; after one that changed
//! nothing, a fit is idle (it flushes no layout and reads no fitter) until
//! the surface document or what the view reads of the UI document changes
//! ([`State::fit_idle`]).
//!
//! `main` is an engine virtual container ([`stencil_ui::Document::sync_items`])
//! whose items are its blocks, keyed by id ([`Blocks`]): the engine keeps
//! each block's extent (laid out once mounted, else estimated from its
//! content rows, [`Wraps`]), picks the blocks `main`'s clip viewport
//! reaches after each layout and positions them by the persistent model. A
//! block the work fold folds away with nothing of its run's before it joins
//! the item of the block before it, unmounted: the items are units of
//! blocks ([`regroup`]), so a screen of folded work is a few items. The
//! view mounts the blocks it wants ([`mount_main`]) as it syncs and fits. A
//! selection spanning the transcript keeps only the blocks holding its
//! ends mounted ([`stencil_ui::ItemSelection::Stored`]), copying the
//! blocks between from the surface document
//! ([`stencil_ui::Document::set_item_text`]). A frame streaming into one
//! block restamps only the blocks stamped since the last sync. The host
//! holds its viewport's top on what shows there
//! ([`stencil_ui::Document::set_scroll_anchor`]: a box, or a block by its
//! slot), so blocks measured shorter or taller than estimated move the viewport
//! with what it shows rather than shift what it shows. Nested columns lay their
//! children out near the viewport after their first measurement
//! (`content-visibility: auto`, [`crate::flow`]).
//!
//! A host can have a shown view fill an empty `main` a few blocks a frame
//! ([`View::pace`]): a resumed session's transcript, or one the view never
//! showed, would otherwise mount, measure and lay out its whole window in
//! one frame. So does a view coming back into sight ([`View::returned`])
//! whose window moved off everything it holds (output arrived while it was
//! hidden). `main` stays transparent (`.sf-filling`) until the window holds
//! every block it wants, then fades in. A scroll jump in a shown transcript
//! mounts what the clip shows immediately; only lookahead is paced.
//! Replacing a conversation in place (switching agents) shows the new
//! visible window immediately, without replaying message arrivals.
//!
//! A sync whose document version and host inputs are as the last one left
//! them, with nothing local waiting, does nothing.
//!
//! # Events
//!
//! Handlers need nothing from the host: they share the view's
//! state through an `Rc`, record local view changes (a card collapsing, a
//! checkbox flipping) and queue [`Output`]s. Actions that need the document
//! (copy, open, select, a flip's `change` with its form's values) are
//! resolved on the next [`View::sync`].
//!
//! # Program stylesheets
//!
//! Each view has its own scope token (`sf<N>`), set as `data-scope`
//! ([`stencil_ui::SCOPE_ATTR`]) on its regions at mount. The surface's
//! stylesheets (TSP `s`) are installed as `tsp:<token>:<name>` confined to
//! the regions' content whenever [`Surface::sheets_version`] moves, a parse
//! error reported once per sheet version as an `error` event, and removed by
//! [`View::unmount`].

use std::{
	any::Any,
	borrow::Cow,
	cell::{Cell, RefCell},
	hash::{Hash, Hasher},
	ops::Range,
	panic::{AssertUnwindSafe, catch_unwind},
	rc::Rc,
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
};

use serde_json::{Value, json};
use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use stencil_kit::motion::{Keyframe, timing};
use stencil_markdown_view::OnImage;
use stencil_math::{Size, Vec2};
use stencil_term::{
	Document, Kind, Node, PagedMain, ProgramFeatures, RevealAt, ScrollBy, Surface, SurfaceFont,
	SurfaceMode, Surfaces,
	surface::{Derived, EpochId, InstanceUid, part},
};
use stencil_termview::{Docking, Mark};
use stencil_ui::{
	EditCommand, Event, EventKind, ExitTransition, HostText, InlineStyle, ItemsRevision, Modifiers,
	NodeId, NodeKind, PointerButton, SCOPE_ATTR, ScrollBehavior, ScrollBlock, Tag,
	anim::{AnimId, Fill},
	css::{Keyword, Length, Property, TimingFunction},
	gfx,
	input::Preedit,
	layout::PlacementEpoch,
};
use tern_icons::Icon;

use crate::{
	clock::{Format, Rate, Timers},
	find::{self, Hit},
	fold,
	kinds::{
		self, Children, chips,
		editing::{Motion, Op as EditOp, Sent as EditSent},
		editor::{Copied, Edited, Misspelling},
		run::{Ran, RunId, Shell},
	},
	props::{Extent, Props},
	text, thoughts,
	times::MessageTimes,
};

mod acts;
mod blocks;
mod composer;
mod cx;
mod dialog;
mod editing;
mod fit;
mod isolate;
mod keyed;
mod lifecycle;
mod motion;
mod queries;
mod state;
#[cfg(test)]
mod tests;
mod unfold;
mod walk;

pub(crate) use self::{
	acts::*,
	blocks::*,
	composer::*,
	cx::{on_action_doc, on_doc},
	editing::*,
	fit::*,
	isolate::*,
	keyed::{Drawn as KeyedDrawn, keyed_children, keyed_rows, slots},
	motion::*,
	walk::*,
};
pub use self::{
	acts::{click_selected, run_action, run_item_action},
	composer::FOLD_MS,
	editing::{Attachment, AttachmentKind, Draft, LocalDraft, commit_composition},
	isolate::isolating,
	queries::DoubleLeft,
	state::Nodes,
};

/// The font size (px) the surface sheets are drawn for.
///
/// Tern's default, which its own pane sheets are drawn for too
/// (`--tn-zoom`), so a surface and a block beside it show the same px at the
/// same size. Each region is zoomed by `ui_font / DESIGN_FONT`
/// ([`Env::zoom`]), so every length the sheets set follows the interface's
/// font size, while text at `--sf-fs` keeps the terminal's ([`Env::font`]).
pub const DESIGN_FONT: f32 = 13.0;
/// The text line height (CSS px, zoomed like every region length) of a sans
/// region (`o` `font:"sans"`, class `sf-sans`): `--sf-lh` there, as the
/// `400 13px/18px` base text of `surface.css` draws it.
pub const SANS_LINE: f32 = 18.0;
/// The [`Env::tab_width`] hosts start from (Tern's default).
pub const TAB_WIDTH: u8 = 3;
/// Least height assumed for a `main` block never measured, in lines.
const ESTIMATE_LINES: f32 = 3.0;
/// Fewest columns a content estimate wraps text at.
const ESTIMATE_COLS: usize = 20;
/// Most characters of a prompt's text a scroll mark's label keeps.
const LABEL_CHARS: usize = 140;

/// Numbers the views' scope tokens ([`State::scope`]), process-wide.
static SCOPES: AtomicU64 = AtomicU64::new(0);

/// The host elements the regions mount into (see the crate docs).
#[derive(Clone, Copy, Debug)]
pub struct Hosts {
	/// Where `main` flows (the host's block in the pane; host sets the width).
	pub main:  NodeId,
	/// Pinned at the pane's bottom while the surface is live.
	pub dock:  NodeId,
	/// Covers the pane; overlays float in it.
	pub layer: NodeId,
}

/// Where the program works, as the host names it ([`Env::place`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Place<'a> {
	/// What the chip reads (`stencil`, `~/notes`), its leading directories
	/// giving way before its last one. Empty: no chip (the host doesn't
	/// know where the program works).
	pub label: &'a str,
	/// The whole path: the chip's tooltip.
	pub path:  &'a str,
	/// The chip's icon: a folder, or the host's mark for the kind of
	/// directory (Tern: a scratch directory's trash, a worktree's tree).
	pub icon:  Icon,
}

/// What the host knows of the program besides where it works ([`Env::tags`]):
/// chips in the dock's composer bar after the place ([`sync_tags`],
/// `.sf-tags`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tags<'a> {
	/// The named omp profile the program runs under (`omp --profile work`),
	/// as omp's terminal status line tags its brand (`π-work`). Empty: the
	/// default profile, no chip.
	pub profile: &'a str,
	/// The pull request of the branch the program works on: a chip that
	/// opens it.
	pub pull:    Option<Pull<'a>>,
	/// The checkout the program works in: a chip with the branch, what
	/// changed and how far the branch is from its upstream.
	pub git:     Option<&'a Checkout>,
}

/// A pull request ([`Tags::pull`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pull<'a> {
	/// Its number (`#123`).
	pub number: u64,
	/// Its page, which a click opens.
	pub url:    &'a str,
	/// Its title, for the tooltip; empty when unknown.
	pub title:  &'a str,
}

/// A checkout ([`Tags::git`]): the branch the program works on, what changed
/// in it and how far it is from its upstream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checkout {
	/// The checked-out branch; `None` when `HEAD` is detached.
	pub branch:     Option<String>,
	/// `HEAD`'s commit; `None` on an unborn branch.
	pub commit:     Option<String>,
	/// The branch's upstream (`origin/main`), when it has one.
	pub upstream:   Option<String>,
	/// Commits on the branch that its upstream lacks.
	pub ahead:      u32,
	/// Commits on the upstream that the branch lacks.
	pub behind:     u32,
	/// Paths with changes in the index.
	pub staged:     u32,
	/// Tracked paths changed in the working tree, not yet staged.
	pub modified:   u32,
	/// Untracked paths (an untracked directory counts once).
	pub untracked:  u32,
	/// Unmerged paths.
	pub conflicted: u32,
}

impl Checkout {
	/// The chip's whole story: `feat/x · 3 modified, 2 staged · 2 ahead, 1
	/// behind origin/feat/x`.
	pub fn describe(&self) -> String {
		use std::fmt::Write as _;
		let mut text = match (&self.branch, &self.commit) {
			(Some(branch), _) => branch.clone(),
			(None, Some(commit)) => {
				tr!("view.detached_commit", commit = commit.chars().take(7).collect::<String>())
			},
			(None, None) => tr!("view.no_commits").into_owned(),
		};
		let counts: Vec<String> = [
			(self.conflicted > 0).then(|| tr!("view.conflicted", count = self.conflicted)),
			(self.modified > 0).then(|| tr!("view.modified", count = self.modified)),
			(self.staged > 0).then(|| tr!("view.staged", count = self.staged)),
			(self.untracked > 0).then(|| tr!("view.untracked", count = self.untracked)),
		]
		.into_iter()
		.flatten()
		.collect();
		if counts.is_empty() {
			text.push_str(&tr!("view.clean"));
		} else {
			let _ = write!(text, " · {}", counts.join(", "));
		}
		text.push_str(&match (&self.upstream, self.ahead, self.behind) {
			(None, ..) => tr!("view.no_upstream").into_owned(),
			(Some(up), 0, 0) => tr!("view.up_to_date", refname = up),
			(Some(up), a, 0) => tr!("view.ahead", ahead = a, refname = up),
			(Some(up), 0, b) => tr!("view.behind", behind = b, refname = up),
			(Some(up), a, b) => tr!("view.diverged", ahead = a, behind = b, refname = up),
		});
		text
	}
}

/// [`Tags`] as drawn, for the next ones to compare with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Tagged {
	profile: String,
	pull:    Option<(u64, String, String)>,
	git:     Option<Checkout>,
}

impl Tagged {
	/// Whether these are what `tags` would draw.
	fn holds(&self, tags: Tags<'_>) -> bool {
		self.profile == tags.profile
			&& match (&self.pull, tags.pull) {
				(Some((n, url, title)), Some(p)) => *n == p.number && url == p.url && title == p.title,
				(None, None) => true,
				_ => false,
			}
			&& self.git.as_ref() == tags.git
	}

	/// Takes `tags`, reusing the strings' buffers.
	fn set(&mut self, tags: Tags<'_>) {
		tags.profile.clone_into(&mut self.profile);
		self.pull = tags
			.pull
			.map(|p| (p.number, p.url.to_owned(), p.title.to_owned()));
		self.git = tags.git.cloned();
	}
}

/// A [`Place`] as drawn, for the next one to compare with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Placed {
	label: String,
	path:  String,
	icon:  Icon,
}

impl Placed {
	/// Whether this is `place`.
	fn holds(&self, place: Place<'_>) -> bool {
		self.label == place.label && self.path == place.path && self.icon == place.icon
	}

	/// Becomes `place`, reusing the strings' buffers.
	fn set(&mut self, place: Place<'_>) {
		place.label.clone_into(&mut self.label);
		place.path.clone_into(&mut self.path);
		self.icon = place.icon;
	}
}

/// Host state for one [`View::sync`] or [`View::fit`].
#[derive(Clone)]
pub struct Env<'a> {
	/// The screen's surfaces: blobs and the clock.
	pub surfaces:          &'a Surfaces,
	/// Dark theme.
	pub dark:              bool,
	/// Reduce Motion (Tern's setting or the system's): regions carry
	/// `.sf-still`, so spinners, pulses and shimmers hold still; timers still
	/// tick.
	pub reduce_motion:     bool,
	/// The terminal's font size (px): the text at `--sf-fs`, on the
	/// terminal's cell.
	pub font:              f32,
	/// The host's interface font size (px): what the regions zoom by
	/// ([`Env::zoom`]), as the host's own sheets do.
	pub ui_font:           f32,
	/// The terminal's cell (w, h) in px.
	pub cell:              Size,
	/// The terminal face's own advance (px) at `font`, which the host's Cell
	/// width adjusted into `cell.w` (`cell.w` when unadjusted): machine text
	/// spaces its letters by the difference (`--sf-ls`) to keep to the cells.
	pub advance:           f32,
	/// Document time (ms, `ui.now`).
	pub now:               f64,
	/// Whether the pane is shown (motion pauses when not).
	pub visible:           bool,
	/// Tern's "Markdown headings" setting: `md` headings scale with their
	/// level; off (the default), they stay body size and are annotated
	/// (`.sf-h-annotated` on the regions: a dim `#` marker, bold heading
	/// color), as omp's terminal render does.
	pub sized_headings:    bool,
	/// Tern's "Markdown colors" setting: the chat styles draw `md` headings,
	/// inline code and list bullets in the host theme's `--omp-mdHeading`,
	/// `--omp-mdCode` and `--omp-mdListBullet` (`.sf-md-theme` on the
	/// regions); off, in the text color, omp's hues kept for code syntax,
	/// diff signs and status tones.
	pub theme_markdown:    bool,
	/// Tern's "Edits" setting for `diff` nodes whose `mode` is absent or
	/// `auto`: side by side when the block is wide enough; off, inline.
	pub split_diffs:       bool,
	/// Draw omp's swipe-card asks as plain questions with labeled buttons.
	pub plain_ask:         bool,
	/// Tern's "Tab width" setting: columns per tab stop in `code`, `diff`,
	/// Markdown code, ANSI output and code run output. Diffs draw their
	/// indent guides by it; pre-rendered `rows` keep their authored geometry.
	pub tab_width:         u8,
	/// Tern's work "Folded" choice: runs of tool calls and thoughts in
	/// `main` read as one line per step under one "Worked for …" head, the
	/// step running whole, folding to the head once the agent goes on after
	/// the run ([`crate::fold`]), in every chat style; off ("Separate"),
	/// every block shows.
	pub fold_work:         bool,
	/// Tern's "Fold finished work" setting: with [`Env::fold_work`], a run
	/// the agent no longer works on reads as its head and the line of the
	/// steps it holds (their tools' icons and "+12"), every step it holds
	/// but those the user opened; a click on the head lines them up. Off, a
	/// finished run shows the lines of its last few steps.
	pub fold_finished:     bool,
	/// Tern's thinking "Inline" choice: thoughts (sections whose chat part
	/// is `thought`, [`is_thought`]) never fold, whatever their `collapsed` prop
	/// says ([`Cx::held_open`]); `.sf-thoughts-open` on the regions drops a
	/// finished thought's head and sets its text flush with the answer, the
	/// live one keeping its spinner and timer; in a run ([`Env::fold_work`])
	/// a thought's steps read among the tool lines, not as a "Thought for 3s"
	/// line. Off (the default), they fold as the program says.
	pub expand_thoughts:   bool,
	/// Tern's "Thought lines" setting: how many lines a folded step of a
	/// thought (its rail, `kinds/md/rail.rs`) shows before its ellipsis; 0
	/// reads as 1.
	pub thought_lines:     u8,
	/// Tern's "Wrap code" setting: `code` blocks without a `wrap` of their
	/// own and Markdown fences wrap long lines at the block's width
	/// (`.sf-wrap-code` on the regions) instead of scrolling sideways. A
	/// program's explicit `wrap` wins.
	pub wrap_code:         bool,
	/// Tern's "Message times" setting: which messages show their footer, with
	/// the time, without a hover or a tap.
	pub times:             MessageTimes,
	/// Tern's "Chat style": how a transcript reads (the regions' `sf-chat-*`
	/// class; `omp-chat-*.css` draw each). Command blocks take none.
	pub chat:              Chat,
	/// The host pane is the one being typed in (its tab's focus).
	/// Unfocused (`.sf-unfocused` on the regions), carets hold steady and,
	/// with [`Env::fold_unfocused`], the composer folds.
	pub focused:           bool,
	/// Tern's "Keep composer open" setting, inverted: unfocused
	/// ([`Env::focused`] false), the dock's composer folds to one row — the
	/// caption, a preview of any unsent draft, and the usage — giving its
	/// room to the transcript (`.sf-folded` on the regions, [`sync_fold`]).
	/// Off, an unfocused composer stays open.
	pub fold_unfocused:    bool,
	/// The host window has keyboard focus. Blurred (`.sf-blurred` on the
	/// regions), carets hold steady and stop waking frames to blink.
	pub window_focused:    bool,
	/// The host is a phone shell (Tern's `html.tn-phone`): touch-sized rows,
	/// sheets, and taps that apply at once.
	pub phone:             bool,
	/// The host's pane is a card that grows with what the chat shows (Tern's
	/// quick terminal, Summon): `.sf-compact` on the regions. An empty
	/// chat is its composer alone, omp's notices folded into a chip in its
	/// bar ([`sync_notes`]); a conversation takes tighter spacing.
	pub compact:           bool,
	/// The folded composer's session title and activity, except on a phone,
	/// whose top bar names the session.
	pub caption:           Caption<'a>,
	/// Where the program works, as the host names it: a chip in the dock's
	/// composer bar ([`sync_place`], `.sf-place`) that asks to move the
	/// session elsewhere ([`Output::MoveSession`]).
	pub place:             Place<'a>,
	/// Where the program works, absolute; empty when the host doesn't know.
	/// The review of a run's recorded changes reads the paths below it
	/// relative to it ([`crate::work_changes`]).
	pub dir:               &'a str,
	/// What else the host knows of the program (its omp profile, its
	/// branch's pull request): chips in the composer bar after the place
	/// ([`sync_tags`], `.sf-tags`).
	pub tags:              Tags<'a>,
	/// Tern's "Chat width": how wide the chat style's column runs
	/// (`.sf-width-wide`, `.sf-width-full` on the regions).
	pub chat_width:        ChatWidth,
	/// How an empty Reader chat opens (`.sf-intro-*` on the regions): Tern
	/// picks one per launch unless its "Welcome intro" setting names one.
	pub intro:             Intro,
	/// Tern's "omp settings" choice: a program's settings page in `layer`
	/// (omp's `/settings`) opens as a window centered over the pane on a dim
	/// backdrop (`.sf-prefs.sf-window`), the pane's content staying whole
	/// under it; off, a sheet docked at the pane's right edge that the
	/// content narrows beside ([`View::aside`]).
	pub settings_window:   bool,
	/// Tern's "Native composer editing" setting: editors keep a native
	/// selection ([`crate::kinds::editing`], [`View::edit`]) and a click
	/// places their caret, for a program that applies `edit` events
	/// ([`Surfaces::features`]), and undo goes to one that applies `undo`
	/// events; off, or for any other program, every key and click is the
	/// program's.
	pub native_editing:    bool,
	/// Tern's "Composer" setting: omp's composer draws its Markdown as it
	/// will read (emphasis, code, links, headings, lists, quotes styled; the
	/// syntax hidden until the caret reaches it, [`crate::kinds::editor`]);
	/// off, the text as typed.
	pub markdown_composer: bool,
	/// Tern's "Open links with" setting: a plain click on a link (a
	/// markdown `a[href]`, an `href` span) opens it ([`State::link_click`]);
	/// off, only ⌘-click.
	pub plain_links:       bool,
	/// The host runs shell code where the program works: the `sh`, `bash`
	/// and `zsh` fences of `main`'s markdown offer Run ([`kinds::run`],
	/// [`Output::Run`]). Off for a program on another machine.
	pub run_code:          bool,
	/// Tern's "Native command output" setting: a `block` shows its lens's
	/// native view; off, its raw output. A block the user switched with its
	/// Native/Raw control keeps that choice ([`kinds::block`]).
	pub native_output:     bool,
	/// The host's Markdown images (kit's [`OnImage`]): an `md` node
	/// resolves the sources of its `![alt](src)` images through it — a
	/// path, `file://`, `data:` or an address — and the host decodes them
	/// off the UI thread, answering [`Picture::Loading`] until the pixels
	/// are uploaded. `None`: every image shows its chip.
	///
	/// [`Picture::Loading`]: stencil_markdown_view::Picture::Loading
	pub images:            Option<OnImage>,
	/// What the host's images have drawn from: a version the host bumps
	/// when an image lands ([`Env::images`]). A view that sees a new one
	/// asks its `md` images for their pixels again
	/// ([`kinds::md::arrived`]).
	pub images_version:    u64,
	/// The host can attach to the program's prompt (a phone's or tablet's
	/// photos, camera and files; a picture pasted as an image to a program
	/// that reads pastes, as omp does): the dock's composer bar leads with
	/// a + button ([`sync_attach`], [`Output::Attach`]).
	pub attach:            bool,
	/// The host edits the composer's draft in an editor of its own
	/// ([`View::draft`]; Tern's, ⌃G): once the draft runs past a line, the
	/// composer's top right shows an expand button ([`sync_expand`],
	/// [`Output::EditDraft`]).
	pub draft_editor:      bool,
	/// Where the program runs, when its files and `localhost` are not this
	/// machine's: `web` nodes' pages load their addresses through it
	/// ([`stencil_webview::WebDocument::set_web_addresses`]). `None`: as
	/// written.
	pub web:               Option<&'a stencil_webview::WebAddresses>,
}

/// The host's session label and activity for the folded composer.
#[derive(Clone, Copy, Debug, Default)]
pub struct Caption<'a> {
	/// The title without its leading icon.
	pub title: &'a str,
	/// The title's icon as text, empty for an unadorned title.
	pub glyph: &'a str,
	/// The session's turn state, when the host can report one.
	pub state: Option<CaptionState>,
}

/// What to highlight in the folded composer's session label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionState {
	/// No turn is running and no result needs attention.
	Idle,
	/// The agent is working on a turn.
	Working,
	/// The agent finished a turn.
	Finished,
	/// The agent could not finish a turn.
	Failed,
}

impl CaptionState {
	/// The caption's `data-turn` value.
	const fn key(self) -> &'static str {
		match self {
			Self::Idle => "idle",
			Self::Working => "working",
			Self::Finished => "finished",
			Self::Failed => "failed",
		}
	}
}

impl Env<'_> {
	/// Effective work folding and thought expansion: rewind exposes every
	/// selectable item.
	fn transcript_folds(&self, surface: &Surface) -> (bool, bool) {
		if crate::rewind::is_page(surface) {
			(false, true)
		} else {
			(self.fold_work, self.expand_thoughts)
		}
	}

	/// The regions' CSS `zoom`: the interface's font size over
	/// [`DESIGN_FONT`].
	pub fn zoom(&self) -> f32 {
		self.ui_font.max(1.0) / DESIGN_FONT
	}
}

/// How a chat transcript (omp's `main`, composer and status) is drawn. One
/// document, three skins: each sets its region class and its own sheet
/// restyles the same DOM.
#[derive(
	Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Chat {
	/// A conversation to read: Geist prose on a centered measure, tool calls
	/// as quiet rows with source cards, a rounded two-row composer and a
	/// footer of facts (`omp-chat-reader.css`).
	#[default]
	Reader,
	/// An activity timeline: every block a node on one rail, results as a
	/// tight table, the composer docked flush with the status line as its
	/// toolbar (`omp-chat-spine.css`).
	Spine,
	/// omp's terminal look: one mono face, a glyph gutter, tree rules,
	/// a prompt line and a flat segmented status bar
	/// (`omp-chat-console.css`).
	Console,
}

impl Chat {
	/// Every style, in the picker's order.
	pub const ALL: [Self; 3] = [Self::Reader, Self::Spine, Self::Console];

	/// The name users see.
	pub fn label(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Reader => tr!("view.reader"),
			Self::Spine => tr!("view.spine"),
			Self::Console => tr!("view.console"),
		}
	}

	/// The band the dock keeps clear at its top (px) as the transcript runs
	/// on under it, fading out, behind the rows floating over the composer
	/// (HUD, queue, working row), down to the composer's column
	/// ([`View::floor`]) or, under a floating composer card, past it
	/// ([`Self::docking`]), instead of ending at a hard edge above the dock.
	/// This style's sheet keeps it clear (its `.sf-dock` padding) for a dock
	/// with nothing over the composer. `None`: the transcript ends at the
	/// dock (Console's flush prompt line).
	pub const fn underlap(self) -> Option<f32> {
		match self {
			Self::Reader => Some(24.0),
			Self::Spine => Some(20.0),
			Self::Console => None,
		}
	}

	/// How this style's dock sits in the pane: the Reader's composer card
	/// floats clear of its edges, the scrollbar and the transcript running
	/// on beside and under it to the pane's bottom, and waits in the pane's
	/// middle while nothing is said yet ([`View::slot`]); the other docks lie
	/// flush across it.
	pub const fn docking(self) -> Docking {
		match self {
			Self::Reader => Docking::Floating,
			Self::Spine | Self::Console => Docking::Flush,
		}
	}

	/// Whether this style frames the composer's prompt line alone (Console's
	/// box, the attachments and the context line over it outside), rather
	/// than the whole composer: the expand button ([`sync_expand`]) stays in
	/// the frame.
	const fn frames_line(self) -> bool {
		matches!(self, Self::Console)
	}

	/// Whether code block heads are icons unless their node says otherwise:
	/// not Console's, which spell the fence out (```` ```rust ````).
	pub(crate) const fn icon_heads(self) -> bool {
		!matches!(self, Self::Console)
	}

	/// The class the regions carry.
	const fn class(self) -> &'static str {
		match self {
			Self::Reader => "sf-chat-reader",
			Self::Spine => "sf-chat-spine",
			Self::Console => "sf-chat-console",
		}
	}
}

/// How wide a chat's column runs ([`Env::chat_width`]).
///
/// The transcript keeps to it, centered in the pane, as does the composer
/// (Reader's on a narrower box). Each style's sheet sets the widths.
#[derive(
	Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum ChatWidth {
	/// A reading column: Reader's on 880px, its composer 736px; Spine's 920px
	/// column, its prose on 760px; Console's 1040px.
	#[default]
	Standard,
	/// A broader one: Reader's on 1000px, its composer 856px; Spine's 1240px
	/// column, its prose on 1080px; Console's 1240px.
	Wide,
	/// The pane's whole width, the prose with it; Reader's composer 144px
	/// narrower (at least 736px).
	Full,
}

impl ChatWidth {
	/// Every width, in the picker's order.
	pub const ALL: [Self; 3] = [Self::Standard, Self::Wide, Self::Full];

	/// The name users see.
	pub fn label(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Standard => tr!("view.standard"),
			Self::Wide => tr!("view.wide"),
			Self::Full => tr!("view.full_width"),
		}
	}

	/// The class the regions carry for it; none for the standard column.
	const fn class(self) -> Option<&'static str> {
		match self {
			Self::Standard => None,
			Self::Wide => Some("sf-width-wide"),
			Self::Full => Some("sf-width-full"),
		}
	}
}

/// Geometry a control in `layer` requests independently of the size it was
/// given.
#[derive(Clone, Copy)]
pub(crate) enum Float {
	/// A card anchored to a node or an editor's caret (the composer's
	/// autocomplete), which [`kinds::overlay`] places on the side of its
	/// anchor with more room: the anchor's top and bottom edges (px under
	/// the pane's top) and the room the card takes beside it, whole (px).
	Anchored {
		/// The anchor's top edge.
		top:    f32,
		/// The anchor's bottom edge.
		bottom: f32,
		/// The card's natural height, its gap and its margin.
		room:   f32,
	},
	/// A standalone panel: enough room for its content and outer insets.
	Panel { height: f32 },
	/// A full-pane page or sheet.
	Sheet,
}

impl Float {
	/// A docked composer needs room above its anchor; an opening composer
	/// stays at the top and needs room below. Use the layer from the same
	/// layout as the anchor, not the next window frame in the resize ease.
	fn height(self, layer: f32, composer_at_top: bool) -> f32 {
		match self {
			Self::Anchored { bottom, room, .. } if composer_at_top => bottom + room,
			Self::Anchored { top, room, .. } => (layer - top).max(0.0) + room,
			Self::Panel { height } => height,
			Self::Sheet => f32::INFINITY,
		}
	}
}

/// How an empty Reader chat opens ([`Env::intro`]).
///
/// A burst over the pane in one medium as omp's welcome arrives, its mark
/// landing in the lockup and keeping the medium until the first prompt, a
/// band of it left over the horizon. `omp-chat-reader.css` draws each with
/// `omp-intro()`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Intro {
	/// A ring of ASCII glyphs bursting over the pane, leaving glyph clouds
	/// over the horizon.
	#[default]
	Shockwave,
	/// A printhead printing braille hills, low hills staying over the
	/// horizon.
	DotMatrix,
}

impl Intro {
	/// Every intro.
	pub const ALL: [Self; 2] = [Self::Shockwave, Self::DotMatrix];

	/// The class Reader's regions carry for it (`omp-chat-reader.css` maps it
	/// to `omp-intro()`'s medium).
	const fn class(self) -> &'static str {
		match self {
			Self::Shockwave => "sf-intro-shockwave",
			Self::DotMatrix => "sf-intro-dot-matrix",
		}
	}
}

/// What the view hands the host ([`View::take`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Output {
	/// A TSP event for the program (`Screen::surface_event`), `sf` set.
	Event(Value),
	/// Text the user typed into a field that kept it while the program could
	/// not read input (`typeahead`), to send the program as typed
	/// (`Terminal::write`) now that it can.
	Typed(String),
	/// Press Escape for the program, as the keyboard would: a press on the
	/// backdrop of a panel that closes on a click outside it (an omp
	/// report sheet such as `/context`, [`kinds::overlay`]), which the
	/// program closes on Escape.
	Escape,
	/// Press these keys for the program, in order, as the keyboard would:
	/// a touch control standing in for keys the program reads (the phone's
	/// rewind steppers and branch pills).
	Press(Vec<stencil_term::Key>),
	/// Put `text` on the clipboard (the `copy` action).
	Copy {
		/// What to copy.
		text: String,
		/// The node it came from, for the host to show the copy on
		/// ([`View::rect`]); `None` when the control that copied says so
		/// itself (a code block's Copy button reads "Copied").
		node: Option<String>,
	},
	/// Open this URL or path (the `open` action, ⌘-click). `mods` are the keys
	/// the click held, for hosts that open elsewhere by them (Tern: a
	/// `file://` URL in a file block, ⌥ beside).
	Open {
		/// The URL or path.
		target: String,
		/// The modifiers held (none for a menu's `open`).
		mods:   Modifiers,
	},
	/// Open a file path detected in a command's raw terminal output.
	OpenOutputPath {
		/// The directory captured for the command, if the shell reported one.
		cwd:   Option<String>,
		/// The paths to check, in order of preference.
		paths: stencil_termview::mini::OutputPaths,
		/// The modifiers the click held.
		mods:  Modifiers,
		/// The mini terminal that owns the click.
		owner: NodeId,
	},
	/// Show this commit in the host's git view (a click on an `md` commit
	/// chip, `` `f474651040` ``): a hash as written, possibly abbreviated,
	/// of the repository at the program's working directory. Nothing
	/// happens when there is none or it holds no such commit.
	OpenCommit {
		/// The hash.
		hash: String,
	},
	/// Review the checkout's changes ([`Tags::git`]'s chip).
	ReviewChanges,
	/// Move the program's session to another directory ([`Env::place`]'s
	/// chip): the host has the user pick one and answers with
	/// [`View::move_session`].
	MoveSession,
	/// Show a context menu at viewport (`x`, `y`); answer with
	/// [`View::menu_chosen`].
	Menu {
		/// The node the menu is for.
		node:  String,
		/// The row of `node` it is for (a `table` row's id), handed back with
		/// the choice.
		item:  Option<String>,
		/// Viewport x (CSS px).
		x:     f32,
		/// Viewport y (CSS px).
		y:     f32,
		/// The node's (or row's) `menu` actions, then Copy.
		items: Vec<MenuItem>,
		/// The element the menu grows out of, when a finger held one for it
		/// (the phone's composer, [`crate::agents::list`]): a host may stand
		/// the menu on its top edge, rising at `x`. `None`: a context menu at
		/// the point.
		from:  Option<NodeId>,
	},
	/// Show the focused field's text menu at viewport (`x`, `y`): a finger
	/// held still in that `editor` or `input` and lifted, or held on the
	/// dock's composer around it while it lists no agents
	/// ([`composer_hold`]). The host offers
	/// Paste, and Cut, Copy and Select All as [`View::accepts`] takes them
	/// (native editing over a selection, text to select), in place of its
	/// own context menu.
	FieldMenu {
		/// Viewport x (CSS px).
		x: f32,
		/// Viewport y (CSS px).
		y: f32,
	},
	/// Scroll the pane so node `id` shows ([`View::offset`]), or the part
	/// `span` of it.
	Reveal {
		/// The node.
		id:   String,
		/// The part to show, `(top, height)` px down the node's box (a row
		/// of a table drawing only the rows near the viewport); `None`: all
		/// of it.
		span: Option<(f32, f32)>,
		/// Where it should land.
		at:   RevealAt,
	},
	/// Show an image large (the `zoom` action, a click on an `image`): `images`
	/// are it and the images beside it (an attachment row), in order, the
	/// host stepping through them from `at`.
	Zoom {
		/// The images.
		images: Vec<Zoomed>,
		/// The one clicked.
		at:     usize,
	},
	/// Let the user draw on an image (the `annotate` action on an `image`
	/// the program offers for it): the host shows the picture in its
	/// annotation editor and, when the user is done, sends the program a
	/// `change` for `node` whose `value` is the new picture (`{mime, data,
	/// w, h}`, `data` base64).
	Annotate {
		/// The `image` node.
		node: String,
		/// Its blob id ([`stencil_term::Surfaces::blob`]).
		blob: String,
		/// What it is called (`alt`, else `title`; may be empty).
		name: String,
	},
	/// Show an `md` node's image large (a click on its drawn picture): the
	/// host resolves `src` as it did through [`Env::images`].
	Image {
		/// Its source as written.
		src:  String,
		/// What it is called: its alt text, else its file name.
		name: String,
	},
	/// Show this mermaid diagram large, to pan and zoom (its figure's
	/// Open, or a click on its drawing).
	Diagram(String),
	/// Show the whole text a collapsed paste stands for.
	///
	/// Read-only from a sent prompt (`card: None`), or editable from an
	/// `omp.composer.chip` `kind="paste"` card / inline `paste` atom
	/// (`card: Some(card_id)`).
	Pasted {
		/// The paste's full text.
		text: String,
		/// The composer `omp.composer.chip` card node id when editable.
		card: Option<String>,
	},
	/// Show this SVG figure large, to pan and zoom (a click on its drawing).
	Figure {
		/// A standalone SVG drawn as the figure shows
		/// ([`stencil_diagram_view::figure::to_svg`]).
		svg:    String,
		/// The fence's source, which a viewer may show beside the drawing.
		source: String,
	},
	/// A click on a 3D model figure's drawing (`figure.m3d`, kit markdown's
	/// model fence embed): `figure` is its element, whose fence the host's
	/// model renderer knows (`stencil_model::fence_source`). A host whose
	/// inline models take no input (a phone, where a drag scrolls the
	/// transcript) shows the model large; others leave it be.
	Model {
		/// The `figure.m3d` element.
		figure: NodeId,
	},
	/// Run `code` with `shell` where the program works (a shell code
	/// block's Run, [`Env::run_code`]) and report what becomes of it under
	/// `id` ([`View::ran`]).
	Run {
		/// The run.
		id:    RunId,
		/// What runs it (`<program> -c <code>`).
		shell: Shell,
		/// The code block's code.
		code:  String,
		/// The folder to run it in as its `md` node names it (its `cwd`
		/// prop, as written: `~` and a relative path are the host's to
		/// resolve); `None`: where the program works.
		cwd:   Option<String>,
	},
	/// Attach to the prompt: the composer bar's + ([`Env::attach`]). The
	/// host offers where from (a phone's photos, its camera, its files)
	/// in a menu at the button and hands the program what is chosen: a
	/// picture as a pasted image, a file by its path.
	Attach {
		/// The + button, which the host's menu opens from.
		anchor: NodeId,
	},
	/// Edit the composer's draft in the host's editor: the expand button at
	/// the composer's top right ([`Env::draft_editor`]). The host reads it with
	/// [`View::draft`] and hands it back with [`View::redraft`].
	EditDraft,
	/// Interrupt run `id` (its Stop): what it started gets SIGINT, and is
	/// killed if it does not end soon.
	Stop(RunId),
	/// Run `id`'s code block left the document while it runs: end it; the
	/// view takes no more reports of it.
	Forget(RunId),
	/// Show file `path` in a media viewer mounted as a child of `el`, the
	/// `media` node `node`'s empty slot ([`kinds::viewer`]): sent when the
	/// node mounts and again whenever `path`, `rev` or `link` change, the
	/// viewer already mounted showing the new file.
	Media {
		/// The `media` node.
		node: String,
		/// Its slot (`div.sf-media`), where the viewer mounts.
		el:   NodeId,
		/// The file: absolute, or relative to the program's working
		/// directory.
		path: String,
		/// Show the git object `<rev>:<path in its repository>` instead of
		/// the file on disk (`HEAD`, a sha, `:0` for the index).
		rev:  Option<String>,
		/// Viewers of one surface with the same `link` pan and zoom
		/// together.
		link: Option<String>,
	},
	/// The slot of `media` node `node` went (removed, virtualized away, its
	/// view unmounted): drop the viewer mounted for it. Sent exactly once
	/// per [`Output::Media`] mount; a remount sends [`Output::Media`] again.
	Unmedia {
		/// The `media` node.
		node: String,
	},
	/// A drawing failure replaced the view by its crashed page. The page
	/// takes no keys by itself (a transcript's leaves them at the prompt): a
	/// host whose pane it fills gives them to its runner
	/// ([`View::focus_crash`]).
	Crashed,
	/// Play this haptic: a touch control the view draws was pressed, lifted
	/// or crossed a threshold ([`crate::haptic`]); hosts without an actuator
	/// drop it.
	Haptic(crate::Haptic),
	/// Show this file (a path or `file://` URL) in the host's file browser
	/// (Tern's phone: its Files page at the file's folder, the file marked):
	/// a tool card's Show in Files ([`crate::hold`]).
	ShowInFiles(String),
	/// A full-screen page ([`crate::page`]) opened or closed: a host whose
	/// chrome names the way back (Tern's phone: `‹ Chat`) refreshes it
	/// ([`View::page_open`]).
	Paged,
	/// Engage typing in this pane: unfold the composer and raise the
	/// keyboard (the hold menu's Edit & resend, [`crate::hold`]); hosts
	/// without a soft keyboard focus the composer.
	Compose,
	/// Read file `path` (absolute, a `file://` URL, or relative to the
	/// program's working directory, on the machine the program runs on) as
	/// text and hand it back under `id` ([`View::file_read`]): whole, or
	/// with `limit` at most that many bytes from its start, cut back to its
	/// last whole line. A kind asks with [`State::read_file`] and takes the
	/// answer with [`State::take_read`] on a later sync.
	ReadFile {
		/// The request.
		id:    ReadId,
		/// The file.
		path:  String,
		/// Most bytes to read; `None`: the whole file.
		limit: Option<u64>,
	},
	/// Tell what `path` (as [`Output::ReadFile`] names files) is, under `id`
	/// ([`View::file_stat`]): a link to it wears its icon
	/// ([`crate::files`]).
	StatFile {
		/// The request.
		id:   ReadId,
		/// The path.
		path: String,
	},
	/// Look up commit `hash` (as [`Output::OpenCommit`] names commits) and
	/// hand what it is back under `id` ([`View::commit_read`]): the hover
	/// card of a commit chip shows it ([`crate::hovercard`]).
	ReadCommit {
		/// The request.
		id:   ReadId,
		/// The hash.
		hash: String,
	},
	/// Hand note `id` of `owner` what the reader did to it: a plain click
	/// on its range or its badge, the pointer coming onto it or leaving it
	/// ([`crate::notes`], [`View::set_notes`]).
	Note {
		/// Who set it.
		owner: String,
		/// Its id.
		id:    String,
		/// What happened.
		act:   crate::notes::NoteAct,
	},
}

impl Output {
	/// Whether it is the user's input for the program, lost if it is dropped.
	pub const fn is_input(&self) -> bool {
		matches!(self, Self::Event(_) | Self::Typed(_) | Self::Escape | Self::Press(_))
	}
}

/// What a commit chip's hover card shows of its commit, as the host found
/// it ([`Output::ReadCommit`], [`View::commit_read`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitCard {
	/// The full id.
	pub id:      String,
	/// The author's name.
	pub author:  String,
	/// When it was authored, in Unix seconds.
	pub time:    i64,
	/// The first line of its message.
	pub subject: String,
	/// How many files it changed.
	pub files:   u32,
	/// Lines it added.
	pub adds:    u32,
	/// Lines it removed.
	pub dels:    u32,
}

/// A request asked of the host ([`Output::ReadFile`], [`Output::StatFile`],
/// [`Output::ReadCommit`]). Unique in the process, so readers in several
/// views never take each other's answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReadId(u64);

impl ReadId {
	/// A request id no other request has.
	pub(crate) fn next() -> Self {
		static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
		Self(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
	}
}

/// What a path is, as the host answers an [`Output::StatFile`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
	/// A file (or anything not a folder).
	File,
	/// A folder.
	Dir,
	/// Nothing there, or nothing the host can tell.
	Missing,
}

/// One image of an [`Output::Zoom`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zoomed {
	/// What shows large: its blob's bytes, or an SVG drawn in its host's
	/// colors as the image shows it ([`crate::kinds::media::zoomed`]).
	pub bytes: Arc<[u8]>,
	/// What it is called (`alt`, else `title`; may be empty).
	pub name:  String,
	/// Its file or page (`href`, else `path`), which the host may offer to open.
	pub href:  Option<String>,
}

/// One context-menu entry (also the `menu` kind's rows): an `actions.menu`
/// string or item object ([`parse_menu`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuItem {
	/// The action id ([`View::menu_chosen`] takes it back); empty for a
	/// separator or header.
	pub act:      String,
	/// Its label (a header's title).
	pub label:    String,
	/// What the row is.
	pub row:      MenuRow,
	/// Leading icon name ([`crate::icons::named`]).
	pub icon:     Option<String>,
	/// Shortcut key names, drawn at the right (`["cmd", "L"]`).
	pub keys:     Vec<String>,
	/// A second line under the label (a rich row).
	pub detail:   Option<String>,
	/// A check item's state (`Some` makes it one).
	pub checked:  Option<bool>,
	/// The radio group a check item belongs to (drawn as a dot; choosing it
	/// unchecks the group's others).
	pub radio:    Option<String>,
	/// Disabled: `Some("")`, or `Some(reason)` (its tooltip).
	pub disabled: Option<String>,
	/// A destructive action.
	pub danger:   bool,
	/// Its submenu.
	pub items:    Vec<Self>,
	/// Sibling icon-only actions shown side by side on one unlabeled row.
	/// Each uses `act`, `label` (tooltip and accessible name), `icon`,
	/// `danger` and `hold`.
	pub actions:  Vec<Self>,
	/// On an icon-only action: what a press held past the host's hold time
	/// runs instead (its `act` and `icon`), the button showing that icon
	/// once held.
	pub hold:     Option<Box<Self>>,
}

/// What a [`MenuItem`] is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MenuRow {
	/// A choosable row.
	#[default]
	Item,
	/// A line between groups (`"-"`).
	Separator,
	/// A dim section title (`{"header": "…"}`).
	Header,
}

impl MenuItem {
	/// A plain item: action `act` labeled `label`.
	pub fn new(act: impl Into<String>, label: impl Into<String>) -> Self {
		Self { act: act.into(), label: label.into(), ..Self::default() }
	}

	/// Whether a click can choose it (an enabled item without a submenu or
	/// sibling actions).
	pub fn choosable(&self) -> bool {
		self.row == MenuRow::Item
			&& self.disabled.is_none()
			&& self.items.is_empty()
			&& self.actions.is_empty()
	}
}

/// Reads menu entries.
///
/// `"-"` is a separator, any other string an action id
/// (labeled from it), `{"header": "…"}` a section title, and an item object
/// `{id, label?, icon?, keys?, detail?, checked?, radio?, disabled?, danger?,
/// items?}`; anything else is skipped.
pub fn parse_menu(items: &[Value]) -> Vec<MenuItem> {
	items.iter().filter_map(parse_menu_item).collect()
}

/// Whether entries `items` (as [`parse_menu`] reads them) hide Tern's Copy:
/// an item `copy` with `hidden`, at any depth.
fn hides_copy(items: &[Value]) -> bool {
	items.iter().any(|v| {
		let p = Props(match v.as_object() {
			Some(o) => o,
			None => return false,
		});
		(p.flag("hidden") && p.str("id").or_else(|| p.str("act")) == Some("copy"))
			|| hides_copy(p.arr("items"))
	})
}

/// One entry of [`parse_menu`].
fn parse_menu_item(v: &Value) -> Option<MenuItem> {
	match v {
		Value::String(s) if s == "-" => {
			Some(MenuItem { row: MenuRow::Separator, ..MenuItem::default() })
		},
		Value::String(s) => Some(MenuItem::new(s.clone(), label(s))),
		Value::Object(o) => {
			if o.get("separator").and_then(Value::as_bool) == Some(true) {
				return Some(MenuItem { row: MenuRow::Separator, ..MenuItem::default() });
			}
			let p = Props(o);
			if let Some(h) = p.str("header") {
				return Some(MenuItem {
					row: MenuRow::Header,
					label: h.to_owned(),
					..MenuItem::default()
				});
			}
			// A hidden item is left out (a hidden `copy` leaves Tern's out
			// too: [`hides_copy`]).
			if p.flag("hidden") {
				return None;
			}
			let act = p.str("id").or_else(|| p.str("act"))?.to_owned();
			let radio = p.str("radio").map(str::to_owned);
			let checked = match o.get("checked") {
				Some(Value::Bool(b)) => Some(*b),
				_ if radio.is_some() => Some(false),
				_ => None,
			};
			Some(MenuItem {
				label: p.str("label").map_or_else(|| label(&act), str::to_owned),
				icon: p.str("icon").map(str::to_owned),
				keys: match o.get("keys") {
					Some(Value::String(k)) => vec![k.clone()],
					_ => p
						.arr("keys")
						.iter()
						.filter_map(Value::as_str)
						.map(str::to_owned)
						.collect(),
				},
				detail: p.str("detail").map(str::to_owned),
				checked,
				radio,
				disabled: match o.get("disabled") {
					Some(Value::Bool(true)) => Some(String::new()),
					Some(Value::String(r)) => Some(r.clone()),
					_ => None,
				},
				danger: p.flag("danger"),
				items: parse_menu(p.arr("items")),
				actions: Vec::new(),
				hold: None,
				row: MenuRow::Item,
				act,
			})
		},
		_ => None,
	}
}

/// A rendered markdown block under a point ([`View::markdown_at`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownAt {
	/// Rendered bounds of the source copied by the block's context menu.
	pub root:     NodeId,
	/// The block's markdown as written.
	pub markdown: String,
	/// The mermaid source of the diagram under the point, when it is over
	/// one.
	pub diagram:  Option<String>,
	/// The SVG figure under the point, when it is over one: its source and
	/// the palette it draws with.
	pub figure:   Option<(String, stencil_diagram_view::figure::Palette)>,
	/// The table under the point, when it is over one.
	pub table:    Option<CopiedTable>,
	/// The TeX source of the formula under the point (no delimiters), when
	/// it is over one.
	pub tex:      Option<String>,
}

/// A rendered markdown table's clipboard flavors ([`MarkdownAt::table`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopiedTable {
	/// Tab-separated values: a line per row, the header first
	/// ([`stencil_markdown::tsv::table`]).
	pub text: String,
	/// The table as semantic HTML ([`stencil_markdown::html`]).
	pub html: String,
}

/// One rendered surface (see the module docs).
pub struct View {
	/// State shared with the DOM handlers.
	pub(crate) st: Rc<RefCell<State>>,
	/// A failed view's Reload button requests a fresh mount at the next entry.
	reload:        Rc<Cell<bool>>,
	/// The crashed page while the view is failed ([`View::fail`]).
	crash:         Option<Crashed>,
	/// The independently mutable document last synced or fitted.
	read:          Option<InstanceUid>,
}

/// A failed view's crashed page ([`View::fail`]).
struct Crashed {
	/// The page, in `main`.
	page: NodeId,
	/// Its runner.
	game: crate::dino::Dino,
	/// Why it failed (the page's details line).
	why:  String,
}

/// Additional triggers for a kind's fit, besides its own render and changes
/// to layout geometry or laid-out availability anywhere in its DOM subtree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FitWhen {
	/// When the region's width changed.
	pub resize:   bool,
	/// When the visible interval changed, including nested scrolling.
	pub scroll:   bool,
	/// On every fit pass (overlays following anchors).
	pub always:   bool,
	/// When any of the view's dock or layer regions laid out (a tray whose
	/// tier and context line follow the pane's height and the composer's box,
	/// without running on steady frames when nothing in the dock or layer
	/// moved).
	pub regions:  bool,
	/// When this engine virtual container the kind mounts rows into wants
	/// other items than it holds, or its items' extents moved
	/// ([`stencil_ui::Document::items_revision`]): rows following the clip
	/// viewport without a fit on every pass.
	pub items:    Option<NodeId>,
	/// When the node's own box changed size since the last fit pass (a sheet
	/// filling the pane that windows rows by its scroller's height: a pane
	/// growing taller keeps every region's width).
	pub box_size: bool,
}

/// What a render call is for. The walk makes it from the node's own
/// revision against the one the element last showed ([`Mounted`]'s
/// `version`); a kind never takes it as word that what it derived is
/// current, only as why it is called. A kind that draws its children in its
/// own slot, or none, renders only when its own props or text are newer
/// (or on [`Pass::REDRAW`]), so it patches whatever it is called with,
/// keying any cache of its own by [`stencil_term::Document::node_epoch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pass {
	/// The node was just mounted: build everything.
	pub first: bool,
}

impl Pass {
	/// A drawn node drawn again for an input beside its props: the
	/// document's focus moved to or from it. Patches without rebuilding.
	pub(crate) const REDRAW: Self = Self { first: false };
}

/// A node's local-state identity: its sibling-scoped key, or its id.
#[derive(Clone, Default)]
pub struct LocalKey<'a> {
	/// The parent of a keyed node; `None` for an unkeyed node.
	parent: Option<Cow<'a, str>>,
	/// The `key` prop, or the node id when unkeyed.
	value:  Cow<'a, str>,
}

impl LocalKey<'_> {
	/// Retains this identity for a DOM handler or a local-state write.
	pub fn into_owned(self) -> LocalKey<'static> {
		LocalKey {
			parent: self.parent.map(|parent| Cow::Owned(parent.into_owned())),
			value:  Cow::Owned(self.value.into_owned()),
		}
	}

	/// The identity of part `part` of this node (a `message`'s reaction chip),
	/// for local state kept per part.
	pub fn part(&self, part: &str) -> LocalKey<'static> {
		LocalKey {
			parent: self
				.parent
				.as_ref()
				.map(|parent| Cow::Owned(parent.to_string())),
			value:  Cow::Owned(format!("{}\u{1f}{part}", self.value)),
		}
	}
}

/// Derives local-state identity without allocating for state lookups.
pub fn local_key(node: &Node) -> LocalKey<'_> {
	match Props(node.props()).str("key") {
		Some(key) => LocalKey {
			parent: Some(Cow::Borrowed(node.parent().unwrap_or_default())),
			value:  Cow::Borrowed(key),
		},
		None => LocalKey { parent: None, value: Cow::Borrowed(node.id()) },
	}
}

/// Whether `node` is a thought: its chat part is `thought` ([`part::chat`]).
pub fn is_thought(node: &Node) -> bool {
	part::chat(node) == Some(part::Chat::Thought)
}

/// Whether `node` is a thought the program hides: one streaming
/// ([`part::live`]) that it sends `collapsed`, as omp does only while its
/// thinking blocks are hidden (a finished hidden thought is not sent at all).
fn hidden_thought(node: &Node) -> bool {
	is_thought(node) && part::live(node) && Props(node.props()).flag("collapsed")
}

/// Boolean view state, with keyed siblings separate from unkeyed node ids.
#[derive(Default)]
pub struct LocalState {
	/// State of keyed nodes, grouped by parent id.
	keyed: HashMap<String, HashMap<String, bool>>,
	/// State of nodes without a `key`.
	ids:   HashMap<String, bool>,
}

impl LocalState {
	/// Reads a local choice without allocating an owned identity.
	pub fn get(&self, key: &LocalKey<'_>) -> Option<&bool> {
		match &key.parent {
			Some(parent) => self.keyed.get(parent.as_ref())?.get(key.value.as_ref()),
			None => self.ids.get(key.value.as_ref()),
		}
	}

	/// Remembers a local choice.
	pub fn insert(&mut self, key: LocalKey<'static>, value: bool) {
		match key.parent {
			Some(parent) => self.keyed.entry(parent.into_owned()).or_default(),
			None => &mut self.ids,
		}
		.insert(key.value.into_owned(), value);
	}

	/// Lets a changed program prop take ownership again.
	pub fn remove(&mut self, key: &LocalKey<'_>) {
		let states = match &key.parent {
			Some(parent) => self.keyed.get_mut(parent.as_ref()),
			None => Some(&mut self.ids),
		};
		if let Some(states) = states {
			states.remove(key.value.as_ref());
		}
	}
}

/// The view's record of one drawn node.
pub struct Mounted {
	/// Its kind when drawn.
	pub kind:               Kind,
	/// Its element's tag ([`kinds::tag`]): another one remounts the node.
	pub tag:                Tag,
	/// How it draws its children ([`kinds::children`]): another way remounts
	/// the node.
	pub children:           Children,
	/// The node's element.
	pub el:                 NodeId,
	/// Where container kinds put their children (default: `el`).
	pub slot:               Option<NodeId>,
	/// The birth of this node, even if it is only a folded stub.
	born:                   EpochId,
	/// The `version` drawn.
	pub version:            Option<EpochId>,
	/// The `subtree` stamp drawn.
	pub subtree:            Option<EpochId>,
	/// Children drawn, in order.
	pub kids:               Vec<String>,
	/// When the kind's fit runs (see [`FitWhen`]); `None`: never.
	pub fit:                Option<FitWhen>,
	/// Editors: the caret element (IME placement, `{caret}` anchors).
	pub caret:              Option<NodeId>,
	/// Its element's box size when a fit pass last took it
	/// ([`FitWhen::box_size`]).
	size:                   Size,
	/// The visible interval a scroll-dependent fitter last fitted to, else
	/// last read by a fit pass ([`stencil_ui::Document::visible_part`]).
	pub(crate) sight:       Option<[f32; 2]>,
	/// Its [`FitWhen::items`] container's items revision when a fit pass
	/// last took it.
	items:                  Option<ItemsRevision>,
	/// Subtree layout revision consumed by the last completed fit.
	layout:                 u64,
	/// Dock and layer layout revisions consumed by the last completed fit
	/// ([`FitWhen::regions`]).
	region_rev:             [u64; 2],
	/// Whether the pointer handlers of `actions` are attached.
	handlers:               bool,
	/// Whether the pointer handlers of a `drag` container are attached
	/// ([`crate::drag`]).
	pub(crate) drags:       bool,
	/// Whether the pointer handlers of `actions.swipe` are attached
	/// ([`crate::swipe`]).
	pub(crate) swipes:      bool,
	/// The [`Walk::pass`] that last drew it.
	drawn:                  u64,
	/// A folded block's stand-in element (one starting a unit of `main`'s
	/// items, [`Blocks`]), hydrated in place by `sync_node` when its fold
	/// opens.
	pub(crate) folded_stub: bool,
	/// The kind's decorations leading its slot (a button row's glyph): the
	/// walk projects them onto whichever child comes first after each
	/// placement ([`lead`]).
	pub(crate) lead:        Vec<NodeId>,
	/// Kind-specific state.
	pub state:              Option<Box<dyn Any>>,
}

impl Mounted {
	/// The kind state as `T`, created by `Default` when absent (or of another
	/// type).
	pub fn state<T: Default + 'static>(&mut self) -> &mut T {
		if !self.state.as_ref().is_some_and(|s| s.is::<T>()) {
			self.state = Some(Box::new(T::default()));
		}
		self
			.state
			.as_mut()
			.and_then(|s| s.downcast_mut::<T>())
			.expect("state of type T")
	}

	/// The kind state as `T`, if present.
	pub fn get<T: 'static>(&self) -> Option<&T> {
		self.state.as_ref()?.downcast_ref::<T>()
	}

	/// Whether nothing `when` has a fit pass run this node's fit for moved
	/// since the last pass took it ([`fit_pass`]): its subtree's layout, its
	/// box's size, what its clip viewports show of it, its rows' extents.
	/// Reads the layout as last flushed and takes nothing.
	fn fitted(&self, ui: &stencil_ui::Document, regions: [NodeId; 3], when: FitWhen) -> bool {
		ui.layout_revision(self.el) == self.layout
			&& (!when.regions
				|| [ui.layout_revision(regions[1]), ui.layout_revision(regions[2])] == self.region_rev)
			&& (!when.box_size || self.size == ui.box_size(self.el))
			&& (!when.scroll || self.sight == fit_sight(ui, self.el))
			&& when
				.items
				.is_none_or(|c| self.items == ui.items_revision(c))
	}
}

/// A pointer action waiting for the document (resolved in the next sync).
struct Act {
	/// The node.
	id:   String,
	/// The row of the node it acts on (a `table` row's id): the event names
	/// it as `item`.
	item: Option<String>,
	/// What it does.
	what: Do,
	/// The modifiers held.
	mods: Modifiers,
}

/// What an [`Act`] does.
enum Do {
	/// Runs this action (`toggle`, `copy`, `open`, `zoom`, `select`,
	/// `activate` or custom).
	Action(String),
	/// Sends a `diff` line's action with its fields (`side`, `old`, `new`):
	/// `actions.line` ([`crate::kinds::diff`]).
	Line(String, serde_json::Map<String, Value>),
	/// Opens the Spotlight results of the work run holding these blocks
	/// ([`crate::fold::spotlight_run`]).
	Spotlight(Vec<String>),
	/// Reports a control the user flipped ([`kinds::el::changed`]).
	Flip,
	/// Copies a thought's text ([`crate::thoughts::text`]): its Copy button.
	CopyThought,
	/// Zooms the image, stepping through these image nodes rather than the
	/// images beside it: a work fold's pictures, which several replies hold
	/// ([`crate::fold`]).
	Zoom(Rc<[String]>),
	/// Opens an inline `paste` atom at UTF-16 `from` in the focused composer
	/// `editor` for editing ([`Output::Pasted`]).
	EditPaste(usize),
}

/// A node's `actions` prop.
#[derive(Clone, Debug, Default)]
struct Actions {
	/// Primary click.
	click:    Option<String>,
	/// Double click.
	dblclick: Option<String>,
	/// Context-menu entries.
	menu:     Vec<MenuItem>,
	/// Whether the context menu ends in Tern's Copy (no hidden `copy` item:
	/// [`hides_copy`]).
	copy:     bool,
}

/// The composer bar's model and effort chips as last drawn, which an open
/// ask shows read-only in the bar's absence ([`sync_ask_bar`]).
#[derive(Clone, Default, PartialEq)]
struct BarChips {
	/// The model chip's icon name (its first `icon`).
	icon:   String,
	/// The model chip's text.
	model:  String,
	/// The session's thinking level ([`kinds::effort::session`]).
	level:  String,
	/// The effort chip's text.
	effort: String,
}

/// The read-only copy of the bar's chips in an open ask, as drawn
/// ([`sync_ask_bar`]).
struct AskBar {
	/// `div.sf-ask-bar`.
	el:    NodeId,
	/// What it shows.
	shown: BarChips,
	/// Its effort glyph.
	glyph: kinds::effort::Glyph,
}

/// The folded composer's caption as drawn ([`sync_caption`]).
struct CaptionView {
	/// `div.sf-caption`.
	el:     NodeId,
	/// The name it shows ([`Env::caption`]; on a phone, who a message goes
	/// to).
	name:   String,
	/// The name's leading glyph, if any.
	glyph:  String,
	/// The last turn state drawn on the caption.
	turn:   Option<CaptionState>,
	/// The draft preview it shows ([`draft`]).
	draft:  String,
	/// The composer's editor, which a click on the caption focuses.
	editor: Option<String>,
	/// The dock's status column it shows on a phone while folded
	/// ([`port`]).
	status: Option<String>,
	/// The composer's usage it shows under the turn's time meanwhile.
	usage:  Option<String>,
}

/// Everything the view keeps between syncs, shared with its handlers: the
/// core the kinds draw with, then one group per concern.
pub struct State {
	/// The surface's wire id (`sf` of events).
	pub sf:                String,
	/// `.sf-main`, `.sf-dock`, `.sf-layer`.
	pub regions:           [NodeId; 3],
	/// Visible result rows in a small desktop chat's popup; the list still owns
	/// all entries.
	pub(crate) popup_rows: Option<u8>,
	/// The regions' scope token ([`SCOPE_ATTR`]), which the program's
	/// stylesheets are confined below.
	pub(crate) scope:      String,
	/// Drawn nodes by id.
	pub nodes:             Nodes,
	/// Queued output.
	pub out:               Vec<Output>,
	/// DOM changed outside a sync (local toggles); the next sync reports it.
	pub dirty:             bool,
	/// Nodes whose fit must run next sync (local changes).
	pub refit:             Vec<String>,
	/// The terminal's line height (px): the grid the mono kinds draw on.
	/// Region text lines are [`Self::line_css`].
	pub line:              f32,
	/// The regions are sans (`o` `font:"sans"`, class `sf-sans`): base text
	/// in the UI face on [`SANS_LINE`] lines, code kinds still mono.
	pub sans:              bool,
	/// The regions' zoom ([`Env::zoom`]). Measured lengths are window px; a
	/// length written into a region's styles is divided by it ([`Self::css`]),
	/// and the sheets' px constants mirrored in code are multiplied by it.
	pub zoom:              f32,
	/// The host's flags as of the last sync ([`Host`]).
	pub host:              Host,
	/// The settings the DOM was drawn with ([`Look`]).
	pub(crate) look:       Look,
	/// What the last sync drew from ([`Synced`]).
	sync:                  Synced,
	/// The document walk's bookkeeping besides `nodes` ([`Walk`]).
	walk:                  Walk,
	/// What comes to and leaves the dock ([`DockMotion`]).
	dock_motion:           DockMotion,
	/// The dock's composer and the decos around it ([`Composer`]).
	pub(crate) composer:   Composer,
	/// The fit pass's registry and idle record ([`Fits`]).
	fit:                   Fits,
	/// `main`'s blocks, marks, fill and folds ([`Transcript`]).
	pub transcript:        Transcript,
	/// The `reveal` and `scroll` requests and the find match ([`Scrolling`]).
	pub(crate) scrolling:  Scrolling,
	/// Keyboard focus and the editors the host's text input draws in
	/// ([`Editing`]).
	pub editing:           Editing,
	/// Pointer actions ([`Pointer`]).
	pointer:               Pointer,
	/// Local view choices that outlive rebuilds ([`Local`]).
	pub local:             Local,
	/// What the kinds draw from outside the document ([`Resources`]).
	pub(crate) resources:  Resources,
	/// What advances on the document clock ([`Clocks`]).
	pub clocks:            Clocks,
	/// Rail steps that opened or folded since the last layout, with the
	/// height (layout px) they showed, to ease from ([`kinds::md::ease`]).
	pub(crate) rail_moves: Vec<(NodeId, f32)>,
	/// The view's own furniture around the document's nodes ([`Chrome`]).
	pub(crate) chrome:     Chrome,
	/// A panic while drawing ([`View::isolated`]).
	fault:                 Fault,
}

/// The host's flags as of the last sync, which handlers read between syncs.
#[derive(Default)]
pub struct Host {
	/// [`Env::phone`] at the last sync: long presses open the hold menu.
	pub(crate) phone:      bool,
	/// [`Env::visible`] at the last sync. Out of sight, a host lays the view
	/// out for a capture or to warm it up, so what comes to the dock or
	/// leaves it does so at once
	/// ([`State::out_of_sight`]).
	visible:               bool,
	/// The host took the view out of sight ([`View::away`]) and has not
	/// synced it in sight since.
	away:                  bool,
	/// The frame (document ms) whose sync brought the view back into sight
	/// after [`View::away`]: until a later frame, what arrived meanwhile
	/// shows as arrived ([`State::out_of_sight`]).
	back:                  Option<f64>,
	/// The document shown on return or a conversation switch. Its blocks
	/// are not live arrivals even if mounted several frames later.
	settled_through:       Option<EpochId>,
	/// The document whose notices are old news ([`State::old_notice`]): the
	/// one settled, or the one the view first came into sight with. Apart
	/// from [`Self::settled_through`], as a chat that comes in sight
	/// ([`View::open_cold`]) settles its messages but shows its notices, and
	/// one still at its opening hides its old notices but plays the rest.
	notices_through:       Option<EpochId>,
	/// [`Surface::listens`] at the last sync, or the surface hibernated
	/// (its controls' events are the host's to wake the program with):
	/// controls flip only then.
	pub(crate) listens:    bool,
	/// [`Surface::is_hibernated`] at the last sync: no program advances its
	/// timers, rates or streams ([`View::tick`]), and its composer edits
	/// locally ([`View::local_draft`]).
	pub(crate) hibernated: bool,
	/// Document time (ms) of the first sync after the program was lost for
	/// good ([`Surfaces::lost`](stencil_term::Surfaces::lost)): its timers
	/// and animations hold from then on.
	pub(crate) lost_at:    Option<f64>,
	/// The link to the program is lost ([`View::set_offline`]): its editors
	/// edit their drafts here until it is back.
	pub(crate) offline:    bool,
	/// [`Env::native_editing`] at the last sync, for a program that applies
	/// `edit` events.
	pub native_edit:       bool,
	/// The events the program applies beyond the core set.
	pub(crate) features:   ProgramFeatures,
	/// [`Env::plain_links`] at the last sync.
	plain_links:           bool,
	/// A copy of a view shown elsewhere ([`View::mount_copy`]): it shows no
	/// toasts, which the view it copies shows once.
	pub(crate) copy:       bool,
}

impl Host {
	/// Takes a sync's or fit's environment: the first one in sight after
	/// [`View::away`] starts its frame's catch-up, a later frame ends it.
	/// Returns `true` when this call just began the return catch-up.
	fn follow(&mut self, env: &Env<'_>, epoch: EpochId) -> bool {
		if env.visible && std::mem::take(&mut self.away) {
			self.settle(env.now, epoch);
			true
		} else {
			self.expire(env.now);
			false
		}
	}

	/// Show this revision as existing content, not live arrivals.
	fn settle(&mut self, now: f64, epoch: EpochId) {
		self.back = Some(now);
		self.settled_through = Some(epoch);
		self.notices_through = Some(epoch);
	}

	/// Ends the catch-up of a frame before `now` ([`Host::back`]).
	fn expire(&mut self, now: f64) {
		if self.back.is_some_and(|at| at != now) {
			self.back = None;
		}
	}
}

/// The host settings the DOM was drawn with: a new one redraws what it
/// changes ([`Look::force`]).
#[derive(Default)]
pub(crate) struct Look {
	/// Font, interface font, cell and advance (1/100 px) the DOM was drawn
	/// with.
	metrics: (u32, u32, u32, u32, u32),
	/// Whether the next pass re-renders every node (look changed).
	pub(crate) force: bool,
	/// [`Env::split_diffs`] the DOM was drawn with.
	split_diffs: bool,
	/// [`Env::plain_ask`] the DOM was drawn with.
	plain_ask: bool,
	/// [`Env::tab_width`] the DOM was drawn with.
	pub(crate) tab_width: u8,
	/// The effective work and thought policies for this surface
	/// ([`Env::transcript_folds`]).
	pub(crate) fold_work: bool,
	pub(crate) expand_thoughts: bool,
	/// [`Env::fold_finished`] the runs were projected with.
	pub(crate) fold_finished: bool,
	/// [`Env::thought_lines`] the regions carry (`--sf-step-lines`).
	thought_lines: u8,
	/// [`Env::wrap_code`] the DOM was drawn with.
	wrap_code: bool,
	/// [`Env::markdown_composer`] the DOM was drawn with.
	markdown: bool,
	/// [`Env::chat`] the DOM was drawn with.
	chat: Chat,
	/// The chat style the regions carry: [`Env::chat`] while the surface is
	/// chat-styled ([`Surface::chat_styled`]), else none.
	pub(crate) skin: Option<Chat>,
	/// [`Env::chat_width`] the DOM was drawn with.
	chat_width: ChatWidth,
	/// [`Env::times`] the messages' footers show by.
	times: MessageTimes,
	/// [`Env::intro`] the DOM was drawn with.
	intro: Intro,
	/// [`Env::settings_window`] the DOM was drawn with.
	settings_window: bool,
	/// [`Env::compact`] the DOM was drawn with.
	compact: bool,
	/// [`Env::run_code`] the DOM was drawn with.
	run_code: bool,
	/// [`Env::native_output`] the DOM was drawn with.
	native_output: bool,
}

/// What the last sync drew from besides the look: the surface's identity
/// on the regions, its stylesheets and the document versions.
#[derive(Default)]
struct Synced {
	/// The flags, chat skin, width and intro classes on all three regions.
	classes:        [Option<&'static str>; 17],
	/// The `o` role the regions carry as `data-surface`.
	role:           Option<String>,
	/// The program's `hello` name (`omp`, `hermes`) the regions carry as
	/// `data-app`, so chat sheets can brand an agent's transcript.
	app:            Option<String>,
	/// [`Surface::sheets_version`] installed.
	sheets_version: u64,
	/// The program stylesheets installed, in cascade order: each name and a
	/// hash of its CSS.
	sheets:         Vec<(String, u64)>,
	/// What the last full sync drew from (`None` before the first): while
	/// it holds and nothing local is pending, a sync is idle
	/// ([`State::idle`]).
	drawn:          Option<Drawn>,
	/// The document version drawn before the latest change a sync drew
	/// (`None` until a sync follows the first): see [`State::arrived`].
	since:          Option<EpochId>,
}

/// The document walk's bookkeeping besides [`State::nodes`]: which walk
/// this is, and the nodes between parents or on their way out.
#[derive(Default)]
struct Walk {
	/// Counts the syncs that walked the document ([`Mounted::drawn`]).
	pass:     u64,
	/// Drawn nodes whose parent let go of them while the document still
	/// holds them elsewhere ([`release`]): kept, element and all, for the
	/// parent they moved to; dropped when the sync ends undrawn.
	orphans:  HashMap<String, Mounted>,
	/// While [`drop_node`] lets go of a ghost's subtree: the ghost's
	/// element, which its descendants' elements leave with.
	ghosting: Option<NodeId>,
	/// While [`drop_node`] lets go of a removed element's subtree: that
	/// element, whose removal takes its descendants' elements with it.
	removing: Option<NodeId>,
	/// Drawn nodes shown outside their parent's slot ([`port`]), and the
	/// element each shows in: their parent's reconcile leaves them there.
	ported:   HashMap<String, NodeId>,
}

/// What comes to and leaves the dock: exits playing out, arrivals to
/// reveal and the glide of `main` they cause.
#[derive(Default)]
struct DockMotion {
	/// Dropped dock and layer elements whose exit the engine plays
	/// ([`Ghost`]).
	ghosts:     Vec<Ghost>,
	/// The glides the end of a ghost's exit asked for: where `main` and the
	/// rows above it showed as it went and the spring's duration (ms).
	/// Shared with the exits' completions, which run inside the engine
	/// ([`reap`] arms them).
	gone:       Rc<RefCell<Vec<(Shown, f64)>>>,
	/// New dock elements to reveal or glide for once laid out
	/// ([`glide_in`]).
	arrivals:   Vec<NodeId>,
	/// A glide waiting for the host to move what it moves ([`Flip`]).
	flip:       Option<Flip>,
	/// The glides of `main` and the rows under way ([`settle_flip`]).
	flip_anims: Vec<AnimId>,
}

/// The dock's composer as last found and the decos the view draws around
/// it: its caption, the bar's brand, + button, place and tag chips, the
/// welcome card's slot and the bar's chips in an open ask.
#[derive(Default)]
pub(crate) struct Composer {
	/// The dock's composer and its bar as last found ([`composer_node`]).
	ids:            RefCell<ComposerIds>,
	/// The folded composer's caption deco, while it is drawn.
	caption:        Option<CaptionView>,
	/// The program's mark leading the composer bar ([`sync_brand`]), while
	/// drawn, and the app it was drawn for.
	brand:          Option<(NodeId, String)>,
	/// The composer bar's + button ([`sync_attach`]), while drawn.
	attach:         Option<NodeId>,
	/// The expand button at the composer's top right ([`sync_expand`]), while
	/// drawn.
	expand:         Option<NodeId>,
	/// The column carrying the mode chip's measured width ([`fit_bud`]).
	bud_holder:     Option<NodeId>,
	/// The directory chip in the composer bar ([`sync_place`]), while
	/// drawn, and the place it shows.
	place:          Option<(NodeId, Placed)>,
	/// The tag chips in the composer bar ([`sync_tags`]), while drawn, and
	/// the tags they show.
	tags:           Option<(NodeId, Tagged)>,
	/// The chip omp's notices fold into in a compact host's empty chat
	/// ([`sync_notes`]), while drawn, and the hash of the notices it shows.
	notes:          Option<(NodeId, u64)>,
	/// The vendor's logo in the model chip of a compact host
	/// ([`sync_provider`]), while drawn, and the logo it shows.
	provider:       Option<(NodeId, Icon)>,
	/// The transcript shows only its opening ([`opening`]) in a chat style
	/// whose composer floats, the live inline surface's (`.sf-fresh` on the
	/// regions): the composer waits in the pane's middle ([`View::slot`]).
	fresh:          bool,
	/// The composer's place in the opening's welcome card ([`sync_slot`]),
	/// while drawn.
	slot:           Option<NodeId>,
	/// Where the welcome card's mark sits for the intro, as last published
	/// on the slot ([`fit_slot`]): its middle, width and the sky's height.
	mark:           Option<[f32; 4]>,
	/// The composer bar's chips as last read ([`sync_ask_bar`]), and the
	/// bar's subtree stamp they were read at.
	bar_chips:      (Option<EpochId>, BarChips),
	/// Their copy in an open ask ([`sync_ask_bar`]), while drawn.
	ask_bar:        Option<AskBar>,
	/// The question docked over the composer ([`dialog::sync_ask`]).
	ask:            dialog::DockedAsk,
	/// What gave way in the composer bar at its last fit ([`crate::bar`]).
	pub(crate) bar: crate::bar::Bar,
	/// The composer folding and unfolding with focus ([`ComposerFold`]).
	fold:           ComposerFold,
}

/// The composer's fold: its text rows capped while the view is unfocused
/// ([`sync_fold`]).
#[derive(Default)]
struct ComposerFold {
	/// The composer is folded ([`Env::focused`] was false last sync).
	folded:     bool,
	/// The composer's text rows' heights when last measured open (px), to
	/// unfold back to.
	heights:    HashMap<NodeId, f32>,
	/// Height motions and the bar's glides, canceled when focus changes again
	/// before they land.
	anims:      HashMap<NodeId, AnimId>,
	/// The bar's items and their left edges (px in the bar) at the last
	/// frame, taken as the fold flips, for [`glide_bar`].
	glide:      Vec<(NodeId, f32)>,
	/// New unfocused rows measured at the frame's first layout, then folded.
	due:        Vec<NodeId>,
	/// When the unfold under way lands (document ms): its caps come off at
	/// the first sync or timer after it.
	unfold_end: Option<f64>,
}

/// The fit pass's registry of fitters and what the last pass left, by
/// which a fit knows it is idle ([`State::fit_idle`]).
#[derive(Default)]
struct Fits {
	/// The host may fit a view more than once in a single grid draw. Do
	/// not advance a trial twice against the same snapshot.
	waiting:   bool,
	/// Deepest-first work waiting for the host's next layout snapshot.
	pending:   Option<FitBatch>,
	/// Fits due in this pass, children before parents.
	due:       Vec<String>,
	/// Nodes whose fit follows width, viewport, their rows' window or every
	/// pass.
	fitters:   HashMap<String, FitWhen>,
	/// Nodes with a `max.h` bound, whose cut [`clip_fades`] shows.
	clips:     HashSet<String>,
	/// Region widths at the last fit.
	widths:    [f32; 3],
	/// The regions' layout revisions when the last fit pass left every
	/// fitter but its `refit` fitted to the layout; `None` once a fitter is
	/// registered or changed since.
	layout:    Option<[u64; 3]>,
	/// Document placement epoch when the last fit pass read every scroll
	/// fitter's `visible_part` (`None` until taken or once a fitter changes).
	placement: Option<PlacementEpoch>,
	/// What the last [`View::fit`] left ([`Settled`]), when it changed
	/// nothing in the UI document (else `None`): while it holds and nothing
	/// local waits, a fit is idle ([`State::fit_idle`]).
	settled:   Option<Settled>,
	/// The engine virtual containers in the regions ([`State::track_items`]).
	tracked:   HashSet<NodeId>,
}

/// `main`'s transcript: its blocks as engine items, the marks reported of
/// them, its spacing, its paced first fill and the work and thought folds
/// it heads.
pub struct Transcript {
	/// `main`'s blocks, kept in step with the document ([`Blocks`]).
	pub(crate) blocks:        Blocks,
	/// The prompts [`View::marks`] last reported.
	prompts:                  Vec<Prompt>,
	/// `main`'s width its extents were last taken at ([`respace`]).
	flow:                     f32,
	/// `main`: resolved row gap and content top, in px.
	spacing:                  (f32, f32),
	/// The host paces transcript mounts ([`View::pace`], [`View::pace_hidden`]).
	pacing:                   Pacing,
	/// Mount budget shared by all syncs and fits in a frame.
	fill:                     Filling,
	/// The view comes back into sight ([`View::returned`]), until the end
	/// of its next fit.
	back:                     bool,
	/// `layer` holds a `prefs` page ([`View::aside`]), as of the last sync
	/// that drew `layer`; never on a phone, where it is a full-width sheet.
	aside:                    bool,
	/// A sheet in `layer` covers `main` and `dock` (`.sf-covered`, which
	/// holds their animations), as of the last sync that drew `layer`.
	pub(crate) covered:       bool,
	/// `main`: the work fold's heads by their run's first block
	/// ([`crate::fold`]).
	pub folds:                HashMap<String, fold::Head>,
	/// `main`: the work fold's ordered run boundaries for a suffix rescan.
	pub(crate) fold_scan:     fold::Scan,
	/// The lines each tool the fold has read changed, nested tools' too.
	pub(crate) fold_stats:    fold::Stats,
	/// Run keys added, changed, redrawn or removed before placement.
	pub(crate) fold_touched:  HashSet<String>,
	/// `main`: which fold run owns each block and decoration anchor.
	pub(crate) fold_index:    fold::Index,
	/// `main`: the work fold's runs whose closings the engine finished, for
	/// the next tick to apply again ([`fold::finish`]).
	pub(crate) fold_closed:   fold::Closed,
	/// `main`: the work fold's heads, lines and blocks seated or unfolded as
	/// a run moved, growing in once laid out ([`fold::settle`]).
	pub(crate) fold_arriving: Vec<NodeId>,
	/// How many steps each thought body's rail reads, by its `md` id, at the
	/// node's version ([`kinds::md::rail_len`]): the work fold counts a thought
	/// reading inline by them.
	pub(crate) rail_lens:     HashMap<String, Derived<usize>>,
	/// Where the work fold seats each thought body's rail in its run step,
	/// by its `md` id, unless where it stands alone ([`kinds::md::seat`]).
	pub(crate) rail_seats:    HashMap<String, kinds::md::Seat>,
	/// Thought bodies after the last tool or reply text, eligible to open
	/// automatically.
	pub(crate) rail_tail:     HashSet<Arc<str>>,
	/// `main`: chains of consecutive thoughts by their lead section
	/// ([`crate::thoughts`]).
	pub thoughts:             HashMap<String, thoughts::Chain>,
}

#[derive(Clone, Copy, Default)]
struct Pacing {
	visible: bool,
	hidden:  bool,
}

impl Transcript {
	pub(crate) const fn paced(&self, visible: bool) -> bool {
		if visible {
			self.pacing.visible
		} else {
			self.pacing.hidden
		}
	}
}

/// The program's `reveal` and `scroll` requests as handled, and the host
/// find's match: what the fits bring into view.
#[derive(Default)]
pub(crate) struct Scrolling {
	/// Last `reveal` serial handled, with the document instance it counts
	/// in: serials of another instance have no order with it.
	revealed:       Option<(InstanceUid, u64)>,
	/// Last `scroll` serial handled and its instance; `None` until the first
	/// sync, which takes a request made before this view existed as handled,
	/// as a document read anew takes its own.
	scrolled:       Option<(InstanceUid, u64)>,
	/// A screen reveal or rewind selection waiting for its block to be drawn
	/// ([`repin`]).
	pin:            Option<Pin>,
	/// The fold the user flipped, while it settles ([`State::folded`]).
	unfold:         Option<unfold::Unfold>,
	/// It settled, and the host has yet to hear ([`View::take_fold_settled`]).
	unfolded:       bool,
	/// The host find's current match ([`View::set_hit`]).
	pub(crate) hit: Option<find::Found>,
}

enum Pin {
	Node(String, ScrollBlock),
	RewindPick,
}

impl Scrolling {
	/// Bring the new rewind outline into view once its block is mounted.
	pub(crate) fn follow_pick(&mut self) {
		self.pin = Some(Pin::RewindPick);
	}
}

/// Input already delivered to a waking prompt, in delivery order.
pub struct Replay {
	/// The prompt revision the replacement was sent against.
	pub epoch:  EpochId,
	/// The live editor.
	pub node:   String,
	/// The edited draft, or no draft after a submission.
	pub text:   Option<String>,
	/// The byte offset into the draft.
	pub cursor: usize,
	/// Plain-text writes after the replacement, each echoed separately.
	pub typed:  Vec<String>,
}

/// The top of a chat transcript. A program may number its blocks by
/// position and leave out transient notices when it redraws.
pub struct Reading {
	id:        String,
	epoch:     EpochId,
	index:     usize,
	kind:      Kind,
	text:      String,
	neighbors: [Option<u64>; 2],
	offset:    f32,
	element:   NodeId,
}

/// Keyboard focus and the editors the host's text input draws into.
#[derive(Default)]
pub struct Editing {
	/// Whether a non-toast layer takes the composer's navigation keys.
	layered: RefCell<Derived<bool>>,
	/// Focused node drawn.
	pub focus: Option<String>,
	/// A waking program's prompt while its host still holds the edit.
	pub(crate) queued: Option<Box<(String, kinds::editing::Echo)>>,
	/// Whether the focus takes a prompt written in Markdown
	/// ([`kinds::editor::takes_markdown_prompt`]).
	markdown_prompt: bool,
	/// The focus moved to a node since the last fit, which brings it into
	/// view ([`reveal_focus`]).
	focus_moved: bool,
	/// The editor drawing the host's IME composition ([`View::compose`]).
	composing: Option<String>,
	/// The editor whose caret and selection the host's text interaction
	/// draws ([`View::host_text`]).
	hosted: Option<String>,
	/// The editor and the range of its text (UTF-16 offsets) a picker's
	/// search bar shows in its place ([`elide`]): the editor leaves it and
	/// its caret out of its drawing.
	pub elided: Option<(String, (usize, usize))>,
	/// Writable prompt composer editor node ids in `dock` as of the last sync
	/// (empty when a blocking prerequisite overlay/ask dialog is active).
	pub(crate) replayable_composers: Vec<String>,
	/// Whether an internal widget handler mutated a hibernated composer draft
	/// locally since the host last checked ([`View::take_local_draft_dirty`]).
	pub(crate) local_draft_dirty: bool,
	/// Editors whose drawing changed here since the last sync, which draws
	/// them again: a draft edited while the program's link was lost, or one
	/// the program now shows ([`View::set_offline`]).
	pub(crate) redraw: Vec<String>,
	/// An editor keeps a draft the program does not show yet: every sync
	/// once the link is back sees to it until it settles
	/// ([`kinds::editor::resend`]).
	pub(crate) waiting: bool,
}

/// Pointer actions: each node's `actions` prop, and the actions waiting
/// for the document.
#[derive(Default)]
struct Pointer {
	/// Pointer actions waiting for the document.
	acts:    Vec<Act>,
	/// `actions` of nodes that have them.
	actions: HashMap<String, Actions>,
	/// Nodes listening for an outside press, or an outside click for a text
	/// field.
	outside: HashMap<String, (EventKind, String)>,
}

/// Local view choices by sibling-scoped `key` (else id), which survive
/// rebuilds with new ids under the same parent until the program changes
/// what they override.
#[derive(Default)]
pub struct Local {
	/// Local collapse state.
	pub collapsed: LocalState,
	/// Local Native/Raw choice: true shows the raw output.
	pub raw:       LocalState,
	/// Local checked state, until the program changes the control
	/// ([`kinds::el`]).
	pub checks:    LocalState,
	/// Pane fractions the user dragged a `split` to, until the program
	/// changes its `sizes` ([`kinds::split`]).
	pub splits:    HashMap<String, Vec<f32>>,
	/// Steps of a thought's rail the user opened (true) or folded, by the
	/// thought body's `md` id, then step ([`kinds::md`]).
	pub steps:     HashMap<String, HashMap<usize, bool>>,
}

/// What the kinds draw from outside the document: raster uploads and the
/// blob and image versions they were drawn at, shell runs, web pages and
/// file reads.
#[derive(Default)]
pub(crate) struct Resources {
	/// Shared raster uploads, retained briefly while blocks are virtualized.
	pub(crate) images: kinds::media::ImageCache,
	/// [`Surfaces::blob_version`] the images were drawn with: a blob that
	/// came since may be one a drawn image waits for
	/// ([`kinds::media::arrived`]).
	blob_version:      u64,
	/// [`Env::images_version`] the `md` images were drawn with: one the
	/// host landed since may be what a drawn image waits for
	/// ([`kinds::md::arrived`]).
	images_version:    u64,
	/// The runs of `md` nodes' shell code blocks, whether drawn or not.
	pub(crate) runs:   kinds::run::Runs,
	/// The `web` nodes' pages: which are live, which has the keyboard
	/// ([`kinds::web`]).
	pub(crate) webs:   kinds::web::Webs,
	/// File texts the host read ([`View::file_read`]), or why not, waiting
	/// for the kind that asked ([`State::take_read`]).
	reads:             HashMap<ReadId, Result<String, String>>,
	/// What the paths links name are, and the texts their previews read
	/// ([`crate::files`]).
	pub(crate) files:  crate::files::Files,
}

/// What advances on the document clock ([`View::tick`]): `elapsed` timers,
/// `rate` values and streaming `md` typing.
#[derive(Default)]
pub struct Clocks {
	/// Mounted running `elapsed` timers: element and clock.
	pub timers:         Timers,
	/// `elapsed` nodes a kind shows in another format than the one sent
	/// (`kinds::motion::reformat`), by node id.
	pub(crate) formats: HashMap<String, Format>,
	/// Mounted `rate` values: element, easing, unit and whether the text
	/// of its settled value is written (a tick then skips it).
	pub rates:          HashMap<String, (NodeId, Rate, String, bool)>,
	/// Streaming `md` nodes typing out, by id ([`kinds::md::pace`]).
	pub(crate) typing:  HashMap<String, kinds::md::Typing>,
	/// Thoughts whose rail keeps its steps open after their stream ended,
	/// by `md` id: when they fold ([`kinds::md::settle`]).
	pub(crate) rails:   HashMap<String, f64>,
}

/// The view's own furniture around the document's nodes, each part kept
/// by the module that draws it.
#[derive(Default)]
pub(crate) struct Chrome {
	/// omp's subagents on the phone ([`crate::agents`]).
	pub(crate) agents:         crate::agents::Agents,
	/// The phone's rewind controls ([`crate::rewind`]), while drawn.
	pub(crate) rewind:         crate::rewind::Rewind,
	/// The dock's tray node, while drawn ([`crate::tray`]).
	pub(crate) tray:           Option<String>,
	/// The regions tell the tray of presses outside it ([`crate::tray`]).
	pub(crate) tray_hooked:    bool,
	/// The Work Tape's node, once drawn ([`crate::tape::hold`]); gone from
	/// the view's nodes once omp takes it down.
	pub(crate) tape:           Option<String>,
	/// A long press waiting for the next sync to open its hold menu
	/// ([`crate::hold`]).
	pub(crate) press:          Option<crate::hold::Press>,
	/// The open hold menu.
	pub(crate) hold:           Option<crate::hold::Hold>,
	/// The messages whose footer shows unhovered ([`crate::times`]).
	pub(crate) told:           crate::times::Told,
	/// The open full-screen page ([`crate::page`]).
	pub(crate) page:           Option<crate::page::Page>,
	/// The `drag` containers and `drop` targets, the drag under way and the
	/// drop waiting for the program ([`crate::drag`]).
	pub(crate) drag:           crate::drag::Drags,
	/// The nodes with `actions.swipe`, the one dragged and the one thrown
	/// ([`crate::swipe`]).
	pub(crate) swipe:          crate::swipe::Swipes,
	/// The hosts of hover cards and the card shown ([`crate::hovercard`]).
	pub(crate) hover:          crate::hovercard::Hover,
	/// Fold key queued by activation of a run's diff counter.
	pub(crate) review_request: Option<String>,
	/// The open read-only review of a run's recorded changes.
	pub(crate) work_review:    Option<crate::work_review::Review>,
	/// Layout transitions ([`crate::transition`]).
	pub(crate) transitions:    crate::transition::Transitions,
	/// The toasts shown, by node id, whether a window has their node
	/// mounted or not: what each showed (a remount shows it again only when
	/// it changed meanwhile) and its notice still up, kept over the dock
	/// ([`kinds::chrome::lift`]) and taken down with its node
	/// ([`kinds::chrome::prune`]).
	pub(crate) toasts:         HashMap<String, kinds::chrome::Toasted>,
	/// The host's notes over the text and where they are drawn
	/// ([`crate::notes`]).
	pub(crate) notes:          crate::notes::Notes,
}

/// A panic of a [`View`]'s drawing code: the view, not the app, fails.
#[derive(Debug, Default)]
enum Fault {
	#[default]
	None,
	/// A DOM handler ([`Cx::on`]) panicked with this message: the next entry
	/// point fails the view.
	Pending(String),
	/// The view shows its crashed page in place of the document
	/// ([`View::fail`]); `told` once an entry point reported the change.
	Shown { told: bool },
}

/// Dock lookups valid until the dock's subtree stamp moves. The keyboard
/// can ask about an exit without needing to find or copy the column ids.
#[derive(Default)]
struct ComposerIds {
	/// The dock's subtree stamp the column and bar were found at.
	at:        Option<EpochId>,
	/// The composer column ([`composer_node`]).
	col:       Option<Box<str>>,
	/// Its bar ([`composer_bar`]).
	bar:       Option<Box<str>>,
	/// Whether a click can leave the subagent ([`Composer::has_ancestors`]).
	ancestors: Derived<bool>,
}

/// What a full [`View::sync`] drew from besides the inputs [`State`] diffs
/// itself (look, the redrawing settings).
struct Drawn {
	/// The document's version ([`Document::epoch`]): any node, the focus
	/// and the `reveal` and `scroll` requests.
	doc:     EpochId,
	/// Command output (no chat skin, [`is_output`]).
	output:  bool,
	/// [`Env::reduce_motion`], [`Env::visible`], [`Env::focused`],
	/// [`Env::window_focused`], [`Env::sized_headings`],
	/// [`Env::theme_markdown`], [`Env::fold_unfocused`], [`Env::attach`],
	/// [`Env::draft_editor`], [`Env::settings_window`] and the viewer's
	/// agents tray preference.
	flags:   [bool; 11],
	/// [`Env::caption`]'s title, glyph and turn.
	caption: String,
	glyph:   String,
	turn:    Option<CaptionState>,
	/// [`Env::place`].
	place:   Placed,
	/// [`Env::tags`].
	tags:    Tagged,
}

impl Drawn {
	/// [`Drawn::flags`] of `env`.
	const fn flags(env: &Env<'_>) -> [bool; 11] {
		[
			env.reduce_motion,
			env.visible,
			env.focused,
			env.window_focused,
			env.sized_headings,
			env.theme_markdown,
			env.fold_unfocused,
			env.attach,
			env.draft_editor,
			env.settings_window,
			env.surfaces.env().no_tray,
		]
	}

	/// Whether `surface` and `env` are what was drawn.
	fn holds(&self, surface: &Surface, env: &Env<'_>) -> bool {
		self.doc == surface.doc().epoch()
			&& self.output == is_output(surface)
			&& self.flags == Self::flags(env)
			&& self.caption == env.caption.title
			&& self.glyph == env.caption.glyph
			&& self.turn == env.caption.state
			&& self.place.holds(env.place)
			&& self.tags.holds(env.tags)
	}

	/// Records `surface` and `env` as drawn into `slot`.
	fn record(slot: &mut Option<Self>, surface: &Surface, env: &Env<'_>) {
		let d = slot.get_or_insert_with(|| Self {
			doc:     surface.doc().epoch(),
			output:  false,
			flags:   [false; 11],
			caption: String::new(),
			glyph:   String::new(),
			turn:    None,
			place:   Placed::default(),
			tags:    Tagged::default(),
		});
		d.doc = surface.doc().epoch();
		d.output = is_output(surface);
		d.flags = Self::flags(env);
		if d.caption != env.caption.title {
			env.caption.title.clone_into(&mut d.caption);
		}
		if d.glyph != env.caption.glyph {
			env.caption.glyph.clone_into(&mut d.glyph);
		}
		d.turn = env.caption.state;
		if !d.place.holds(env.place) {
			d.place.set(env.place);
		}
		if !d.tags.holds(env.tags) {
			d.tags.set(env.tags);
		}
	}
}

/// What the surface idle check sees of `el`.
fn fit_sight(ui: &stencil_ui::Document, el: NodeId) -> Option<[f32; 2]> {
	#[cfg(test)]
	FIT_SIGHT_READS.with(|reads| reads.set(reads.get() + 1));
	ui.visible_part(el)
}

#[cfg(test)]
thread_local! {
	static FIT_SIGHT_READS: Cell<usize> = const { Cell::new(0) };
}

/// What a [`View::fit`] that changed nothing left behind: while a later fit
/// finds it holding ([`State::fit_idle`]), it has nothing to do.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Settled {
	/// The UI document's generation: the same, nothing at all changed in it.
	generation: u64,
	/// The surface document's version ([`Document::epoch`]).
	doc:        EpochId,
	/// The document-wide inputs to placement and visibility.
	placement:  PlacementEpoch,
	/// The regions' layout revisions
	/// ([`stencil_ui::Document::layout_revision`]): the same, no box in the
	/// view moved, resized or reflowed.
	layout:     [u64; 3],
	/// What the host's clip viewports show of each region
	/// ([`stencil_ui::Document::visible_part`]): the same, the host neither
	/// scrolled the view nor resized what it shows through.
	sight:      [Option<[f32; 2]>; 3],
}

impl Settled {
	/// `regions` as `ui` lays them out and shows them now, drawn from
	/// surface document version `doc`. Reads the layout as last flushed.
	fn of(ui: &stencil_ui::Document, regions: [NodeId; 3], doc: EpochId) -> Self {
		Self {
			generation: ui.generation(),
			doc,
			placement: ui.placement_epoch(),
			layout: regions.map(|el| ui.layout_revision(el)),
			sight: regions.map(|el| fit_sight(ui, el)),
		}
	}
}

/// Whether `surface` is command output, not a transcript (a command block, a
/// flow surface): no chat skin, whose measure would center and narrow it; it
/// spans the pane.
const fn is_output(surface: &Surface) -> bool {
	matches!(surface.mode(), SurfaceMode::Block | SurfaceMode::Flow)
}

/// Small-block credits per frame for a first fill or for lookahead.
const FILL_BLOCKS: usize = 3;
/// How long `main` takes to fade in once a paced fill ends (ms).
const FILL_FADE_MS: f64 = 140.0;

/// A paced transcript's frame budget. Only a first fill hides the region;
/// scrolling an already shown transcript prioritizes the visible items.
#[derive(Default)]
struct Filling {
	/// A new conversation is taking over a visible window, not opening one.
	replacing: bool,
	/// The region is hidden until its initial or returning window has filled.
	hidden:    bool,
	/// A reveal of the previous window must not fade a replacement.
	fade:      Option<AnimId>,
	/// The last frame that began a mount with blocks showing in the region.
	held:      Option<u64>,
	/// The frame ([`stencil_ui::Document::frame_count`]) [`Self::left`]
	/// counts for: by the clock, a stopped timeline would never start
	/// another. Blocks mounted in it wait for its update to measure them.
	frame:     Option<u64>,
	/// Remaining ordinary mount credits (lookahead and gradual fills).
	left:      usize,
	/// Remaining credits for the immediate, visible part of the window.
	visible:   usize,
	/// First measurements in the mounted Markdown trees are being paced.
	measure:   bool,
}

/// `main`'s blocks as the items of its engine virtual container, kept in
/// step with the document between syncs: a streaming frame revisits only
/// the blocks stamped since the last one, and a scroll none.
///
/// The items are units of blocks ([`Self::units`]): a block folded away
/// with no fold decoration before it (a step the head holds, a folded
/// step's blocks after its first) takes no room and shows nothing, so it
/// joins the unit of the block before it, keyed, stamped, estimated and
/// mounted as that unit's first block. A screen of folded work is then a
/// few items, not one per block, however many steps a run holds.
pub(crate) struct Blocks {
	/// `main`'s `version` (its child list) `keys` and `sigs` follow;
	/// `None`: not projected yet.
	version:               Option<EpochId>,
	/// `main`'s `subtree` stamp they were brought up to: only blocks
	/// stamped later changed since.
	subtree:               Option<EpochId>,
	/// Each block's item key by id: never reused for another block.
	keys:                  HashMap<Arc<str>, u64>,
	/// The last key handed out.
	next_key:              u64,
	/// The previous list held a conversation, not the empty chat's welcome.
	conversation:          bool,
	/// The blocks' content as their estimates count it.
	wraps:                 Wraps,
	/// Columns and line height used by the current units' estimates.
	estimated:             Option<(usize, f32)>,
	/// Each block's previous child index and [`decor_sig`], by id.
	sigs:                  HashMap<Arc<str>, (usize, u64)>,
	/// Earliest child-list or signature change not yet read by the fold.
	pub(crate) dirty_from: Option<usize>,
	/// Prompt indices and the geometry [`View::marks`] last projected them onto.
	prompts:               queries::Prompts,
	/// The elements of the units' first blocks mounted in `main` — the
	/// window and the engine's held units — in child order.
	order:                 Vec<NodeId>,
	/// Scratch for the next child order, reused across sync and fit.
	next:                  Vec<NodeId>,
	/// The blocks ever mounted: one mounted again scrolled back into view.
	listed:                HashSet<Arc<str>>,
	/// The blocks of the work fold's folded steps: a unit's first block
	/// mounts as a stub instead of its whole tree, the others join the unit
	/// before them.
	folded:                HashSet<Arc<str>>,
	/// The blocks the work fold seats decorations before (a run's head,
	/// pictures and held steps, a step's line), closing ones included: a
	/// folded one still starts a unit, where they show.
	decorated:             HashSet<Arc<str>>,
	/// `main`'s units, its engine items with the cold chunks between them
	/// (`cold`): each unit's first block index, ascending (the first is 0)
	/// over the `grouped` blocks they were taken for.
	units:                 Vec<usize>,
	/// How many blocks `units` cover.
	grouped:               usize,
	/// A block folded, unfolded or changed decorations since `units` were
	/// taken: the next `sync_region` takes them again ([`regroup`]).
	pub(crate) regroup:    bool,
	/// At least one folded block was unfolded since the last `sync_region` and
	/// needs its stub hydrated.
	pub(crate) unfolded:   bool,
	/// Scratch item indices mounted in `main`, reused across sync and fit.
	mounted:               Vec<usize>,
	/// Scratch `(item, el)` pairs for held items outside `main`'s window.
	held:                  Vec<(usize, NodeId)>,
	/// Scratch previous `m.kids` buffer reused when mounted blocks change.
	prev_kids:             Vec<String>,
	/// The chunks of a paged `main` ([`Surface::paged`]) not loaded,
	/// ascending: each one engine item among the units ([`Cold`]).
	cold:                  Vec<Cold>,
	/// The placeholders of the cold chunks mounted, by chunk index: the
	/// element and the CSS min-height it was given.
	cold_els:              HashMap<u32, (NodeId, f32)>,
	/// The paging revision `cold` was taken for; another regroups `main`.
	paging:                Option<InstanceUid>,
	/// A host navigation awaiting a page or its layout.
	pin:                   Option<u32>,
}

/// A chunk of a paged `main` not loaded: one engine item standing in for
/// its blocks at its height, among the units of the chunks loaded
/// ([`Blocks::cold`]). Mounted, it is a bare `.sf-cold-chunk` placeholder.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cold {
	/// The chunk's index in the archive.
	chunk:  u32,
	/// The units before it.
	at:     usize,
	/// Its engine item index (`at` plus the cold chunks before it).
	item:   usize,
	/// Its item key, from the blocks' key space: a chunk cold again (evicted
	/// after loading) takes a new one.
	key:    u64,
	/// Its height (px): the chunk's measured or estimated one, a line at
	/// least.
	height: f32,
}

impl Blocks {
	/// Nothing taken yet.
	fn new() -> Self {
		Self {
			version:      None,
			subtree:      None,
			keys:         HashMap::default(),
			next_key:     0,
			conversation: false,
			wraps:        Wraps::default(),
			estimated:    None,
			sigs:         HashMap::default(),
			dirty_from:   None,
			prompts:      queries::Prompts::default(),
			order:        Vec::new(),
			next:         Vec::new(),
			listed:       HashSet::default(),
			folded:       HashSet::default(),
			decorated:    HashSet::default(),
			units:        Vec::new(),
			grouped:      0,
			regroup:      false,
			unfolded:     false,
			mounted:      Vec::new(),
			held:         Vec::new(),
			prev_kids:    Vec::new(),
			cold:         Vec::new(),
			cold_els:     HashMap::default(),
			paging:       None,
			pin:          None,
		}
	}
}

/// A prompt as [`View::marks`] last reported it.
struct Prompt {
	/// Its block's id.
	id:      Arc<str>,
	/// The block's `subtree` stamp its label was read at.
	subtree: EpochId,
	/// What was reported.
	mark:    Mark,
}

/// The context of one sync: the document, the DOM and the view state.
pub struct Cx<'a> {
	/// The DOM.
	pub ui:      &'a mut stencil_ui::Document,
	/// View state (borrowed from `rc` for the sync).
	pub st:      &'a mut State,
	/// The shared state, for handlers.
	pub rc:      &'a Rc<RefCell<State>>,
	/// Host state.
	pub env:     &'a Env<'a>,
	/// The surface drawn.
	pub surface: &'a Surface,
}

/// An element still showing after what it drew left, for its exit: a
/// dropped dock or layer node's ([`drop_node`]). It is no drawn node: the
/// engine owns its exit ([`ExitTransition::class`]), so [`place`] leaves it
/// where it is ([`stencil_ui::Document::is_exiting`]), nothing looks it up
/// by id, and it goes once the stylesheet has played it out.
///
/// CSS decides which dock and layer nodes leave this way, by custom properties
/// (times; unset or zero: none):
/// - `--sf-exit`: that it leaves this way. The element gets `.sf-ghost`, whose
///   rules play it (the engine ends the exit when they have), and `inert` and
///   `aria-hidden` (no input, focus or accessibility node); its `data-id` goes.
///   It keeps its layout box meanwhile, so nothing moves while it fades.
/// - `--sf-glide-out`: once it is gone, what its height held up glides down on
///   a smooth spring of this duration ([`Flip`]).
/// - `--sf-glide-in`: a new child of the dock takes its height at once and is
///   revealed upward on a smooth spring (`transform` and `clip-path`, its
///   layout box put), while what it pushed up glides there ([`glide_in`]). A
///   new element deeper in the dock (a mode chip budding from the composer's
///   rim, whose room it adds) pushes what is above it the same way, its own
///   entrance its stylesheet's.
///
/// Height changes are thus one step each: the host lays its pane out once,
/// and the motion is transforms alone (skill §6: measure, change, measure,
/// flip). Custom properties inherit: a role declaring them resets them below
/// it. Drawing the node again in a later sync ends its exit at once
/// ([`revive`]), so a turn that comes back mid-exit leaves no ghost.
struct Ghost {
	/// The node it drew.
	id:    String,
	/// The element.
	el:    NodeId,
	/// The sync ([`Walk::pass`]) it began in.
	pass:  u64,
	/// When its `--sf-exit` is over (document ms): it goes then at the
	/// latest ([`motion::reap`]).
	until: f64,
	/// Its `--sf-glide-out` (ms), the glide of what it held up.
	glide: Option<f64>,
}

/// A FLIP of `main` and the dock's rows above a dock height change: where
/// they showed before it, and the spring they glide from there to where the
/// host puts them once laid out ([`settle_flip`]).
struct Flip {
	/// Where they showed before the change.
	from:  Shown,
	/// The glide's spring duration (ms); `None` until an arrival's CSS says
	/// ([`glide_in`]).
	ms:    Option<f64>,
	/// Fits and ticks left to see `main` or a row move.
	tries: u8,
}

/// Where what a dock height change moves showed (viewport px, transforms
/// included): `main`'s top and the bottoms of the dock's rows
/// ([`motion::shown`]). Bottoms, so a row holding the change, grown at its
/// top, reads as staying.
#[derive(Clone)]
struct Shown {
	/// `main`'s top.
	main: f32,
	/// Each row and its bottom.
	rows: Vec<(NodeId, f32)>,
}
