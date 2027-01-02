//! The work fold ([`Env::fold_work`]).
//!
//! Consecutive `main` blocks that are the agent's work read as steps under
//! one "Worked for 12.3s" head, so the answer reads as a conversation and
//! the work stays legible while it runs. A step is a tool call, with the
//! thought-only replies (always a step of their own, apart from the call
//! after them), with the blocks
//! after it that add nothing of their
//! own: notes and notices (chat parts `note`, `notice`; omp's Spotlight
//! notes, usage lines and notices such as a rule applied),
//! hidden blocks, the empty replies of requests that only called tools or
//! were interrupted before writing (holding at most the turn's usage footer,
//! [`footer`]), the
//! replies holding only what the turn's reads showed (omp's `omp.reads`
//! gallery), thought-only replies right after a thought-only reply (the
//! chain [`crate::thoughts`] draws as one thought), and a single-job wait
//! on the job the call right before it launched: its line would read the
//! call's intent again, so it shows only when the step is opened
//! ([`Step::take_wait`]). The calls omp packs in columns ([`COMPACT`],
//! [`READS`]) are a step each. Pictures from tool
//! results and read galleries show together under the head ([`Shots`]).
//! A toast shows over the view,
//! not in it (omp's status lines, such as a service tier change): the fold
//! passes over it, neither ending a run nor folding it, so it draws its notice
//! (a folded block draws nothing: a stub, or not mounted at all). An event
//! is a step too
//! ([`Event`]): what arrived while the agent worked, not what it did, a
//! finished background agent's or job's receipt (omp's `omp.fleet.receipt`,
//! alone or in the `omp.status-block` delivering it, with its notes) or
//! another agent's IRC message (omp's `omp.irc.*` cards); it never ends a
//! run, never answers and never folds one waiting for the agent to go on. The
//! thoughts opening the reply that ends a run, before its answer, are the
//! run's last step: they fold inside the reply, its line sits before it; the
//! thoughts opening an answer no work comes before in the turn are a run of
//! their own, that one step. The thoughts closing an answer, after its words
//! (a model thinking on after a word to the user, before the work it goes on
//! with), open the next run: its head and their line sit in the reply right
//! before them ([`Thoughts::closing`]), and while they stream the answer is
//! no longer being written ([`streams`]). A
//! run of events alone gets no head (its blocks show as themselves); one step
//! of the agent's own, a lone call or thought, does. While the agent still
//! works on a run (nothing after it but an answer being written, no finished
//! turn's footer in it, its last call not one the turn cut, `cancelled`:
//! [`Header::working`]), its head reads "Working", shimmering, its chevron as
//! once the run is done (`›` while it holds steps, `⌄` showing every one).
//! The head's duration runs from the first step's that is no event, by its
//! `at` (when the program says the block began), to where the last of
//! them ended ([`ended`]: a block's `at` plus its own `took`) or its answer's
//! `at` when that comes later, plus the thoughts opening that answer: a run a
//! toast, an interrupt or a prompt ends still reads the time it took. Without
//! stamps it sums the steps' `took` (a tool's, or a thought's on its thinking
//! section), none when no step has one. Beside it, the lines the run's tools
//! added and removed (their meta's `+N −N`, nested tools' too) read as one diff
//! stat ([`Stat`]), and each step's line reads its own beside its text (an
//! event's, its receipt's, adds nothing to the head's). A run sits right under
//! the block before it; the space goes after it, before its answer.
//! The head's counter previews its files on hover and opens a frozen
//! [`crate::work_review`] on activation; neither action unfolds the run.
//!
//! A step reads as one line: the tool's icon and intent (else its title, the
//! command beside it), the command and the time on hover; thoughts read
//! "Thought for 3s" by a brain and open their steps under it on the run's
//! columns; while thoughts never fold ([`Env::expand_thoughts`]), a thought
//! has no line but reads inline (`sf-work-inline`, [`Show::Inline`]): its
//! rail's steps
//! ([`crate::kinds::md`]) on the run's columns, the first marked by the brain
//! and the rest by the rail's dots, the live one keeping its "Thinking…" head,
//! and the finished thoughts of one step (a chain, [`crate::thoughts`]) on one
//! rail, the brain on the first step shown ([`kinds::md::Seat`]), as they are
//! when opened from their line;
//! an event reads its own icon and words (a receipt's status glyph and
//! "`bg_9` failed", its summary on hover; receipts delivered together the
//! worst one's glyph and how many ended each way, "1 failed, 2 finished"; a
//! message's bubble and "IRC ← Name", its first line on hover), the line's
//! `data-kind` saying which (`receipt`, `irc`). A bash call that wrote files or
//! ran an outside program ([`Access`]) carries a dot on its icon's corner, its
//! words in the icon's tooltip.
//! The Spotlight notes on a step (role `omp.tool.spotlight`) always fold:
//! the line reads their star and the tokens they saved together ("★ 2.2k",
//! [`Spot`]), always shown, and a click on it runs the first note's click
//! action. The head shows the sum for the whole run, whether its steps are
//! folded or shown; a click on it runs a note's `run` action, naming all the
//! run's notes ([`spotlight_run`]). Neither counts what held-back notes would
//! have saved, unless all of its notes were held back ([`Spot::figure`],
//! [`Spot::total`]).
//! Which steps show ([`Projection::update`]):
//! - a run shows its last [`RECENT`] + 1 steps, working or not, holding the
//!   ones before them only when two or more (else they show); a thought reading
//!   inline counts a step per step of its rail ([`Body`]), so the head holds
//!   the first ones of a long one and its rail shows the rest
//!   ([`kinds::md::seat`]);
//! - while the agent works on the run ([`Header::working`]), its last step
//!   shows whole (`sf-work-now`), and a thought still streaming whole until it
//!   ends; once it does not, whether it answered, went on with a call, was
//!   cancelled or interrupted, failed, or the turn ended, that step is a line
//!   too, never whole;
//! - the steps the head holds read on a line of their own under it (and under
//!   its pictures), over the lines that show: their tools' icons and "+12"
//!   ([`More`]);
//! - with [`Env::fold_finished`], a run the agent no longer works on holds
//!   every step but those the user opened, whatever their count: it reads as
//!   its head and that line;
//! - a click on the head, open or done, lines up every step, and folds them
//!   back to the last few; a click on the steps it holds lines them up too;
//! - a click on a line shows its step under it (`sf-work-open`), its
//!   disclosures' own heads hidden: the line is its head. What they fold away
//!   (its thoughts, a tool's hidden body) opens; a tool or card collapsed to a
//!   preview keeps it, as outside the run, its button opening the rest. A
//!   second click folds it back, closing what opened.
//!
//! The incremental document scan projects a run into one [`ProjectedItem`]
//! per step. The prefix of its keyed anchor contains the head, pictures,
//! held-steps count and line as needed. The engine reconciles that group
//! and its extent together, including nested anchors for closing thoughts.
//! A run's blocks carry `sf-work`,
//! those not shown `sf-folded` (`omp-transcript.css` hides them). A folded
//! block has no box, so `main`'s virtual container takes it as no room
//! ([`stencil_ui::Extents::record_none`]), and stands in so before it
//! mounts ([`State::fold_block`]): a view first showing folded work finds
//! its window in one layout, not one per screenful of estimated blocks.
//! A folded block the run seats decorations before (its head, pictures and
//! held steps, a step's line, closing ones too) mounts as a stub that
//! draws nothing; one without (a step the head holds, a folded step's
//! blocks after its first) joins the item of the block before it
//! ([`view::Blocks`]) and is not mounted at all, so a run holding hundreds
//! of steps is a few of `main`'s items, not one per block.
//! A projected line and its anchor share a source index, so find, copy and
//! scroll use the same positions whether a step is open or folded.
//!
//! What folds closes rather than vanishing ([`close_el`]): a block that
//! showed, or a line that goes, keeps its look while it gives back the room
//! it took (its height going, its bottom margin taking the rest, [`room`]),
//! fading and cut off from the bottom up as what follows rises. The engine
//! owns the closing ([`stencil_ui::ExitTransition::class`]): the stylesheet
//! plays it, the element stays inert until it has, then folds or leaves
//! its block's prefix, and the view applies the run again ([`finish`]). A
//! closing is never timed by the view, so a fit, sync, resize or paced
//! mount meanwhile neither ends it early nor shows the element whole.
//! A head or line seated as a step closes grows in where it stands
//! ([`grow`]), so a step shown whole squishes into its line, and a block
//! leaving a run eases from the margin the run gave it. What the user
//! unfolds (the head's lines, a step opened from its line) grows in the
//! same way, pushing what follows down. The disclosures a step's opening
//! opened close once its blocks have folded.
//!
//! [`Env::fold_work`]: crate::Env::fold_work
//! [`Env::fold_finished`]: crate::Env::fold_finished
//! [`Env::expand_thoughts`]: crate::Env::expand_thoughts

use std::{
	cell::RefCell,
	cmp::Reverse,
	hash::{Hash, Hasher},
	rc::Rc,
	sync::Arc,
};

use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use stencil_kit::motion::{Keyframe, OUT, inset, timing};
use stencil_term::{
	Document, Kind, Node,
	surface::{
		Derived,
		part::{self, Chat},
	},
};
use stencil_ui::{
	Document as UiDocument, Event as UiEvent, EventKind, ExitTransition, InlineStyle, Key, NodeId,
	Tag,
	anim::Fill,
	css::{Keyword, Length, Property, Transform, Value},
};
use tern_icons::Icon;

use crate::{
	Output,
	clock::{self, Format},
	icons,
	kinds::{self, chips, md::Seat, media},
	props::Props,
	text::{self, Span},
	thoughts,
	view::{self, Cx, State},
	work_changes::{self, Changes},
};

/// The role of the column omp packs the calls it draws as one row each in
/// (`display.toolActivity: concise`).
const COMPACT: &str = "omp.compact";

/// The role of the column omp draws a group of reads in once some of them are
/// one row each: in `main`, or in a [`COMPACT`] column with other calls.
const READS: &str = "omp.tool.read";

/// Steps a run shows above its last before the head holds the rest.
const RECENT: usize = 4;

/// How long the fold's own motion runs (ms): what takes a closing's place
/// growing in ([`grow`]), and the rails easing with it. The closing itself is
/// the stylesheet's ([`CLOSING`], the same duration).
pub(crate) const MOTION_MS: f64 = 260.0;

/// Mounted DOM nodes of a run's head, created when the run's first block
/// enters the mounted window and dropped as it leaves ([`unmount_gone`]), so
/// offscreen runs in long transcripts keep only their lightweight model.
struct HeadDom {
	/// The head element.
	el:           NodeId,
	/// Its label.
	label:        NodeId,
	/// Opens a review of this run's recorded edits, independently of disclosure.
	counter:      NodeId,
	/// The run's diff stat: its `+N` and `−N` spans, by [`Stat`].
	stat:         [NodeId; 2],
	/// The Spotlight figure for all the run's steps.
	spot:         SpotFigure,
	/// The figure is a button of its own ([`Self::draw_spot`]).
	spot_opens:   bool,
	/// The steps it holds ([`Show::Gone`]): their tools' icons and "+12", on
	/// a line of their own under the head and its pictures.
	more:         More,
	/// The pictures the run's reads showed, right under the head.
	shots:        Shots,
	/// The header last painted onto this DOM.
	drawn_header: Option<Header>,
	/// The last `all` drawn on the mounted head and its accessibility state.
	painted_all:  Option<bool>,
}

impl HeadDom {
	fn remove(self, ui: &mut UiDocument, st: &mut State) {
		st.chrome.hover.forget(self.counter);
		for &b in &self.shots.boxes {
			st.chrome.hover.forget(b);
		}
		for shot in &self.shots.drawn {
			media::thumb_release(ui, st, &shot.key());
		}
		for el in [self.el, self.shots.el, self.more.el] {
			if ui.contains(el) {
				ui.discard(el);
			}
		}
	}

	/// Draws the Spotlight total of `steps`, the run at `key`: a button while
	/// one of their notes takes a click for the whole run, with or without a
	/// count, else a part of the head. Reports a change to what the head's
	/// label says of it.
	fn draw_spot(
		&mut self,
		ui: &mut UiDocument,
		rc: &Rc<RefCell<State>>,
		key: &str,
		steps: &[Step],
	) -> bool {
		let opens = steps.iter().any(|step| step.runs);
		let counted = self.spot.draw(ui, Spot::total(steps), opens);
		let toggled = self.spot_opens != opens;
		self.spot_opens = opens;
		let el = self.spot.el;
		if toggled {
			ui.toggle_class(el, "sf-act", opens);
			if opens {
				ui.set_attr(el, "role", "button");
				ui.set_attr(el, "tabindex", "0");
				ui.set_attr(el, "aria-haspopup", "dialog");
				on_spot(ui, rc, el, key);
			} else {
				for attr in ["role", "tabindex", "aria-haspopup", "aria-label"] {
					ui.remove_attr(el, attr);
				}
				// A listener left behind would keep it a click target of its own
				// for assistive technology.
				ui.off(el, EventKind::Click);
				ui.off(el, EventKind::KeyDown);
			}
		}
		if opens && (toggled || counted) {
			let name = if self.spot.value.is_empty() {
				"Spotlight".to_owned()
			} else {
				tr!("fold.spotlight_total", value = self.spot.value.as_str())
			};
			ui.set_attr(el, "aria-label", name);
		}
		counted || toggled
	}

	/// Refreshes the mounted head and its accessible label when the model
	/// header or spotlight figure changed since last paint.
	fn draw_header(&mut self, ui: &mut UiDocument, header: Header, spot_changed: bool) {
		if self.drawn_header == Some(header) && !spot_changed {
			return;
		}
		let label = header.label();
		ui.set_text(self.label, &label);
		let working = header.working();
		ui.toggle_class(self.el, "working", working);
		ui.toggle_class(self.label, "sf-fx-shimmer", working);
		let stat = header.stat.draw(ui, self.stat);
		ui.toggle_class(self.counter, "sf-hidden", stat.is_empty());
		let mut aria = label;
		if !stat.is_empty() {
			aria.push(' ');
			aria.push_str(&stat);
		}
		// A button of its own says its count itself.
		if !self.spot_opens && !self.spot.value.is_empty() {
			aria.push_str(&tr!("fold.spotlight", value = self.spot.value.as_str()));
		}
		ui.set_attr(self.label, "aria-label", aria);
		self.drawn_header = Some(header);
	}
}

/// A run's head, keyed in [`Transcript::folds`](crate::view::Transcript::folds)
/// by the run's first block id, with the run as last found and the lines
/// drawn for it.
pub struct Head {
	/// The head's DOM while the run's first block is mounted.
	dom:           Option<HeadDom>,
	/// The run's pictures from its tools and read galleries (model).
	shots:         Vec<Shot>,
	/// The run's steps, first to last.
	steps:         Vec<Step>,
	/// The current item presentation, independent of mounted rows.
	projection:    Projection,
	/// The timing, state and stat of the run, once scanned.
	header:        Option<Header>,
	/// The agent still works on the run ([`Header::working`]): its last step
	/// shows whole.
	working:       bool,
	/// Its thoughts read inline ([`Show::Inline`]) rather than as "Thought
	/// for 3s" lines: thoughts never fold ([`Env::expand_thoughts`]).
	///
	/// [`Env::expand_thoughts`]: crate::Env::expand_thoughts
	inline:        bool,
	/// Once the agent no longer works on it, it holds every step the user
	/// did not open ([`Env::fold_finished`]).
	///
	/// [`Env::fold_finished`]: crate::Env::fold_finished
	fold_finished: bool,
	/// The user showed every step from the head, or find revealed a step
	/// it holds ([`Head::all`]); off, the run folds as it goes.
	all:           bool,
	/// The steps the user opened from their lines, by first block id.
	opened:        HashSet<String>,
	/// The disclosures each opened step found collapsed, by its first block
	/// id, to close again when it folds back: those its opening opened and
	/// those it left at their preview, which their button may open.
	opens:         HashMap<String, Vec<String>>,
	/// The lines of the steps mounted, by their step's first block id.
	lines:         HashMap<String, Line>,
	/// The user's hand changed what the run shows ([`flip`], [`toggle`]),
	/// or an [`apply`] began a closing: the next [`place`] grows in what it
	/// seats, and an [`apply`] by the user's hand the blocks it unfolds.
	moving:        bool,
	/// An element of the run was closing as last applied and placed
	/// ([`close_el`]): every sync applies the run again until none is, so a
	/// block released mid-close still folds in the item model.
	closing:       bool,
	/// Steps opened while their blocks were stubs or not mounted, by first
	/// block id, waiting for them to mount before opening their
	/// disclosures.
	pending:       HashSet<String>,
}

impl Head {
	fn empty() -> Self {
		Self {
			dom:           None,
			shots:         Vec::new(),
			steps:         Vec::new(),
			projection:    Projection::default(),
			header:        None,
			working:       false,
			inline:        false,
			fold_finished: false,
			all:           false,
			opened:        HashSet::default(),
			opens:         HashMap::default(),
			lines:         HashMap::default(),
			moving:        false,
			closing:       false,
			pending:       HashSet::default(),
		}
	}

	/// Takes the head, its pictures, the steps it holds and its lines out of
	/// the DOM.
	pub fn remove(self, ui: &mut UiDocument, st: &mut State) {
		if let Some(dom) = self.dom {
			dom.remove(ui, st);
		}
		for line in self.lines.into_values() {
			if ui.contains(line.el) {
				ui.discard(line.el);
			}
		}
	}

	/// Whether the same run (including its inline thought counts) is stored,
	/// projected with the same `fold_finished`.
	fn draws(&self, run: &Run, inline: bool, fold_finished: bool) -> bool {
		self.header == Some(run.header)
			&& self.inline == inline
			&& self.fold_finished == fold_finished
			&& self.steps == run.steps
			&& self.shots == run.shots
	}

	/// Updates the run's header in the model and paints it onto the mounted
	/// DOM if present.
	fn set_header(&mut self, ui: &mut UiDocument, header: Header, spot_changed: bool) {
		self.header = Some(header);
		self.working = header.working();
		if let Some(dom) = &mut self.dom {
			dom.draw_header(ui, header, spot_changed);
		}
	}

	/// Only calls contribute to the head stat (not receipts or thoughts).
	fn calls(&self) -> impl Iterator<Item = &str> {
		self
			.steps
			.iter()
			.filter(|s| matches!(s.act, Act::Call(_)))
			.map(|s| s.ids[0].as_str())
	}

	/// Identifies the recorded changes under a visible preview, including new
	/// calls.
	pub(crate) fn change_stamp(&self, doc: &Document) -> u64 {
		let mut stamp = stencil_hash::hasher();
		for id in self.calls() {
			id.hash(&mut stamp);
			doc.get(id).map(|n| doc.subtree_epoch(n)).hash(&mut stamp);
		}
		stamp.finish()
	}

	/// Draws the shallowest 12 tree entries, in path order, with per-file
	/// totals; paths below `dir` relative to it.
	pub(crate) fn preview(&self, ui: &mut UiDocument, el: NodeId, doc: &Document, dir: &str) {
		#[derive(Clone, Copy, PartialEq, Eq, Hash)]
		enum PreviewKey {
			Empty,
			Row(usize),
			Omitted,
		}
		enum PreviewVal<'a> {
			Empty,
			Row { depth: usize, file: Option<Stat>, name: &'a str },
			Omitted(usize),
		}
		let changes = Changes::summary(doc, self.calls(), dir);
		let (rows, omitted) = changes.tree(12);
		let mut items = Vec::new();
		if changes.files.is_empty() {
			items.push((el, PreviewKey::Empty, PreviewVal::Empty));
		} else {
			for (i, row) in rows.iter().enumerate() {
				items.push((el, PreviewKey::Row(i), PreviewVal::Row {
					depth: row.depth,
					file:  row
						.file
						.map(|f| Stat { added: f.added, removed: f.removed }),
					name:  row.name,
				}));
			}
			if omitted > 0 {
				items.push((el, PreviewKey::Omitted, PreviewVal::Omitted(omitted)));
			}
		}
		ui.reconcile_children(
			el,
			items,
			|ui, parent, _, val| match val {
				PreviewVal::Empty => {
					let empty = el_in(ui, parent, Tag::Span, "sf-work-empty");
					ui.append_text(empty, &tr!("work_review.no_files"));
					empty
				},
				PreviewVal::Row { depth, file, name } => {
					let line = el_in(ui, parent, Tag::Div, "sf-work-path");
					ui.style(line).var("--depth", *depth);
					chips::append_icon(
						ui,
						line,
						if file.is_some() {
							Icon::File
						} else {
							Icon::Folder
						},
					);
					let label = el_in(ui, line, Tag::Span, "sf-work-name");
					ui.append_text(label, name);
					let spans = Stat::mount(ui, line);
					if let Some(stat) = file {
						stat.draw(ui, spans);
					} else {
						for s in spans {
							ui.toggle_class(s, "sf-hidden", true);
						}
					}
					line
				},
				PreviewVal::Omitted(count) => {
					let more = el_in(ui, parent, Tag::Div, "sf-work-omitted");
					ui.append_text(more, &tr!("fold.more_files", count = *count));
					more
				},
			},
			|ui, node, _, val| match val {
				PreviewVal::Empty => ui.set_text(node, &tr!("work_review.no_files")),
				PreviewVal::Row { depth, file, name } => {
					ui.style(node).var("--depth", *depth);
					let kids = ui.children(node);
					let (icon_el, name_el, add_el, del_el) = (kids[0], kids[1], kids[2], kids[3]);
					chips::patch_icon_node(
						ui,
						icon_el,
						if file.is_some() {
							Icon::File
						} else {
							Icon::Folder
						},
					);
					ui.set_text(name_el, name);
					if let Some(stat) = file {
						stat.draw(ui, [add_el, del_el]);
					} else {
						for s in [add_el, del_el] {
							ui.toggle_class(s, "sf-hidden", true);
						}
					}
				},
				PreviewVal::Omitted(count) => {
					ui.set_text(node, &tr!("fold.more_files", count = *count));
				},
			},
		);
	}

	/// Whether it shows every step, as the user chose from the head.
	const fn all(&self) -> bool {
		self.all
	}

	/// The user shows every step (`all`) or folds the run to its head: a
	/// click on the head, or find revealing a step it holds ([`open`]).
	const fn show_all(&mut self, all: bool) {
		self.all = all;
	}

	fn project(&mut self, gallery: bool) {
		self.projection.update(
			&self.steps,
			self.working,
			self.inline,
			self.fold_finished,
			self.all,
			&self.opened,
			gallery,
		);
	}
}

/// The pictures a run's tools showed, in boxes
/// shaped like them right under its head: `div.sf-deco.sf-work-shots >
/// div.sf-work-shot×n`, each a thumbnail ([`media::thumb`]) a click zooms and
/// a rest previews larger (the hover card) as its `image` node would. One that
/// can't be drawn reads its name instead (`div.sf-work-shot-ph`).
struct Shots {
	el:    NodeId,
	/// The pictures drawn, a box each.
	drawn: Vec<Shot>,
	boxes: Vec<NodeId>,
}

/// A tool result's picture: its `image` node, blob and name.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Shot {
	id:   String,
	blob: String,
	name: String,
}

impl Shot {
	/// Its thumbnail's view-wide key.
	fn key(&self) -> String {
		format!("{}#fold", self.id)
	}

	/// Pictures from a tool body or a read gallery carried by the run, never an
	/// answer.
	pub(crate) fn of(doc: &Document, node: &Node) -> Vec<Self> {
		if node.subtree_images() == 0 {
			return Vec::new();
		}
		let mut shots = Vec::new();
		if node.kind() == Kind::Tool || part::omp_tool(node).is_some() {
			Self::collect(doc, node, &mut shots);
		} else if reads_only(doc, node) {
			for child in doc
				.children(node)
				.filter(|n| n.subtree_images() > 0 && gallery(n))
			{
				Self::collect(doc, child, &mut shots);
			}
		}
		shots
	}

	/// Collects pictures in display order, even when the fold never mounts the
	/// tool body.
	fn collect(doc: &Document, node: &Node, shots: &mut Vec<Self>) {
		if node.subtree_images() == 0 || node.is_hidden() {
			return;
		}
		if node.kind() == Kind::Image {
			let p = Props(node.props());
			if let Some(blob) = p.str("blob").filter(|b| !b.is_empty()) {
				shots.push(Self {
					id:   node.id().to_owned(),
					blob: blob.to_owned(),
					name: p.str("alt").unwrap_or_default().to_owned(),
				});
			}
			return;
		}
		for child in doc.children(node).filter(|c| c.subtree_images() > 0) {
			Self::collect(doc, child, shots);
		}
	}
}

impl Shots {
	fn build(ui: &mut UiDocument) -> Self {
		let el = ui.create(Tag::Div);
		ui.add_class(el, "sf-deco");
		ui.add_class(el, "sf-work-shots");
		Self { el, drawn: Vec::new(), boxes: Vec::new() }
	}
}

/// Draws the run's shots into its mounted DOM boxes when they changed: a box
/// each, its thumbnail, its name for a tooltip, its `image` node's hover card
/// (omp's peek), when it has one, and a click that zooms the picture.
fn sync_shots_dom(cx: &mut Cx<'_>, key: &str) {
	let (old, boxes, el, shots) = {
		let Some(head) = cx.st.transcript.folds.get_mut(key) else {
			return;
		};
		let Some(dom) = &mut head.dom else {
			return;
		};
		if dom.shots.drawn == head.shots {
			return;
		}
		(
			std::mem::take(&mut dom.shots.drawn),
			std::mem::take(&mut dom.shots.boxes),
			dom.shots.el,
			head.shots.clone(),
		)
	};
	for shot in &old {
		media::thumb_release(cx.ui, cx.st, &shot.key());
	}
	for b in boxes {
		cx.st.chrome.hover.forget(b);
		cx.ui.remove(b);
	}
	// Zoom steps through the whole run, across tools and read galleries.
	let gallery: Rc<[String]> = shots.iter().map(|s| s.id.clone()).collect();
	let mut drawn = Vec::with_capacity(shots.len());
	for shot in &shots {
		let b = el_in(cx.ui, el, Tag::Div, "sf-work-shot");
		cx.ui.set_attr(b, "title", shot.name.clone());
		let card = cx.doc().get(&shot.id).is_some_and(|n| n.card().is_some());
		cx.st.chrome.hover.host(b, &shot.id, card);
		let id = shot.id.clone();
		let gallery = gallery.clone();
		cx.on(b, EventKind::Click, move |st: &mut State, ui, ev| {
			ev.stop();
			view::run_zoom(st, ui, &id, gallery.clone(), ev.mods);
		});
		let ph = el_in(cx.ui, b, Tag::Div, "sf-work-shot-ph");
		let icon = el_in(cx.ui, ph, Tag::Span, "sf-img-ic");
		chips::append_icon(cx.ui, icon, Icon::Image);
		let name = el_in(cx.ui, ph, Tag::Span, "sf-img-alt");
		cx.ui.append_text(name, &shot.name);
		media::thumb(cx, &shot.key(), b, Some(&shot.blob), 8.0);
		drawn.push(b);
	}
	if let Some(dom) = cx
		.st
		.transcript
		.folds
		.get_mut(key)
		.and_then(|head| head.dom.as_mut())
	{
		dom.shots.boxes = drawn;
		dom.shots.drawn = shots;
	}
}

/// The head's note of the steps it holds, a line of its own
/// (`div.sf-deco.sf-work-more`) under the head and its pictures, over the
/// lines that show: the icons of their tools, first seen first, up to
/// [`More::ICONS`], and their count ("+12"); a click lines them up, as one
/// on the head does. A thought step held reads a brain.
struct More {
	el:    NodeId,
	icons: [NodeId; Self::ICONS],
	shown: [Option<Icon>; Self::ICONS],
	count: NodeId,
}

impl More {
	/// The most kinds it shows: past them the count says the rest.
	const ICONS: usize = 4;

	/// Mounts it for the run starting at `key`, with its toggle handlers.
	fn build(cx: &mut Cx<'_>, key: &str) -> Self {
		let ui = &mut *cx.ui;
		let el = deco(ui, "sf-work-more");
		ui.set_attr(
			el,
			"title",
			tr!("fold.show_the_work", shortcut = stencil_kit::named_chord(&["enter"])),
		);
		let icons = [(); Self::ICONS].map(|()| {
			let ic = el_in(ui, el, Tag::Span, "sf-work-more-ic");
			ui.set_attr(ic, "aria-hidden", "true");
			ic
		});
		let count = el_in(ui, el, Tag::Span, "sf-work-more-count");
		on_flip(cx, el, key);
		Self { el, icons, shown: [None; Self::ICONS], count }
	}

	/// Shows the `held` steps while their count is in the projection.
	fn draw(&mut self, ui: &mut UiDocument, steps: &[Step], plan: &[ProjectedItem], held: usize) {
		if plan.first().is_none_or(|item| !item.more) {
			return;
		}
		let mut kinds: Vec<Option<Icon>> = Vec::with_capacity(Self::ICONS);
		for (step, _) in steps.iter().zip(plan).filter(|(_, p)| p.held > 0) {
			let icon = step.icon();
			if !kinds.contains(&icon) {
				kinds.push(icon);
				if kinds.len() == Self::ICONS {
					break;
				}
			}
		}
		for (i, (&ic, shown)) in self.icons.iter().zip(&mut self.shown).enumerate() {
			let icon = kinds.get(i).copied().flatten();
			if *shown != icon {
				chips::set_icon(ui, ic, icon);
				*shown = icon;
			}
			ui.toggle_class(ic, "sf-hidden", icon.is_none());
		}
		ui.set_text(self.count, &format!("+{held}"));
	}
}

/// What a step shows, and how many of its steps the head holds: all when
/// [`Show::Gone`], the first ones of a thought's rail when
/// [`Show::Inline`], else none.
#[derive(Clone, Copy)]
struct ProjectedItem {
	show:    Show,
	held:    usize,
	head:    bool,
	gallery: bool,
	more:    bool,
}

/// Presentation of the document steps and local disclosure state. Does not
/// consult the DOM, viewport or animation clock. Offscreen anchors therefore
/// have exactly the same presentation as mounted ones. Reuse unchanged runs
/// and retain this vector's allocation when the incremental scan revisits one.
#[derive(Default)]
struct Projection {
	items: Vec<ProjectedItem>,
	held:  usize,
}

impl Projection {
	fn update(
		&mut self,
		steps: &[Step],
		working: bool,
		inline: bool,
		fold_finished: bool,
		all: bool,
		opened: &HashSet<String>,
		gallery: bool,
	) {
		let now = |i: usize| (working && i + 1 == steps.len()) || steps[i].live;
		let inline = |i: usize| inline && matches!(steps[i].act, Act::Thoughts);
		let units = |i| {
			if inline(i) && !now(i) {
				steps[i].units()
			} else {
				1
			}
		};
		let open = |i: usize| opened.contains(&steps[i].ids[0]);
		// A finished run folded to its head holds every step the user did
		// not open.
		let bare = fold_finished && !working && !all;
		// Holding a single unit under a new count row would save no space.
		let extra = if all {
			0
		} else if bare {
			(0..steps.len())
				.filter(|&i| !now(i) && !open(i))
				.map(units)
				.sum()
		} else {
			(0..steps.len())
				.map(units)
				.sum::<usize>()
				.saturating_sub(RECENT + 1)
		};
		let mut left = if extra >= 2 { extra } else { 0 };
		self.items.clear();
		self.held = 0;
		for i in 0..steps.len() {
			let n = units(i);
			let open = open(i);
			let held = if now(i) || (bare && open) {
				0
			} else {
				left.min(n)
			};
			left -= held;
			self.held += held;
			let show = if now(i) {
				Show::Now
			} else if held == n {
				Show::Gone
			} else if inline(i) {
				Show::Inline
			} else if open {
				Show::Open
			} else {
				Show::Line
			};
			self.items.push(ProjectedItem {
				show,
				held,
				head: i == 0,
				gallery: i == 0 && gallery,
				more: false,
			});
		}
		if self.held > 0 {
			self.items[0].more = true;
		}
	}
}

/// What a step shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Show {
	/// Nothing: the head holds it.
	Gone,
	/// Its line.
	Line,
	/// Its blocks: the user opened it.
	Open,
	/// Its blocks: a growing run's last step, or a thought of it still
	/// streaming.
	Now,
	/// Its blocks in place of a line: a thought while thoughts read inline
	/// ([`Head::inline`]), its steps on the run's lines.
	Inline,
}

impl Show {
	/// Whether the step's blocks show.
	const fn blocks(self) -> bool {
		matches!(self, Self::Open | Self::Now | Self::Inline)
	}

	/// Whether the step's line shows: as itself, and as its opened step's
	/// head.
	const fn line(self) -> bool {
		matches!(self, Self::Line | Self::Open)
	}
}

/// The previous scan, ordered by when a run closed in `main`.
#[derive(Default)]
pub(crate) struct Scan {
	/// One entry per drawn run, in transcript order.
	runs:    Vec<Checkpoint>,
	/// Index of the first run still waiting at the end of the document.
	waiting: usize,
}

impl Scan {
	/// Keeps only runs whose closing block and any caption lookahead are
	/// before `dirty`. A run closed at EOF must be scanned again on append.
	fn restart(&self, dirty: usize) -> (usize, Resume) {
		let limit = dirty.saturating_sub(1);
		let kept = self
			.runs
			.partition_point(|entry| entry.resume.is_some_and(|resume| resume.next <= limit));
		let resume = kept
			.checked_sub(1)
			.and_then(|i| self.runs[i].resume)
			.unwrap_or_default();
		(kept, resume)
	}
}

/// A drawn run and the state just after the block that closed it.
struct Checkpoint {
	/// The run's first block.
	key:    String,
	/// No resume point if the run closed only at EOF.
	resume: Option<Resume>,
}

/// Scanner state at a run boundary: `cur` is empty and `thinking` is off,
/// unless `closing`.
#[derive(Clone, Copy, Default)]
struct Resume {
	/// Index of the first block not yet read.
	next:       usize,
	/// Block `next` ended the run before and was read up to its words: its
	/// closing thoughts ([`Thoughts::closing`]) open the next run.
	closing:    bool,
	/// First emitted run waiting for the agent to go on.
	waiting:    usize,
	/// The last non-carried reply since the prompt was interrupted, failed
	/// or is still writing. A call after it does not end waiting.
	unfinished: bool,
}

/// One run of steps, from the document.
struct Run {
	/// Its steps.
	steps:  Vec<Step>,
	/// What its head reads.
	header: Header,
	/// The pictures its tools showed.
	shots:  Vec<Shot>,
	/// Scanner state immediately after its closing block, if any.
	resume: Option<Resume>,
}

impl Run {
	/// The run's first block, by which its head is keyed.
	fn key(&self) -> &str {
		&self.steps[0].ids[0]
	}
}

/// The part of a run drawn in its head rather than its lines and pictures.
#[derive(Clone, Copy, PartialEq)]
struct Header {
	/// How long it took (the module docs say how), none when nothing says.
	took: Option<f64>,
	/// Not an archive, nothing follows it but an answer still being written,
	/// no step holds a finished turn's footer ([`footer`]) and its last call
	/// is not one the turn cut (`cancelled`).
	live: bool,
	/// The agent went on after the run.
	done: bool,
	/// The lines its tools changed.
	stat: Stat,
}

impl Header {
	/// Whether the agent still works on it: it is live and the agent has not
	/// gone on after it.
	const fn working(&self) -> bool {
		self.live && !self.done
	}

	/// What its head reads: "Working" while [`Self::working`], else "Worked
	/// for 12.3s", or "Worked" without a duration. Work never reads as
	/// "0.0s": stamps a few ms apart read "0.1s".
	fn label(&self) -> String {
		if self.working() {
			return tr!("fold.working").into_owned();
		}
		self.took.map_or_else(
			|| tr!("fold.worked").into_owned(),
			|ms| tr!("fold.worked_for", duration = clock::format(ms.max(100.0), Format::Short)),
		)
	}
}

/// Lines added and removed, as tool metas say them (`+8 −1`); the view's
/// decoration signature hashes a tool's.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(crate) struct Stat {
	pub(crate) added:   u64,
	pub(crate) removed: u64,
}

/// The [`Stat`] of each tool a scan has read, with the tools nested in it, at
/// its subtree's revision: an edit counts again only the tools holding it,
/// not every call its run nests.
#[derive(Default)]
pub(crate) struct Stats(HashMap<String, Derived<Stat>>);

impl Stats {
	/// What tool `node` and the tools nested in it changed.
	fn of(&mut self, doc: &Document, node: &Node) -> Stat {
		if node.subtree_tools() == 0 {
			return Stat::default();
		}
		if !is_call(node) {
			return self.nested(doc, node);
		}
		let epoch = doc.subtree_epoch(node);
		if let Some(&stat) = self.0.get(node.id()).and_then(|known| known.get(epoch)) {
			return stat;
		}
		let mut stat = Stat::own(doc, node);
		if node.subtree_tools() > 1 {
			stat = stat + self.nested(doc, node);
		}
		if let Some(known) = self.0.get_mut(node.id()) {
			known.set(epoch, stat);
		} else {
			let mut known = Derived::default();
			known.set(epoch, stat);
			self.0.insert(node.id().to_owned(), known);
		}
		stat
	}

	/// What the tools below `node` changed.
	fn nested(&mut self, doc: &Document, node: &Node) -> Stat {
		doc.children(node)
			.filter(|kid| kid.subtree_tools() > 0)
			.fold(Stat::default(), |acc, kid| acc + self.of(doc, kid))
	}

	/// Forgets nodes that are no tool in `doc` any more once they outnumber
	/// the ones that are, so a scan never walks what it remembers for nothing.
	fn prune(&mut self, doc: &Document) {
		if self.0.len() > 2 * doc.root().subtree_tools() as usize {
			self.0.retain(|id, _| doc.get(id).is_some_and(is_call));
		}
	}
}

/// Whether `node` itself counts in [`Node::subtree_tools`].
fn is_call(node: &Node) -> bool {
	node.kind() == Kind::Tool || part::omp_tool(node).is_some()
}

impl Stat {
	/// What tool `node` alone changed, by its `meta` strings' `+N` and `−N`
	/// (`-N`) words, as the tool kind colors them; a write whose meta counts no
	/// lines by its code ([`work_changes::written_stat`]).
	fn own(doc: &Document, node: &Node) -> Self {
		let stat = if node.has_meta() {
			Props(node.props())
				.arr("meta")
				.iter()
				.fold(Self::default(), |acc, meta| acc + Self::words(meta.as_str().unwrap_or_default()))
		} else {
			Self::default()
		};
		if stat == Self::default() {
			work_changes::written_stat(doc, node).unwrap_or_default()
		} else {
			stat
		}
	}

	/// What meta string `meta` says changed: its `+N` and `−N` (`-N`) words.
	pub(crate) fn words(meta: &str) -> Self {
		meta
			.split(' ')
			.filter_map(Self::word)
			.fold(Self::default(), |acc, w| acc + w)
	}

	/// Word `w` as a change: `+N` added, `−N` (`-N`) removed; `None` for any
	/// other word.
	fn word(w: &str) -> Option<Self> {
		let n = |w: &str| {
			w.bytes()
				.all(|b| b.is_ascii_digit())
				.then(|| w.parse::<u64>().ok())
				.flatten()
		};
		if let Some(added) = w.strip_prefix('+').and_then(n) {
			return Some(Self { added, removed: 0 });
		}
		w.strip_prefix('\u{2212}')
			.or_else(|| w.strip_prefix('-'))
			.and_then(n)
			.map(|removed| Self { added: 0, removed })
	}

	/// Meta string `meta` without its change: its ` · `-separated parts
	/// other than those of `+N −N` words alone ("11m24s · $0.58" of
	/// "+184 −41 · 11m24s · $0.58").
	fn rest(meta: &str) -> String {
		meta
			.split(" · ")
			.filter(|part| !part.split(' ').all(|w| Self::word(w).is_some()))
			.collect::<Vec<_>>()
			.join(" · ")
	}

	/// Mounts its `span.sf-work-stat.add` and `.del` in `parent`.
	fn mount(ui: &mut UiDocument, parent: NodeId) -> [NodeId; 2] {
		["add", "del"].map(|sign| {
			let s = el_in(ui, parent, Tag::Span, "sf-work-stat");
			ui.add_class(s, sign);
			s
		})
	}

	/// Writes it into `spans` (from [`Stat::mount`]), a zero hidden; the
	/// text shown ("+8 −1"), for a label.
	fn draw(self, ui: &mut UiDocument, spans: [NodeId; 2]) -> String {
		let mut shown = Vec::new();
		for (el, n, sign) in [(spans[0], self.added, '+'), (spans[1], self.removed, '\u{2212}')] {
			let text = format!("{sign}{n}");
			ui.set_text(el, &text);
			ui.toggle_class(el, "sf-hidden", n == 0);
			if n > 0 {
				shown.push(text);
			}
		}
		shown.join(" ")
	}
}

impl std::ops::Add for Stat {
	type Output = Self;

	fn add(self, other: Self) -> Self {
		Self { added: self.added + other.added, removed: self.removed + other.removed }
	}
}

/// What a step is.
#[derive(PartialEq)]
enum Act {
	/// Thoughts alone.
	Thoughts,
	/// A tool call.
	Call(Call),
	/// Something that arrived while the agent worked.
	Event(Event),
}

/// A work block with the blocks it carries.
#[derive(PartialEq)]
struct Step {
	/// Its blocks, the work block first: `main`'s children, or the thought
	/// sections opening or closing an answer's reply.
	ids:    Vec<String>,
	/// The block its line sits before: its first (in `main`, or in the reply
	/// its thoughts close), or the reply its thoughts open.
	at:     String,
	/// How long it took (ms), when the program says.
	took:   Option<f64>,
	/// What it is.
	act:    Act,
	/// The Spotlight note on it, as its line shows it.
	spot:   Option<Spot>,
	/// One of its Spotlight notes takes a click for the whole run
	/// (`actions.run`).
	runs:   bool,
	/// A thought still streaming: it shows whole, folding into no line until
	/// it ends ([`Projection::update`]).
	live:   bool,
	/// A thought's bodies, in block order: what the head counts it by and
	/// holds of it while thoughts read inline ([`Projection::update`]), and
	/// the rails it seats as one ([`Seat`]).
	bodies: Vec<Body>,
	/// The single-job waits it took in ([`Self::take_wait`]), ascending
	/// indices into [`Self::ids`].
	waits:  Vec<usize>,
}

/// A thought step's body (an `md` right under a thought section, which
/// draws on a rail, [`kinds::md`]): its id, the step's block holding it
/// (an index into [`Step::ids`]) and whether its thought still streams (it
/// joins no rail of the step until it ends).
#[derive(PartialEq)]
struct Body {
	md:    String,
	block: usize,
	/// One unit per rail step when the fold can split it; otherwise only
	/// whether the rail has a step, so it can join its neighbors.
	units: usize,
	live:  bool,
}

const SPOTLIGHT_STAR: &str = "\u{f005}";
const SPOTLIGHT_SHOOTING_STAR: &str = "\u{f1742}";
/// Match omp's Spotlight notices: a shooting star above 10k tokens saved.
const SPOTLIGHT_SHOOTING_TOKENS: f64 = 10_000.0;

/// A step's Spotlight notes as its line shows them: their star and the
/// tokens they saved together.
#[derive(PartialEq)]
struct Spot {
	/// The notes' node ids: their blocks stay folded.
	ids:     Vec<String>,
	/// The first note with a click action, and the action: a click on the
	/// figure runs it. Read from the document, as the notes stay folded,
	/// never mounted, so no handler holds their actions.
	click:   Option<(String, String)>,
	/// The leading note's star, if any.
	star:    Option<Span>,
	/// Tokens saved, summed (negative: reshaping cost more).
	saved:   f64,
	/// [`Self::saved`] of the notes whose shaping applied, without what the
	/// held-back ones would have saved; none when all were held back.
	applied: Option<f64>,
	/// `accent` when any note's shaping applied, else the first's `tone`.
	tone:    Option<String>,
	/// The notes' words, for the tooltip.
	title:   String,
}

impl Spot {
	/// Note `node` (role `omp.tool.spotlight`) as a spot; `None` for other
	/// blocks and a note without a figure in its words.
	fn of(node: &Node) -> Option<Self> {
		if !spotlight_note(node) {
			return None;
		}
		let p = Props(node.props());
		let spans = p.spans_or_text();
		let icon = |s: &&Span| s.has("icon") || (!s.t.is_empty() && s.t.chars().all(text::is_icon));
		let words: String = spans
			.iter()
			.filter(|s| !icon(s))
			.map(|s| s.t.as_str())
			.collect();
		let click = p
			.obj("actions")
			.and_then(|a| a.str("click"))
			.map(|act| (node.id().to_owned(), act.to_owned()));
		// The accessible name has the exact count where the words round it.
		let saved = p.str("aria").and_then(saved).or_else(|| saved(&words))?;
		Some(Self {
			ids: vec![node.id().to_owned()],
			click,
			star: spans.into_iter().find(|s| icon(&s)),
			saved,
			applied: (!words.contains("would save")).then_some(saved),
			tone: p.tone().map(str::to_owned),
			title: words.trim().to_owned(),
		})
	}

	/// Adds note `other` of the same step.
	fn join(&mut self, other: Self) {
		if other.leads(self) {
			self.star = other.star;
			self.tone = other.tone;
		}
		self.ids.extend(other.ids);
		self.click = self.click.take().or(other.click);
		self.saved += other.saved;
		self.applied = sum(self.applied, other.applied);
		self.title = format!("{} · {}", self.title, other.title);
	}

	/// Prefer an applied note's accent, then a note with a star.
	fn leads(&self, current: &Self) -> bool {
		let accent = |s: &Self| s.tone.as_deref() == Some("accent");
		(!accent(current) && accent(self))
			|| (accent(current) == accent(self) && current.star.is_none() && self.star.is_some())
	}

	/// The figure a step's line shows, by the rule of the run's
	/// [`Self::total`].
	fn figure(&self) -> f64 {
		self.applied.unwrap_or(self.saved)
	}

	/// The run's total and the step that lends it a star and tone. Held-back
	/// notes saved nothing: they count only in a run without any other.
	fn total(steps: &[Step]) -> Option<(&Self, f64)> {
		let mut spots = steps.iter().filter_map(|step| step.spot.as_ref());
		let first = spots.next()?;
		let (mut star, mut saved, mut applied) = (first, first.saved, first.applied);
		for spot in spots {
			saved += spot.saved;
			applied = sum(applied, spot.applied);
			if spot.leads(star) {
				star = spot;
			}
		}
		Some((star, applied.unwrap_or(saved)))
	}
}

/// Whether `node` is omp's Spotlight note.
fn spotlight_note(node: &Node) -> bool {
	node.role() == Some("omp.tool.spotlight")
}

/// The action note `node` runs for its whole run, if any.
fn run_act(node: &Node) -> Option<&str> {
	Props(node.props()).obj("actions")?.str("run")
}

/// The click on the Spotlight total of a run of blocks `ids`: the first note
/// with a `run` action, the action, and the `key`s of all the run's notes in
/// order, those without a figure too, so the program knows which run it is.
pub(crate) fn spotlight_run<'d>(
	doc: &'d Document,
	ids: &[String],
) -> Option<(&'d Node, &'d str, Vec<&'d str>)> {
	let notes = || {
		ids.iter()
			.filter_map(|id| doc.get(id))
			.filter(|n| spotlight_note(n))
	};
	let (node, act) = notes().find_map(|n| Some((n, run_act(n)?)))?;
	let keys = notes()
		.filter_map(|n| Props(n.props()).str("key"))
		.collect();
	Some((node, act, keys))
}

/// The Spotlight star and figure on a run's head or a step's line.
struct SpotFigure {
	el:       NodeId,
	icon:     NodeId,
	count:    NodeId,
	star:     Option<Span>,
	shooting: bool,
	value:    String,
}

impl SpotFigure {
	fn mount(ui: &mut UiDocument, parent: NodeId) -> Self {
		let el = el_in(ui, parent, Tag::Span, "sf-work-spot");
		ui.add_class(el, "sf-hidden");
		let icon = el_in(ui, el, Tag::Span, "sf-work-spot-icon");
		ui.add_class(icon, "sf-hidden");
		let count = el_in(ui, el, Tag::Span, "sf-work-spot-count");
		ui.add_class(count, "sf-hidden");
		Self { el, icon, count, star: None, shooting: false, value: String::new() }
	}

	/// Shows "★ 2.2k" saved, "★ +340" spent, or without a figure the star alone
	/// when it `opens` something, else nothing. What opens something always has
	/// a star, a plain one when the notes bring none (omp's held-back ones).
	/// Reports a change to the accessible count.
	fn draw(&mut self, ui: &mut UiDocument, figure: Option<(&Spot, f64)>, opens: bool) -> bool {
		let tone = figure.and_then(|(spot, _)| spot.tone.as_ref());
		match tone {
			Some(tone) => ui.set_attr(self.el, "data-tone", tone.clone()),
			None => ui.remove_attr(self.el, "data-tone"),
		}
		let star = figure.and_then(|(spot, _)| spot.star.as_ref());
		let plain = (opens && star.is_none()).then(|| Span {
			t: SPOTLIGHT_STAR.into(),
			s: "icon".into(),
			..Span::default()
		});
		let saved = figure.map_or(0.0, |(_, saved)| saved);
		self.draw_star(ui, star.or(plain.as_ref()), saved);
		ui.toggle_class(self.el, "sf-hidden", figure.is_none() && !opens);
		let value = match figure {
			None => String::new(),
			Some(_) if saved < 0.0 => format!("+{}", compact(-saved)),
			Some(_) => compact(saved),
		};
		if self.value == value {
			return false;
		}
		ui.set_text(self.count, &value);
		ui.toggle_class(self.count, "sf-hidden", value.is_empty());
		self.value = value;
		true
	}

	/// Keeps the twinkle in phase as the count changes. Only a tier change
	/// swaps between on-screen stars and plays the arrival on their wrapper.
	fn draw_star(&mut self, ui: &mut UiDocument, star: Option<&Span>, saved: f64) {
		let known = |s: &Span| matches!(s.t.as_str(), SPOTLIGHT_STAR | SPOTLIGHT_SHOOTING_STAR);
		let shooting = saved > SPOTLIGHT_SHOOTING_TOKENS && star.is_some_and(known);
		if self.star.as_ref() == star && self.shooting == shooting {
			return;
		}
		let swaps = self.shooting != shooting
			&& self.star.as_ref().is_some_and(known)
			&& star.is_some_and(known);
		self.star = star.cloned();
		self.shooting = shooting;
		ui.toggle_class(self.icon, "sf-hidden", star.is_none());
		match star {
			Some(s) if known(s) => {
				let glyph = if shooting {
					SPOTLIGHT_SHOOTING_STAR
				} else {
					SPOTLIGHT_STAR
				};
				if s.t == glyph {
					text::render(ui, self.icon, std::slice::from_ref(s));
				} else {
					text::render(ui, self.icon, &[Span { t: glyph.into(), ..s.clone() }]);
				}
			},
			Some(s) => text::render(ui, self.icon, std::slice::from_ref(s)),
			None => text::render(ui, self.icon, &[]),
		}
		if swaps && !ui.reduced_motion {
			let from = if shooting {
				Transform::from([Transform::translate_x(-4.0_f32), Transform::scale(0.8)])
			} else {
				Transform::scale(0.85)
			};
			ui.animate(
				self.icon,
				vec![
					Keyframe::new()
						.set(Property::Opacity, 0.35_f32)
						.set(Property::Transform, from),
					Keyframe::new()
						.set(Property::Opacity, 1.0_f32)
						.set(Property::Transform, Transform::default()),
				],
				timing(220.0, OUT, Fill::None),
			);
		}
	}
}

/// What a tool call's line reads.
#[derive(PartialEq)]
struct Call {
	/// The tool's icon.
	icon:        Option<Icon>,
	/// The verb ("Bash"), else the tool's name.
	title:       String,
	/// Whether the body already shows the facts the verb would repeat.
	intent_only: bool,
	/// The model's intent line, when it gave one.
	intent:      Option<String>,
	/// A single-job wait's job, by the name its launch's intent gave it,
	/// capitalized as [`Self::intent`]: the call that launched it takes the
	/// wait in ([`Step::take_wait`]).
	job:         Option<String>,
	/// The command or target, on one line.
	cmd:         String,
	/// The file a click on [`Self::cmd`] opens, when it is a path.
	href:        Option<String>,
	/// Its `status` (the line's `data-state`).
	status:      String,
	/// What it did to the machine, when the program says.
	access:      Option<Access>,
	/// The lines it and the tools in it changed.
	stat:        Stat,
	/// It ran out its time with nothing to show (`expired`): its icon is
	/// struck through.
	expired:     bool,
	/// The tool has a body to show under its line.
	body:        bool,
}

/// An event step's block as its line reads it: a finished background
/// agent's or job's receipt, or another agent's IRC message. The agent did
/// neither: it arrived while the agent worked.
#[derive(PartialEq)]
struct Event {
	/// `receipt` or `irc` (the line's `data-kind`).
	kind:  &'static str,
	/// A receipt's status glyph, a message's bubble.
	icon:  Icon,
	/// "`bg_9` failed", "1 failed, 2 finished", "IRC ← Name".
	text:  String,
	/// A receipt's summary line, a message's first line.
	cmd:   String,
	/// A receipt's `data-state` ([`Ended::state`]); none for a message.
	state: Option<&'static str>,
	/// The lines a receipt's job changed, by its meta's `+N −N`: its line's,
	/// never the run's.
	stat:  Stat,
	/// A lone receipt's meta past its change ("26m51s · $5.83",
	/// [`Stat::rest`]), read where a tool's line reads its time: opened from
	/// the line, the receipt shows no head. Empty for a message and for
	/// receipts delivered together, each keeping its head.
	time:  String,
}

/// The roles of omp's IRC cards of messages other agents sent.
const IRC: [&str; 4] =
	["omp.irc.incoming", "omp.irc.relay", "omp.irc.autoreply", "omp.irc.workpool"];

impl Event {
	/// Block `node` as an event: an IRC card ([`IRC`]), a receipt
	/// (`omp.fleet.receipt`), or the `omp.status-block` delivering receipts
	/// (with notes), itself alone in an `omp.activity`; `None` for anything
	/// else.
	fn of(doc: &Document, node: &Node) -> Option<Self> {
		let role = node.role()?;
		if node.kind() == Kind::Card && IRC.contains(&role) {
			return Some(Self::irc(doc, node));
		}
		Self::receipts(doc, &receipts(doc, node))
	}

	/// IRC card `node`: its head's title ("IRC ← Name", not the muted tail)
	/// and its body's first line.
	fn irc(doc: &Document, node: &Node) -> Self {
		let title: String = Props(node.props())
			.text("head")
			.iter()
			.filter(|s| !s.has("muted"))
			.map(|s| s.t.as_str())
			.collect();
		let body = doc
			.children(node)
			.find(|k| k.kind() == Kind::Md)
			.and_then(|md| Props(md.props()).str("text"))
			.unwrap_or_default();
		Self {
			kind:  "irc",
			icon:  Icon::Message,
			text:  title.trim().to_owned(),
			cmd:   one_line(body.trim()),
			state: None,
			stat:  Stat::default(),
			time:  String::new(),
		}
	}

	/// Receipts `receipts` delivered together: a lone one's name and verb
	/// ("`bg_9` failed") and its meta past its stat; several, how many ended
	/// each way, worst first ("1 failed, 2 finished"), the worst's glyph and
	/// state. Their summaries and their meta's stats summed either way;
	/// `None` when there are none.
	fn receipts(doc: &Document, receipts: &[&Node]) -> Option<Self> {
		let plain = |n: &Node| {
			text::plain(&Props(n.props()).spans_or_text())
				.trim()
				.to_owned()
		};
		let part = |r: &Node, role: &str| by_role(doc, r, role).map(plain).filter(|s| !s.is_empty());
		let (mut lines, mut stat) = (Vec::new(), Stat::default());
		// How many ended each way, with the verb the first of them reads.
		let mut ends: Vec<(Ended, String, usize)> = Vec::new();
		let mut time = String::new();
		for &r in receipts {
			let p = Props(r.props());
			let ended = Ended::parse(p.str("status"));
			if let Some((.., n)) = ends.iter_mut().find(|(e, ..)| *e == ended) {
				*n += 1;
			} else {
				let verb = part(r, "omp.fleet.receipt.verb")
					.unwrap_or_else(|| p.str("status").unwrap_or_default().to_owned());
				ends.push((ended, verb, 1));
			}
			lines.extend(part(r, "omp.fleet.receipt.line").map(|l| one_line(&l)));
			if let Some(meta) = part(r, "omp.fleet.receipt.meta") {
				stat = stat + Stat::words(&meta);
				if let [_] = receipts {
					time = Stat::rest(&meta);
				}
			}
		}
		ends.sort_by_key(|&(e, ..)| Reverse(e));
		let worst = ends.first()?.0;
		let text = match receipts {
			// A lone one's line is its head, hidden once it opens.
			[r] => {
				let name = part(r, "omp.fleet.receipt.name")
					.or_else(|| Props(r.props()).str("ref").map(str::to_owned))
					.unwrap_or_default();
				format!("{name} {}", ends[0].1).trim().to_owned()
			},
			// Several keep their heads naming each, so the line only counts.
			_ => ends
				.iter()
				.map(|(_, verb, n)| format!("{n} {verb}"))
				.collect::<Vec<_>>()
				.join(", "),
		};
		Some(Self {
			kind: "receipt",
			icon: worst.icon(),
			text,
			cmd: lines.join(" · "),
			state: Some(worst.state()),
			stat,
			time,
		})
	}
}

/// How a background agent or job ended (a receipt's `status`), least to
/// most consequential: of several delivered together, the worst's glyph
/// reads and its count leads the line.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Ended {
	Done,
	Stopped,
	Failed,
}

impl Ended {
	/// `status` prop `s` (`done`, `stopped`, `failed`); done for anything
	/// else.
	fn parse(s: Option<&str>) -> Self {
		match s {
			Some("failed") => Self::Failed,
			Some("stopped") => Self::Stopped,
			_ => Self::Done,
		}
	}

	/// Its glyph: a check, a square, a triangle alert.
	const fn icon(self) -> Icon {
		match self {
			Self::Done => Icon::Check,
			Self::Stopped => Icon::Stop,
			Self::Failed => Icon::Warn,
		}
	}

	/// The line's `data-state`: a failure reads as a failed tool's.
	const fn state(self) -> &'static str {
		match self {
			Self::Done => "done",
			Self::Stopped => "stopped",
			Self::Failed => "error",
		}
	}
}

/// The receipts block `node` delivers: itself when one, those of an
/// `omp.status-block` (its other children are notes), or those of the one
/// block of an `omp.activity`; empty for anything else.
fn receipts<'d>(doc: &'d Document, node: &'d Node) -> Vec<&'d Node> {
	match node.role() {
		Some("omp.fleet.receipt") => vec![node],
		Some("omp.status-block") => doc
			.children(node)
			.filter(|k| k.role() == Some("omp.fleet.receipt"))
			.collect(),
		Some("omp.activity") => {
			let mut kids = doc.children(node);
			match (kids.next(), kids.next()) {
				(Some(kid), None) => receipts(doc, kid),
				_ => Vec::new(),
			}
		},
		_ => Vec::new(),
	}
}

/// `node`'s first descendant with role `role`, depth first.
fn by_role<'d>(doc: &'d Document, node: &'d Node, role: &str) -> Option<&'d Node> {
	doc.children(node).find_map(|kid| {
		if kid.role() == Some(role) {
			Some(kid)
		} else {
			by_role(doc, kid, role)
		}
	})
}

/// What a tool call did, least to most consequential: its `access` prop
/// (omp sets it on bash calls from what the shell's filesystem saw).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
	/// It read files.
	Read,
	/// It wrote files.
	Write,
	/// It ran a program outside the shell.
	Execute,
}

impl Access {
	/// `access` prop `s`; `None` for anything else.
	fn parse(s: &str) -> Option<Self> {
		match s {
			"read" => Some(Self::Read),
			"write" => Some(Self::Write),
			"execute" => Some(Self::Execute),
			_ => None,
		}
	}

	/// The icon's `data-access`, which draws its corner dot: none for reads.
	const fn mark(self) -> Option<&'static str> {
		match self {
			Self::Read => None,
			Self::Write => Some("write"),
			Self::Execute => Some("execute"),
		}
	}

	/// What it did, in words (the icon's tooltip).
	fn words(self) -> String {
		match self {
			Self::Read => tr!("fold.read_files"),
			Self::Write => tr!("fold.wrote_files"),
			Self::Execute => tr!("fold.ran_programs"),
		}
		.into_owned()
	}
}

/// What a block is as work.
enum Work {
	/// A tool call and how long it took.
	Call(Call, Option<f64>),
	/// A reply holding only thoughts, how long they took, and whether one
	/// still streams ([`part::live`]).
	Thoughts(Option<f64>, bool),
	/// Something that arrived while the agent worked.
	Event(Event),
}

/// A step's line: `div.sf-deco.sf-work-line > div.sf-work-row >
/// [span.sf-work-ic, span.sf-work-text, span.sf-work-stat×2, span.sf-work-cmd,
/// span.sf-work-time, span.sf-work-spot, span.sf-chev]`. The command's text
/// sits in an inner span, which is a button (`.sf-work-line-path`) when it is
/// a path, so the empty space beside it still toggles the line. `.thought` for
/// thoughts, `.bare` without an intent, `.open` while its step shows,
/// `.expired` for a call that ran out its time (its icon struck), `.inert`
/// (no button) when opening its step would show nothing new, an
/// event's `data-kind` (`receipt`, `irc`). The icon's `data-access`
/// (`write`, `execute`) draws its corner dot.
struct Line {
	el:   NodeId,
	/// The block it sits before ([`Step::at`]), whose window it shares.
	at:   String,
	/// A folded-away step only needs its event target until it first shows.
	body: Option<LineBody>,
	/// The last open state drawn on this line and its accessibility state.
	open: Option<bool>,
}

struct LineBody {
	ic:   NodeId,
	text: NodeId,
	/// The lines the step's tools changed ([`Stat::mount`]).
	stat: [NodeId; 2],
	/// The text inside `span.sf-work-cmd`.
	cmd:  NodeId,
	time: NodeId,
	spot: SpotFigure,
	/// The icon drawn.
	icon: Option<Icon>,
}

/// Heads, lines, folds and places the runs of `main`'s blocks in `region`.
///
/// Finds the runs again ([`rescan_runs`]) and marks their blocks ([`apply`])
/// before `main`'s window mounts: a block of a folded step takes no room
/// ([`State::fold_block`]) and mounts as a stub or joins the unit before
/// it, so a first view of a long folded transcript fills in one layout.
/// [`sync`] then draws the runs' heads and lines once the blocks are
/// placed.
pub fn rescan(cx: &mut Cx<'_>, main: &Node) {
	rescan_runs(cx, main);
	let keys = std::mem::take(&mut cx.st.transcript.fold_touched);
	for key in &keys {
		if cx.st.transcript.folds.contains_key(key) {
			apply(cx.ui, cx.st, key, true);
		}
	}
	cx.st.transcript.fold_touched = keys;
}

/// Run ownership of blocks and line anchors, updated only for runs rescan
/// touched. The reverse entries let a changed or removed head forget its
/// old blocks without scanning the transcript.
#[derive(Default)]
pub(crate) struct Index {
	/// The run whose marks or placement depend on this node.
	by_block: HashMap<Rc<str>, Rc<str>>,
	/// The last indexed nodes of each run, sharing their ids with `by_block`.
	by_run:   HashMap<Rc<str>, Vec<Rc<str>>>,
	revision: u64,
}

impl Index {
	/// The revision of the work runs and their visibility choices used by find.
	pub(crate) const fn revision(&self) -> u64 {
		self.revision
	}

	const fn changed(&mut self) {
		self.revision = self.revision.wrapping_add(1);
	}

	/// Replaces the touched runs' entries, removing all old memberships
	/// first: a block can move from one changed run to another.
	fn refresh(&mut self, heads: &HashMap<String, Head>, touched: &HashSet<String>) {
		if touched.is_empty() {
			return;
		}
		self.changed();
		for key in touched {
			if let Some(ids) = self.by_run.remove(key.as_str()) {
				for id in ids {
					self.by_block.remove(&*id);
				}
			}
		}
		for key in touched {
			let Some(head) = heads.get(key) else {
				continue;
			};
			let key: Rc<str> = Rc::from(key.as_str());
			let mut ids = Vec::new();
			for step in &head.steps {
				let anchor = (!step.ids.contains(&step.at)).then_some(&step.at);
				for id in step.ids.iter().chain(anchor) {
					let id: Rc<str> = Rc::from(id.as_str());
					self.by_block.insert(Rc::clone(&id), Rc::clone(&key));
					ids.push(id);
				}
			}
			self.by_run.insert(key, ids);
		}
	}
}

/// Updates the folds affected by rescan, `main`'s block placement, or motion.
/// `unfolded` and a forced look pass refresh every head.
pub fn sync(cx: &mut Cx<'_>, region: NodeId, changed: &[String], unfolded: bool) {
	let doc = cx.doc();
	let transcript = &mut cx.st.transcript;
	let mut keys = std::mem::take(&mut transcript.fold_touched);
	transcript.fold_index.refresh(&transcript.folds, &keys);
	keys.retain(|key| transcript.folds.contains_key(key));
	let force = cx.st.look.force;
	if force {
		// Redrawn heads no longer have an open queued by their old lines.
		for head in transcript.folds.values_mut() {
			head.pending.clear();
		}
	}
	let mut include = |key: &str| {
		if !keys.contains(key) {
			keys.insert(key.to_owned());
		}
	};
	if unfolded || force {
		for key in transcript.folds.keys() {
			include(key);
		}
	} else {
		for id in changed {
			if let Some(key) = transcript.fold_index.by_block.get(id.as_str()) {
				include(key);
			}
			// A reply's opening thoughts can join the preceding step, whose
			// line is anchored to a different block, and its closing thoughts
			// open a run whose head it holds.
			if let Some(reply) = doc.get(id).filter(|n| part::reply_shaped(n)) {
				for child in doc.children(reply).filter(|n| view::is_thought(n)) {
					if let Some(key) = transcript.fold_index.by_block.get(child.id()) {
						include(key);
					}
				}
			}
			if let Some(calls) = doc.get(id).and_then(|n| packed(doc, n)) {
				for block in calls {
					if let Some(key) = transcript.fold_index.by_block.get(&**block) {
						include(key);
					}
				}
			}
		}
		for (key, head) in &transcript.folds {
			if head.moving || !head.pending.is_empty() {
				include(key);
			}
		}
	}
	let mut closing = HashSet::default();
	for (key, head) in &transcript.folds {
		if head.closing {
			include(key);
			closing.insert(key.clone());
		}
	}
	unmount_gone(cx, region);
	for key in &keys {
		open_pending(cx.ui, cx.st, key);
		mount_head(cx, key, region);
		mount_lines(cx, key, region);
		// A block virtualized away mid-close still needs to finish folding
		// in the item model; other runs already have their virtual marks.
		apply(cx.ui, cx.st, key, closing.contains(key));
		place(cx.ui, cx.st, key, region);
	}
}

/// Finds runs again from the last safe boundary and updates only changed heads.
fn rescan_runs(cx: &mut Cx<'_>, main: &Node) {
	let fold = cx.st.look.fold_work;
	let force = cx.st.look.force;
	let dirty = cx.st.transcript.blocks.dirty_from.take().unwrap_or(0);
	let mut scan = std::mem::take(&mut cx.st.transcript.fold_scan);
	let (kept, resume) = if fold && !force {
		scan.restart(dirty)
	} else {
		(0, Resume::default())
	};
	let (runs, waiting) = if fold {
		let archived = cx.surface.role() == Some("omp.session.archive");
		let inline = cx.st.look.expand_thoughts;
		let doc = cx.doc();
		let transcript = &mut cx.st.transcript;
		project_suffix(
			doc,
			main,
			kept,
			resume,
			archived,
			inline.then_some(&mut transcript.rail_lens),
			&mut transcript.fold_stats,
		)
	} else {
		(Vec::new(), 0)
	};
	cx.st.transcript.fold_touched.clear();

	let stale = forget_tail(cx, &scan.runs[kept..], &runs, force);
	// The runs waiting at the boundary all go on at the same later signal.
	// Only visit these preserved heads if that signal came or went.
	let done = resume.waiting < waiting;
	if done != (resume.waiting < scan.waiting) {
		for entry in &scan.runs[resume.waiting..kept] {
			// A kept checkpoint names a drawn head; one never drawn has
			// nothing to restate.
			let Some(head) = cx.st.transcript.folds.get_mut(&entry.key) else {
				continue;
			};
			let Some(mut header) = head.header else {
				continue;
			};
			header.done = done;
			head.set_header(cx.ui, header, false);
			head.project(!head.shots.is_empty());
			cx.st.transcript.fold_touched.insert(entry.key.clone());
		}
	}
	scan.runs.truncate(kept);
	for run in runs {
		let key = run.key().to_owned();
		let resume = run.resume;
		draw_run(cx, &key, run);
		scan.runs.push(Checkpoint { key, resume });
	}
	scan.waiting = waiting;
	cx.st.transcript.fold_scan = scan;
	for md in stale {
		kinds::md::seat(cx.ui, cx.st, &md, Seat::default());
	}
}

/// Removes gone heads and collects the rails to show whole again. Only the
/// rescanned suffix can lose blocks or rail bodies: each belongs to one run.
fn forget_tail(cx: &mut Cx<'_>, old: &[Checkpoint], runs: &[Run], force: bool) -> Vec<String> {
	if old.is_empty() {
		return Vec::new();
	}
	let keep: HashMap<&str, &Run> = runs.iter().map(|run| (run.key(), run)).collect();
	let work: HashSet<&str> = runs
		.iter()
		.flat_map(|r| &r.steps)
		.flat_map(|s| s.ids.iter().map(String::as_str))
		.collect();
	let counted: Option<HashSet<&str>> = (!cx.st.transcript.rail_seats.is_empty()).then(|| {
		runs
			.iter()
			.flat_map(|r| &r.steps)
			.flat_map(|s| &s.bodies)
			.map(|b| b.md.as_str())
			.collect()
	});
	let mut marked = Vec::new();
	let mut stale = Vec::new();
	for Checkpoint { key, .. } in old {
		let next = keep.get(key.as_str()).copied();
		let Some(head) = cx.st.transcript.folds.get(key) else {
			continue;
		};
		if !force
			&& next.is_some_and(|run| {
				head.draws(run, cx.st.look.expand_thoughts, cx.st.look.fold_finished)
			}) {
			continue;
		}
		marked.extend(
			head
				.steps
				.iter()
				.flat_map(|s| s.ids.iter().chain([&s.at]))
				.filter(|id| !work.contains(id.as_str()))
				.cloned(),
		);
		if let Some(counted) = &counted {
			stale.extend(
				head
					.steps
					.iter()
					.flat_map(|s| &s.bodies)
					.map(|b| &b.md)
					.filter(|id| {
						!counted.contains(id.as_str())
							&& cx.st.transcript.rail_seats.contains_key(id.as_str())
					})
					.cloned(),
			);
		}
		if next.is_none() {
			let Some(head) = cx.st.transcript.folds.remove(key) else {
				continue;
			};
			// Its blocks stop closing with it; its own elements go with it.
			for step in &head.steps {
				for id in &step.ids {
					if let Some(el) = cx.st.nodes.get(id).map(|m| m.el) {
						stay(cx.ui, el);
					}
				}
			}
			head.remove(cx.ui, cx.st);
			cx.st.transcript.fold_touched.insert(key.clone());
		} else if force {
			// A detached head or line would come back in the old look's
			// styles. Drop its DOM (keeping user choices); `mount_head` and
			// `mount_lines` rebuild only for runs whose blocks are mounted.
			let Some(mut old) = cx.st.transcript.folds.remove(key) else {
				continue;
			};
			let mut head = Head::empty();
			head.all = old.all;
			head.opened = std::mem::take(&mut old.opened);
			head.opens = std::mem::take(&mut old.opens);
			old.remove(cx.ui, cx.st);
			cx.st.transcript.folds.insert(key.clone(), head);
		}
	}
	unmark(cx, &marked);
	stale
}

/// Releases blocks no longer held in the suffix, leaving retained marks
/// alone so their arrival does not restart.
fn unmark(cx: &mut Cx<'_>, marked: &[String]) {
	if marked.is_empty() {
		return;
	}
	let ms = motion_ms(cx.ui, cx.st);
	let zoom = cx.st.zoom;
	for id in marked {
		if let Some(el) = cx.st.nodes.get(id).map(|m| m.el) {
			stay(cx.ui, el);
			// One that showed eases from where the run's marks held it.
			let top = ms
				.filter(|_| shown(cx.ui, el))
				.map(|ms| (ms, top_margin(cx.ui, el, zoom)));
			for mark in [
				"sf-folded",
				"sf-work",
				"sf-work-now",
				"sf-work-open",
				"sf-work-inline",
				"sf-work-lead",
			] {
				cx.ui.toggle_class(el, mark, false);
			}
			if let Some((ms, top)) = top {
				ease_top(cx.ui, el, top, ms);
			}
		}
		cx.st.fold_block(cx.ui, id, false);
		cx.st.transcript.blocks.decorate(id, false);
	}
}

/// Keeps an unchanged head and its lines, or updates the run model in place
/// (painting its DOM immediately if already mounted, else deferring DOM
/// creation to [`mount_head`] when its first block enters the window).
fn draw_run(cx: &mut Cx<'_>, key: &str, run: Run) {
	if !cx.st.transcript.folds.contains_key(key) {
		cx.st.transcript.folds.insert(key.to_owned(), Head::empty());
	}
	let Some(head) = cx.st.transcript.folds.get_mut(key) else {
		return;
	};
	let inline = cx.st.look.expand_thoughts;
	let fold_finished = cx.st.look.fold_finished;
	if head.draws(&run, inline, fold_finished) {
		return;
	}
	head.inline = inline;
	head.fold_finished = fold_finished;
	let mut spot_changed = false;
	if head.steps != run.steps {
		let firsts: HashSet<&str> = run.steps.iter().map(|s| s.ids[0].as_str()).collect();
		for (_, line) in head.lines.extract_if(|id, _| !firsts.contains(id.as_str())) {
			cx.ui.remove(line.el);
		}
		head.opened.retain(|id| firsts.contains(id.as_str()));
		head.opens.retain(|id, _| firsts.contains(id.as_str()));
		head.steps = run.steps;
		if let Some(dom) = &mut head.dom {
			spot_changed = dom.draw_spot(cx.ui, cx.rc, key, &head.steps);
		}
		for step in &head.steps {
			let Some(line) = head.lines.get_mut(&step.ids[0]) else {
				continue;
			};
			line.at.clone_from(&step.at);
			if let Some(body) = &mut line.body {
				draw(cx.ui, line.el, body, step);
			}
		}
	}
	head.shots = run.shots;
	head.set_header(cx.ui, run.header, spot_changed);
	head.project(!head.shots.is_empty());
	if head.dom.is_some() {
		sync_shots_dom(cx, key);
	}
	cx.st.transcript.fold_touched.insert(key.to_owned());
}

/// The bodies of thought step blocks `ids` (thought-only replies, or the
/// thought sections opening an answer). Only a finished step reading inline
/// needs exact rail lengths; a whole rail can be seated without parsing it.
fn bodies(
	doc: &Document,
	ids: &[String],
	mut lens: Option<&mut HashMap<String, Derived<usize>>>,
) -> Vec<Body> {
	let mut out = Vec::new();
	for (block, id) in ids.iter().enumerate() {
		let Some(node) = doc.get(id) else {
			continue;
		};
		let own = view::is_thought(node);
		let sections = std::iter::once(node)
			.filter(|_| own)
			.chain(doc.children(node).filter(|k| !own && view::is_thought(k)));
		for section in sections {
			let live = part::live(section);
			for md in doc.children(section).filter(|k| k.kind() == Kind::Md) {
				let units = match lens.as_deref_mut() {
					Some(lens) => kinds::md::rail_len(lens, doc, md),
					None => usize::from(Props(md.props()).str("text").is_some_and(|s| !s.is_empty())),
				};
				out.push(Body { md: md.id().to_owned(), block, units, live });
			}
		}
	}
	out
}

/// Drops the heads and lines whose blocks left `region`'s window: they are
/// built again with their blocks ([`mount_head`], [`mount_lines`]), so what a
/// view holds, and frees when it goes, follows its window rather than every
/// run it was scrolled past. What the user opened stays in the model.
fn unmount_gone(cx: &mut Cx<'_>, region: NodeId) {
	let ui = &*cx.ui;
	let nodes = &cx.st.nodes;
	let mounted = |at: &str| {
		nodes
			.get(at)
			.is_some_and(|m| slot(ui, m.el, region).is_some())
	};
	let mut heads = Vec::new();
	let mut lines = Vec::new();
	for head in cx.st.transcript.folds.values_mut() {
		if head.dom.is_none() && head.lines.is_empty() {
			continue;
		}
		if !head.steps.first().is_some_and(|step| mounted(&step.at)) {
			heads.extend(head.dom.take());
		}
		// Only the lines held, not the run's steps: a run can have thousands.
		let gone = head.lines.extract_if(|_, line| !mounted(&line.at));
		lines.extend(gone.map(|(_, line)| line.el));
	}
	for el in lines {
		cx.ui.discard(el);
	}
	for dom in heads {
		dom.remove(cx.ui, cx.st);
	}
}

/// Mounts the DOM of the run's head when its first block is in `region`,
/// syncing its Spotlight figure, header, and read thumbnails on first mount.
fn mount_head(cx: &mut Cx<'_>, key: &str, region: NodeId) {
	let needs = cx.st.transcript.folds.get(key).is_some_and(|head| {
		head.dom.is_none()
			&& head
				.steps
				.first()
				.and_then(|step| cx.st.nodes.get(&step.at))
				.is_some_and(|m| slot(cx.ui, m.el, region).is_some())
	});
	if !needs {
		return;
	}
	let dom = build_dom(cx, key);
	if let Some(head) = cx.st.transcript.folds.get_mut(key) {
		head.dom = Some(dom);
		if let Some(dom) = &mut head.dom {
			let spot_changed = dom.draw_spot(cx.ui, cx.rc, key, &head.steps);
			if let Some(header) = head.header {
				dom.draw_header(cx.ui, header, spot_changed);
			}
		}
	}
	sync_shots_dom(cx, key);
}

/// Mounts the DOM elements and toggle handlers for the run starting at `key`.
fn build_dom(cx: &mut Cx<'_>, key: &str) -> HeadDom {
	let ui = &mut *cx.ui;
	let el = ui.create(Tag::Div);
	ui.add_class(el, "sf-deco");
	ui.add_class(el, "sf-work-head");
	ui.set_attr(el, "role", "group");
	let label = el_in(ui, el, Tag::Span, "sf-work-label");
	ui.set_attr(label, "role", "button");
	ui.set_attr(label, "tabindex", "0");
	let shots = Shots::build(ui);
	let counter = el_in(ui, el, Tag::Span, "sf-work-counter");
	ui.set_attr(counter, "role", "button");
	ui.set_attr(counter, "tabindex", "0");
	ui.set_attr(counter, "aria-label", tr!("work_review.title"));
	ui.set_attr(counter, "aria-haspopup", "dialog");
	let stat = Stat::mount(ui, counter);
	let spot = SpotFigure::mount(ui, el);
	let chev = el_in(ui, el, Tag::Span, "sf-chev");
	ui.set_attr(chev, "aria-hidden", "true");
	chips::set_icon(ui, chev, Some(Icon::Chev));
	on_flip(cx, el, key);
	cx.st.chrome.hover.host_work(counter, key);
	for kind in [EventKind::Click, EventKind::KeyDown] {
		let key = key.to_owned();
		cx.on(counter, kind, move |st, ui, ev| {
			if kind == EventKind::KeyDown && !matches!(ev.key, Some(Key::Enter | Key::Space)) {
				return;
			}
			ev.stop();
			ev.prevent();
			if kind == EventKind::Click && view::click_selected(ui) {
				return;
			}
			st.chrome.hover.dismiss(counter, ui.now);
			st.chrome.review_request = Some(key.clone());
			st.dirty = true;
			let now = ui.now;
			ui.wake_at(now);
		});
	}
	let more = More::build(cx, key);
	HeadDom {
		el,
		counter,
		label,
		stat,
		spot,
		spot_opens: false,
		more,
		shots,
		drawn_header: None,
		painted_all: None,
	}
}

/// Makes a click on the Spotlight total `el`, or Enter or Space on it, open
/// the results of the run at `key` ([`spotlight_run`]).
fn on_spot(ui: &mut UiDocument, rc: &Rc<RefCell<State>>, el: NodeId, key: &str) {
	for kind in [EventKind::Click, EventKind::KeyDown] {
		let key = key.to_owned();
		view::on_doc(ui, rc, el, kind, move |st, ui, ev| {
			if kind == EventKind::KeyDown && !matches!(ev.key, Some(Key::Enter | Key::Space)) {
				return;
			}
			let Some(head) = st.transcript.folds.get(&key) else {
				return;
			};
			ev.stop();
			ev.prevent();
			if kind == EventKind::Click && view::click_selected(ui) {
				return;
			}
			let ids = head.steps.iter().flat_map(|s| &s.ids).cloned().collect();
			view::run_spotlight(st, ui, &key, ids, ev.mods);
		});
	}
}

/// Freezes the requested run's changes when its review opens.
pub(crate) fn review(cx: &mut Cx<'_>) -> bool {
	let Some(key) = cx.st.chrome.review_request.take() else {
		return false;
	};
	let Some(head) = cx.st.transcript.folds.get(&key) else {
		return false;
	};
	let Some(dom) = &head.dom else {
		return false;
	};
	let changes = Changes::capture(cx.doc(), head.calls(), cx.env.dir);
	let anchor = dom.counter;
	crate::work_review::open(cx, changes, anchor);
	true
}

/// Makes a click on `el`, or Enter or Space on it, show every step of the
/// run at `key` or fold them back ([`flip`]).
fn on_flip(cx: &mut Cx<'_>, el: NodeId, key: &str) {
	let id = key.to_owned();
	cx.on(el, EventKind::Click, move |st: &mut State, ui, ev| {
		ev.stop();
		if !view::click_selected(ui) {
			flip(ui, st, &id);
		}
	});
	let id = key.to_owned();
	cx.on(el, EventKind::KeyDown, move |st: &mut State, ui, ev| {
		if matches!(ev.key, Some(Key::Enter | Key::Space)) {
			ev.prevent();
			flip(ui, st, &id);
		}
	});
}

/// Registers the line targets of mounted steps, so a flip can show them
/// synchronously. A target gets its contents when the plan seats its line.
fn mount_lines(cx: &mut Cx<'_>, key: &str, region: NodeId) {
	let missing = |cx: &Cx<'_>, head: &Head, step: &Step| {
		// A thought reading inline has no line.
		!(head.inline && matches!(step.act, Act::Thoughts))
			&& cx
				.st
				.nodes
				.get(&step.at)
				.is_some_and(|m| slot(cx.ui, m.el, region).is_some())
			&& !head.lines.contains_key(&step.ids[0])
	};
	let Some(head) = cx.st.transcript.folds.get(key) else {
		return;
	};
	let Some(first) = head.steps.iter().position(|step| missing(cx, head, step)) else {
		return;
	};
	// Line handlers need the whole context to register. Take the head out of
	// its entry while creating them instead of collecting the missing steps
	// first; the entry stays, so the runs keep the order find scans them in.
	let Some(head) = cx.st.transcript.folds.get_mut(key) else {
		return;
	};
	let mut head = std::mem::replace(head, Head::empty());
	for i in first..head.steps.len() {
		let step = &head.steps[i];
		if i == first || missing(cx, &head, step) {
			let id = step.ids[0].clone();
			let line = line(cx, key, &id, step.at.clone());
			head.lines.insert(id, line);
		}
	}
	if let Some(entry) = cx.st.transcript.folds.get_mut(key) {
		*entry = head;
	}
}

/// Mounts the line of step `step` (its first block id) of the run at `run`,
/// to sit before block `at`, with its open handlers.
fn line(cx: &mut Cx<'_>, run: &str, step: &str, at: String) -> Line {
	let el = deco(cx.ui, "sf-work-line");
	let (key, id) = (run.to_owned(), step.to_owned());
	cx.on(el, EventKind::Click, move |st: &mut State, ui, ev| {
		ev.stop();
		if view::click_selected(ui) {
			return;
		}
		if ui.closest(ev.target, ".sf-work-spot").is_some()
			&& let Some((note, act)) = st
				.transcript
				.folds
				.get(&key)
				.and_then(|h| h.steps.iter().find(|s| s.ids[0] == id))
				.and_then(|s| s.spot.as_ref()?.click.clone())
		{
			view::run_action(st, ui, &note, &act, ev);
		} else if !open_path(ui, st, &key, &id, ev) {
			toggle(ui, st, &key, &id);
		}
	});
	let (key, id) = (run.to_owned(), step.to_owned());
	cx.on(el, EventKind::KeyDown, move |st: &mut State, ui, ev| {
		if matches!(ev.key, Some(Key::Enter | Key::Space)) {
			ev.prevent();
			if open_path(ui, st, &key, &id, ev) {
				ev.stop();
			} else {
				toggle(ui, st, &key, &id);
			}
		}
	});
	Line { el, at, body: None, open: None }
}

/// If `ev` is on the path of a step's line, opens the file and returns
/// `true`. `step` is the step's first block id, in the run at `key`.
fn open_path(ui: &UiDocument, st: &mut State, key: &str, step: &str, ev: &UiEvent) -> bool {
	if ui.closest(ev.target, ".sf-work-line-path").is_none() {
		return false;
	}
	let steps = st.transcript.folds.get(key).map(|h| &h.steps);
	let step = steps.and_then(|s| s.iter().find(|s| s.ids[0] == step));
	let Some(Step { act: Act::Call(Call { href: Some(target), .. }), .. }) = step else {
		return false;
	};
	let target = target.clone();
	st.out.push(Output::Open { target, mods: ev.mods });
	st.dirty = true;
	true
}

/// Builds the row only once a mounted step has a line to show. The many
/// boxless steps under a closed head need no labels, icons or figures.
fn line_body(ui: &mut UiDocument, el: NodeId) -> LineBody {
	let row = el_in(ui, el, Tag::Div, "sf-work-row");
	let ic = el_in(ui, row, Tag::Span, "sf-work-ic");
	ui.set_attr(ic, "aria-hidden", "true");
	let text = el_in(ui, row, Tag::Span, "sf-work-text");
	let stat = Stat::mount(ui, row);
	let cmd = el_in(ui, row, Tag::Span, "sf-work-cmd");
	let cmd_text = ui.create(Tag::Span);
	ui.append(cmd, cmd_text);
	let time = el_in(ui, row, Tag::Span, "sf-work-time");
	let spot = SpotFigure::mount(ui, row);
	let chev = el_in(ui, row, Tag::Span, "sf-chev");
	ui.set_attr(chev, "aria-hidden", "true");
	chips::set_icon(ui, chev, Some(Icon::Chev));
	LineBody { ic, text, stat, cmd: cmd_text, time, spot, icon: None }
}

/// Writes `step` into its line.
fn draw(ui: &mut UiDocument, el: NodeId, line: &mut LineBody, step: &Step) {
	// A thought's label says how long it took.
	let time = match &step.act {
		Act::Call(_) => step
			.took
			.map_or_default(|ms| clock::format(ms, Format::Short)),
		Act::Event(e) => e.time.clone(),
		Act::Thoughts => String::new(),
	};
	let joined = |parts: [String; 4]| {
		parts
			.into_iter()
			.filter(|s| !s.is_empty())
			.collect::<Vec<_>>()
			.join(", ")
	};
	let text = match &step.act {
		Act::Call(c) => {
			let text = c
				.intent
				.as_deref()
				.unwrap_or(if c.intent_only { "" } else { &c.title });
			ui.set_text(line.cmd, &c.cmd);
			ui.toggle_class(el, "bare", c.intent.is_none());
			ui.toggle_class(el, "expired", c.expired);
			ui.toggle_class(line.text, "sf-fx-shimmer", matches!(&*c.status, "running" | "pending"));
			ui.set_attr(el, "data-state", c.status.clone());
			ui.remove_attr(el, "data-kind");
			let stat = c.stat.draw(ui, line.stat);
			let label = joined([
				if text.is_empty() {
					c.title.clone()
				} else {
					text.to_owned()
				},
				stat,
				c.cmd.clone(),
				c.access.map_or_default(Access::words),
			]);
			ui.set_attr(el, "aria-label", label);
			text.to_owned()
		},
		Act::Event(e) => {
			ui.set_text(line.cmd, &e.cmd);
			ui.toggle_class(el, "bare", false);
			ui.toggle_class(line.text, "sf-fx-shimmer", false);
			match e.state {
				Some(state) => ui.set_attr(el, "data-state", state),
				None => ui.remove_attr(el, "data-state"),
			}
			ui.set_attr(el, "data-kind", e.kind);
			let stat = e.stat.draw(ui, line.stat);
			ui.set_attr(
				el,
				"aria-label",
				joined([e.text.clone(), stat, e.cmd.clone(), String::new()]),
			);
			e.text.clone()
		},
		Act::Thoughts => {
			let text = thoughts::label(step.took);
			Stat::default().draw(ui, line.stat);
			ui.set_text(line.cmd, "");
			ui.toggle_class(el, "bare", false);
			ui.toggle_class(line.text, "sf-fx-shimmer", false);
			ui.remove_attr(el, "data-state");
			ui.remove_attr(el, "data-kind");
			ui.set_attr(el, "aria-label", text.clone());
			text
		},
	};
	// A path is its own button, even when the line has nothing to unfold.
	let path = matches!(&step.act, Act::Call(c) if c.href.is_some());
	ui.toggle_class(line.cmd, "sf-work-line-path", path);
	if path {
		ui.set_attr(line.cmd, "role", "button");
		ui.set_attr(line.cmd, "tabindex", "0");
	} else {
		ui.remove_attr(line.cmd, "role");
		ui.remove_attr(line.cmd, "tabindex");
	}
	// A line with nothing to open is no button.
	let opens = step.opens();
	ui.toggle_class(el, "inert", !opens);
	if opens {
		// A button is a leaf in the accessibility tree. Keep the line's
		// click and expand actions, but expose its path as a separate button.
		ui.set_attr(el, "role", if path { "group" } else { "button" });
		ui.set_attr(el, "tabindex", "0");
	} else {
		ui.remove_attr(el, "role");
		ui.remove_attr(el, "tabindex");
	}
	let icon = step.icon();
	ui.toggle_class(el, "thought", matches!(step.act, Act::Thoughts));
	ui.set_text(line.text, &text);
	ui.set_text(line.time, &time);
	if line.icon != icon {
		chips::set_icon(ui, line.ic, icon);
		line.icon = icon;
	}
	let access = match &step.act {
		Act::Call(c) => c.access,
		Act::Thoughts | Act::Event(_) => None,
	};
	match access.and_then(Access::mark) {
		Some(mark) => ui.set_attr(line.ic, "data-access", mark),
		None => ui.remove_attr(line.ic, "data-access"),
	}
	match access {
		Some(a) => ui.set_attr(line.ic, "title", a.words()),
		None => ui.remove_attr(line.ic, "title"),
	}
	let spot = step.spot.as_ref();
	line.spot.draw(ui, spot.map(|s| (s, s.figure())), false);
	match spot {
		Some(s) => ui.set_attr(line.spot.el, "title", s.title.clone()),
		None => ui.remove_attr(line.spot.el, "title"),
	}
	ui.toggle_class(line.spot.el, "sf-act", spot.is_some_and(|s| s.click.is_some()));
}

/// The user shows every step of the run at `key`, or folds them back.
fn flip(ui: &mut UiDocument, st: &mut State, key: &str) {
	let Some(head) = st.transcript.folds.get_mut(key) else {
		return;
	};
	let all = !head.all();
	head.show_all(all);
	head.moving = true;
	refold(ui, st, key);
	st.folded_at(ui, st.regions[0], all);
}

/// The user clicks the line of step `step` (its first block id) of the run
/// at `key`: it opens ([`open_step`]) when it has anything to show
/// ([`Step::opens`]), or folds back when open.
fn toggle(ui: &mut UiDocument, st: &mut State, key: &str, step: &str) {
	let Some(head) = st.transcript.folds.get_mut(key) else {
		return;
	};
	if head.opened.contains(step) {
		head.moving = true;
		fold_back(ui, st, key, step);
		st.folded_at(ui, st.regions[0], false);
		return;
	}
	let Some(found) = head.steps.iter().find(|s| s.ids[0] == step) else {
		return;
	};
	if !found.opens() {
		return;
	}
	let ids = found.ids.clone();
	head.opened.insert(step.to_owned());
	head.moving = true;
	// A stub hydrates, and a block joining the unit before it mounts, only
	// once the step's blocks unfold in the next sync.
	let unmounted = ids
		.iter()
		.any(|id| st.nodes.get(id).is_none_or(|m| m.folded_stub));
	if unmounted {
		head.pending.insert(step.to_owned());
	} else {
		let opened = open_step(ui, st, &ids);
		// With those a fold back still waits to close ([`apply`]).
		if let Some(head) = st.transcript.folds.get_mut(key) {
			head
				.opens
				.entry(step.to_owned())
				.or_default()
				.extend(opened);
		}
	}
	refold(ui, st, key);
	st.folded_at(ui, st.regions[0], true);
}

/// Opens disclosures of steps whose blocks were stubs or not mounted when
/// clicked, now that `mount_main` has mounted them.
fn open_pending(ui: &mut UiDocument, st: &mut State, key: &str) {
	let Some(pending) = st
		.transcript
		.folds
		.get_mut(key)
		.map(|head| std::mem::take(&mut head.pending))
		.filter(|pending| !pending.is_empty())
	else {
		return;
	};
	for step in pending {
		let Some(head) = st.transcript.folds.get(key) else {
			break;
		};
		if !head.opened.contains(&step) {
			continue;
		}
		let ids = head
			.steps
			.iter()
			.find(|s| s.ids[0] == step)
			.map_or_default(|s| s.ids.clone());
		let opened = open_step(ui, st, &ids);
		if let Some(head) = st.transcript.folds.get_mut(key) {
			head.opens.insert(step, opened);
		}
	}
}

/// Opens the collapsed disclosures ([`disclosure`]) of the step of blocks
/// `ids` that fold their body away. One collapsed to a preview
/// ([`kinds::previews`]) keeps it, so the step reads as it does outside the
/// run, and the preview's button opens the rest. Returns every one found
/// collapsed, for the fold back to close ([`apply`]).
fn open_step(ui: &mut UiDocument, st: &mut State, ids: &[String]) -> Vec<String> {
	let collapsed: Vec<String> = ids
		.iter()
		.filter_map(|id| disclosure(st, id))
		.filter(|id| {
			st.nodes
				.get(id)
				.and_then(kinds::collapsed)
				.unwrap_or_default()
		})
		.collect();
	for id in &collapsed {
		if !st.nodes.get(id).is_some_and(kinds::previews) {
			st.flip(ui, id);
		}
	}
	collapsed
}

/// Folds step `step` of the run at `key` back to its line; the disclosures
/// opening it opened close once its blocks have folded ([`apply`]).
fn fold_back(ui: &mut UiDocument, st: &mut State, key: &str, step: &str) {
	let Some(head) = st.transcript.folds.get_mut(key) else {
		return;
	};
	head.opened.remove(step);
	head.pending.remove(step);
	refold(ui, st, key);
}

/// The disclosure that shows block `id` of a step: the block when it
/// collapses (a tool, card or section), else a reply's first collapsing
/// child (its thought).
fn disclosure(st: &State, id: &str) -> Option<String> {
	let m = st.nodes.get(id)?;
	if kinds::collapsed(m).is_some() {
		return Some(id.to_owned());
	}
	m.kids
		.iter()
		.find(|id| st.nodes.get(*id).and_then(kinds::collapsed).is_some())
		.cloned()
}

/// Shows the run at `key` as its head says, then measures `main` again
/// (its blocks' heights changed).
fn refold(ui: &mut UiDocument, st: &mut State, key: &str) {
	st.transcript.fold_index.changed();
	if let Some(head) = st.transcript.folds.get_mut(key) {
		head.project(!head.shots.is_empty());
	}
	apply(ui, st, key, true);
	let region = st.regions[0];
	place(ui, st, key, region);
	st.refit.push(String::from("main"));
	st.dirty = true;
}

/// Shows the step holding a block of `chain` whole; true when it was hidden.
///
/// The host's find shows a match in it ([`crate::find`]), and a `reveal` the
/// node it scrolls to: `chain` is the node and its ancestors under `main`.
/// A step the head held lines up every step.
pub fn open(ui: &mut UiDocument, st: &mut State, chain: &[&str]) -> bool {
	let Some((key, i, j)) = st.transcript.folds.iter().find_map(|(key, head)| {
		head.steps.iter().enumerate().find_map(|(i, s)| {
			let j = s.ids.iter().position(|b| chain.contains(&b.as_str()))?;
			Some((key.clone(), i, j))
		})
	}) else {
		return false;
	};
	let Some(head) = st.transcript.folds.get_mut(&key) else {
		return false;
	};
	// The projection follows the steps it was drawn with; a head between
	// the two has nothing to show yet.
	let Some(&ProjectedItem { show, held, .. }) = head.projection.items.get(i) else {
		return false;
	};
	if show.blocks() && held == 0 && !head.steps[i].hides(j, &head.opened) {
		return false;
	}
	if held > 0 {
		head.show_all(true);
	}
	head.opened.insert(head.steps[i].ids[0].clone());
	refold(ui, st, &key);
	true
}

/// Marks the blocks of the run at `key` as its head shows them, and its
/// head and lines. A block that showed closes before it folds
/// ([`close_el`]), keeping its look meanwhile; one the user unfolds
/// grows in once laid out ([`settle`]). Updates virtual marks when
/// `model` is set. Both this and placement consume the same projection.
fn apply(ui: &mut UiDocument, st: &mut State, key: &str, model: bool) {
	let ms = motion_ms(ui, st);
	let zoom = st.zoom;
	let Some(head) = st.transcript.folds.get_mut(key) else {
		return;
	};
	let plan = &head.projection.items;
	let main = st.regions[0];
	let closed = &st.transcript.fold_closed;
	let arriving = &mut st.transcript.fold_arriving;
	let expanded = |all: bool| if all { "true" } else { "false" };
	let all = head.all();
	if let Some(dom) = &mut head.dom
		&& head
			.steps
			.first()
			.and_then(|step| st.nodes.get(&step.at))
			.is_some_and(|m| slot(ui, m.el, main).is_some())
	{
		if model || ui.parent(dom.el).is_none() {
			dom.more.draw(ui, &head.steps, plan, head.projection.held);
		}
		if dom.painted_all != Some(all) {
			let enter = stencil_kit::named_chord(&["enter"]);
			ui.toggle_class(dom.el, "open", all);
			ui.set_attr(dom.label, "aria-expanded", expanded(all));
			ui.set_attr(
				dom.el,
				"title",
				if all {
					tr!("fold.fold_the_work", shortcut = enter)
				} else {
					tr!("fold.show_the_work", shortcut = enter)
				},
			);
			dom.painted_all = Some(all);
		}
	}
	let mut started = false;
	// Any block of the run still closing once this pass is over.
	let mut exiting = false;
	// The user changed what the run shows.
	let hand = ms.is_some() && head.moving;
	// Steps whose disclosures their opening opened close now.
	let mut shut: Vec<&str> = Vec::new();
	// The rails whose seats change: the first steps the head holds, and the
	// rails of a step that read on from one another.
	let mut seats: Vec<(String, Seat)> = Vec::new();
	for (step, &ProjectedItem { show, held, head: first, .. }) in head.steps.iter().zip(plan) {
		let notes = step.spot.as_ref().map_or(&[][..], |s| &s.ids[..]);
		if model {
			// The block the step's decorations sit before starts a unit of
			// `main`'s items even folded ([`view::Blocks`]): the run's head
			// (its pictures and held steps with it) and a line that shows,
			// closes or will close as it showed ([`place`]). Its other
			// blocks carry none.
			let lined = show.line()
				|| head.lines.get(&step.ids[0]).is_some_and(|line| {
					ui.is_exiting(line.el)
						|| (ms.is_some() && ui.parent(line.el).is_some() && shown(ui, line.el))
				});
			let blocks = &mut st.transcript.blocks;
			for id in step.ids.iter().filter(|id| **id != step.at) {
				blocks.decorate(id, false);
			}
			blocks.decorate(&step.at, first || lined);
		}
		// A thought reading inline, also as the growing run's last step: its
		// head gives way to its steps once it ends.
		let inline = show == Show::Inline
			|| (show == Show::Now && head.inline && matches!(step.act, Act::Thoughts));
		// Its finished thoughts read on one rail: inline, or opened from its
		// line.
		let rail = inline || show == Show::Open;
		// A thought shown in part: its rails' first steps stay out of sight,
		// and a block whose every rail they cover folds with them.
		let held = if show == Show::Inline { held } else { 0 };
		let covered = step.covered(held);
		let mut closing = false;
		for (j, id) in step.ids.iter().enumerate() {
			let el = st.nodes.get(id).map(|m| m.el);
			if !model && el.is_none() {
				continue;
			}
			let folded = !show.blocks()
				|| notes.contains(id)
				|| step.covers(j, covered)
				|| step.hides(j, &head.opened);
			let (mut was, mut closes) = (false, false);
			if let Some(el) = el {
				if folded {
					was = ui.is_exiting(el);
					let showed = shown(ui, el);
					closes = close_el(ui, el, showed, ms, zoom, folds_when_closed(el, key, closed));
					started |= closes && !was;
				} else {
					stay(ui, el);
					// Folded until now, or mounted for it just now (it joined
					// the unit before it while folded).
					if hand && !shown(ui, el) && !arriving.contains(&el) {
						arriving.push(el);
					}
				}
			}
			closing |= closes;
			exiting |= closes;
			if model || was || closes {
				st.transcript
					.blocks
					.fold_block(ui, main, id, folded && !closes);
			}
			if let Some(el) = el.filter(|_| !closes) {
				ui.toggle_class(el, "sf-work", true);
				ui.toggle_class(el, "sf-folded", folded);
				ui.toggle_class(el, "sf-work-now", show == Show::Now);
				ui.toggle_class(el, "sf-work-open", show == Show::Open);
				ui.toggle_class(el, "sf-work-inline", inline);
			}
		}
		// Keep a closing thought's rail seated as it showed until the closing
		// finishes: resetting `skip` mid-close puts held steps back on screen.
		if model && !closing {
			let mut seated: Vec<Seat> = Vec::with_capacity(step.bodies.len());
			let mut left = held;
			// The last finished rail shown so far, which the next one joins.
			let mut above: Option<usize> = None;
			for body in &step.bodies {
				let skip = left.min(body.units);
				left -= skip;
				let mut seat = Seat { skip, ..Seat::default() };
				if rail && skip < body.units {
					if body.live {
						above = None;
					} else {
						if let Some(i) = above {
							seated[i].below = true;
							seat.above = true;
						}
						above = Some(seated.len());
					}
				}
				seated.push(seat);
			}
			for (body, seat) in step.bodies.iter().zip(seated) {
				if st
					.transcript
					.rail_seats
					.get(&body.md)
					.copied()
					.unwrap_or_default()
					!= seat
				{
					seats.push((body.md.clone(), seat));
				}
			}
		}
		// A reply whose opening thoughts show (opened under their line, read
		// inline, or whole as the growing run's last step) takes back the gap
		// to what sits above it, as a step shown whole in `main` does, easing
		// up as the user opens them and back down as they close.
		if step.at != step.ids[0]
			&& let Some(m) = st.nodes.get(&step.at)
		{
			let lead = show.blocks();
			let led = ui.has_class(m.el, "sf-work-lead");
			if let Some(ms) = ms.filter(|_| lead != led && (led || hand) && shown(ui, m.el)) {
				ease_top(ui, m.el, top_margin(ui, m.el, zoom), ms);
			}
			ui.toggle_class(m.el, "sf-work-lead", lead);
		}
		let open = show == Show::Open;
		if let Some(line) = head.lines.get_mut(&step.ids[0])
			&& (line.open != Some(open) || (show.line() && line.body.is_none()))
			&& (slot(ui, line.el, main).is_some()
				|| st
					.nodes
					.get(&step.at)
					.is_some_and(|m| slot(ui, m.el, main).is_some()))
		{
			if show.line() && line.body.is_none() {
				let mut body = line_body(ui, line.el);
				draw(ui, line.el, &mut body, step);
				line.body = Some(body);
			}
			ui.toggle_class(line.el, "open", open);
			ui.set_attr(line.el, "aria-expanded", expanded(open));
			line.open = Some(open);
		}
		let first = step.ids[0].as_str();
		if !closing && !head.opened.contains(first) && head.opens.contains_key(first) {
			shut.push(first);
		}
	}
	if started {
		head.moving = true;
	}
	head.closing = exiting;
	let shut: Vec<String> = shut
		.into_iter()
		.flat_map(|step| head.opens.remove(step).unwrap_or_default())
		.collect();
	for id in shut {
		if st.nodes.get(&id).and_then(kinds::collapsed) == Some(false) {
			st.flip(ui, &id);
		}
	}
	for (md, seat) in seats {
		kinds::md::seat(ui, st, &md, seat);
	}
}

/// Seats the head and lines of the run at `key` right before the first
/// blocks of their steps in `region`, or takes them out while those blocks
/// aren't mounted (virtualized away) or they don't show. Before the first
/// step's block go the head, the run's pictures, the steps the head holds
/// ([`More`]) and its line, in that order. A line or the steps the head
/// holds that go close first, where they stand ([`close_el`]); what
/// this seats as the user changed the run, or a closing began, grows in
/// once laid out ([`settle`]).
fn place(ui: &mut UiDocument, st: &mut State, key: &str, region: NodeId) {
	let ms = motion_ms(ui, st);
	let zoom = st.zoom;
	let Some(head) = st.transcript.folds.get_mut(key) else {
		return;
	};
	let closed = &st.transcript.fold_closed;
	let arriving = &mut st.transcript.fold_arriving;
	let moving = head.moving && ms.is_some();
	// The steps the units about to change mount ([`view::Blocks`]) seat in
	// the next sync: what they bring arrives then.
	head.moving &= st.transcript.blocks.regroup;
	// What closes here (a line, the steps it holds) is the run's too.
	let mut exiting = false;
	for (step, item) in head.steps.iter().zip(&head.projection.items) {
		let block = st
			.nodes
			.get(&step.at)
			.and_then(|m| Some((m.el, slot(ui, m.el, region)?)));
		let line = head.lines.get(&step.ids[0]).map(|l| l.el);
		let more_el = head.dom.as_ref().map(|dom| dom.more.el);
		// Its head and line left with it ([`unmount_gone`]).
		let Some((block, slot)) = block else {
			continue;
		};
		let lined = line.is_some_and(|line| {
			if item.show.line() {
				stay(ui, line);
				return true;
			}
			let showed = ui.parent(line) == Some(slot) && shown(ui, line);
			let closes = close_el(ui, line, showed, ms, zoom, leaves_when_closed(line, key, closed));
			exiting |= closes;
			closes
		});
		// The first step's: its head, the run's pictures, the steps it holds,
		// then its line.
		let more = item.head
			&& more_el.is_some_and(|el| {
				if item.more {
					stay(ui, el);
					true
				} else {
					let showed = ui.parent(el) == Some(slot) && shown(ui, el);
					let closes = close_el(ui, el, showed, ms, zoom, leaves_when_closed(el, key, closed));
					exiting |= closes;
					closes
				}
			});
		let mut decos = [NodeId::default(); 4];
		let mut n = 0;
		if let Some(dom) = &head.dom {
			if item.head {
				decos[n] = dom.el;
				n += 1;
			}
			if item.gallery {
				decos[n] = dom.shots.el;
				n += 1;
			}
			if more {
				decos[n] = dom.more.el;
				n += 1;
			}
		}
		if let Some(line) = line.filter(|_| lined) {
			decos[n] = line;
			n += 1;
		}
		if moving {
			let new = decos[..n]
				.iter()
				.copied()
				.filter(|&d| ui.parent(d).is_none());
			arriving.extend(new);
		}
		ui.set_projected_item_prefix(slot, block, &decos[..n]);
		// No longer in the prefix, it closes no more.
		let more = item.head.then_some(more_el).flatten();
		for el in line.into_iter().chain(more) {
			if ui.parent(el).is_none() {
				stay(ui, el);
			}
		}
	}
	head.closing |= exiting;
}

/// The element step block `el` sits in, where its decorations go before it:
/// `region`, a reply in it whose closing thoughts open a run
/// ([`Thoughts::closing`]), or a column of calls ([`packed`]), in `region` or
/// in another such column; `None` while `el` isn't mounted there.
fn slot(ui: &UiDocument, el: NodeId, region: NodeId) -> Option<NodeId> {
	let parent = ui.parent(el)?;
	std::iter::successors(Some(parent), |&at| ui.parent(at))
		.take(3)
		.any(|at| at == region)
		.then_some(parent)
}

/// The runs whose closings the engine finished, by key, for the view's next
/// tick to apply again ([`finish`]): shared with each closing's completion,
/// which runs inside the engine with no access to the view's state.
pub(crate) type Closed = Rc<RefCell<Vec<String>>>;

/// The class the stylesheet draws a fold's closing with
/// (`omp-transcript.css`): the element gives back its room (`--sf-room`, its
/// laid-out height, and `--sf-give`, the bottom margin giving back the
/// rest, both CSS px: [`room`]), fading and cut off from the bottom up
/// ([`cut`]), as what follows rises. The engine keeps it, inert, until that
/// animation has played ([`ExitTransition::class`]).
pub(crate) const CLOSING: &str = "sf-closing";

/// Starts `el` closing ([`CLOSING`]): a block of a step that folds, or a
/// line or the steps a head holds that go. `done` runs once the stylesheet
/// has played it. True while it closes: it already did, or it `showed` and
/// `ms` lets it close now; out of sight, under reduced motion or never shown
/// it goes at once (false, and `done` runs only if the engine ran it).
fn close_el(
	ui: &mut UiDocument,
	el: NodeId,
	showed: bool,
	ms: Option<f64>,
	zoom: f32,
	done: impl FnOnce(&mut stencil_ui::Document) + 'static,
) -> bool {
	if ui.is_exiting(el) {
		return true;
	}
	if ms.is_none() || !showed {
		return false;
	}
	let (height, give) = room(ui, el, zoom);
	ui.style(el)
		.var("--sf-room", Length::Px(height))
		.var("--sf-give", Length::Px(give));
	ui.exit_then(el, ExitTransition::class(CLOSING), done);
	ui.is_exiting(el)
}

/// `style` with closing `el`'s room ([`close_el`]) carried over: a props
/// pass replacing a closing block's inline style keeps what the
/// stylesheet's closing reads, so the closing neither restarts nor jumps.
pub(crate) fn keep_room(ui: &UiDocument, el: NodeId, mut style: InlineStyle) -> InlineStyle {
	let computed = &ui.node(el).style().computed;
	for name in ["--sf-room", "--sf-give"] {
		if let Some(value) = computed.var(name) {
			style = style.with_var(name, value);
		}
	}
	style
}

/// Ends `el`'s closing, if any: it shows as laid out again.
fn stay(ui: &mut UiDocument, el: NodeId) {
	if ui.cancel_exit(el) {
		ui.style(el).clear_var("--sf-room").clear_var("--sf-give");
	}
}

/// The completion of step block `el` closing in the run at `key`: it folds
/// at once, before a layout could show it whole again, and the run is
/// applied again ([`finish`]).
fn folds_when_closed(
	el: NodeId,
	key: &str,
	closed: &Closed,
) -> impl FnOnce(&mut stencil_ui::Document) + 'static {
	let (key, closed) = (key.to_owned(), Rc::clone(closed));
	move |doc| {
		doc.add_class(el, "sf-folded");
		closed.borrow_mut().push(key);
		let now = doc.now;
		doc.wake_at(now);
	}
}

/// The completion of `el`, a line or the steps a head holds, closing in the
/// run at `key`: it leaves its block's prefix, and the run is applied again
/// ([`finish`]).
fn leaves_when_closed(
	el: NodeId,
	key: &str,
	closed: &Closed,
) -> impl FnOnce(&mut stencil_ui::Document) + 'static {
	let (key, closed) = (key.to_owned(), Rc::clone(closed));
	move |doc| {
		if doc.parent(el).is_some() {
			doc.detach(el);
		}
		closed.borrow_mut().push(key);
		let now = doc.now;
		doc.wake_at(now);
	}
}

/// Applies again the runs whose closings the engine finished
/// ([`Closed`]): their blocks fold in the item model, their lines leave,
/// and the disclosures their steps' openings opened close ([`refold`]).
/// The view's tick calls it, before its refits.
pub fn finish(ui: &mut UiDocument, st: &mut State) {
	let keys = std::mem::take(&mut *st.transcript.fold_closed.borrow_mut());
	let mut done: HashSet<String> = HashSet::default();
	for key in keys {
		if st.transcript.folds.contains_key(&key) && done.insert(key.clone()) {
			refold(ui, st, &key);
		}
	}
}

/// Grows in the heads and lines seated as a closing began, now laid out
/// ([`grow`]). The view's fit calls it.
pub fn settle(ui: &mut UiDocument, st: &mut State) {
	if st.transcript.fold_arriving.is_empty() {
		return;
	}
	let ms = motion_ms(ui, st);
	let zoom = st.zoom;
	for el in std::mem::take(&mut st.transcript.fold_arriving) {
		if let Some(ms) = ms
			&& ui.contains(el)
			&& ui.node(el).layout().has_box
		{
			grow(ui, el, ms, zoom);
		}
	}
}

/// How long the fold's motion runs (ms); `None` where it plays none: under
/// reduced motion, or out of sight ([`State::out_of_sight`]).
pub(crate) fn motion_ms(ui: &UiDocument, st: &State) -> Option<f64> {
	(!ui.reduced_motion && !st.out_of_sight()).then_some(MOTION_MS)
}

/// Whether `el` showed in the last layout, no fold hiding it.
fn shown(ui: &UiDocument, el: NodeId) -> bool {
	ui.contains(el) && ui.node(el).layout().has_box && !ui.has_class(el, "sf-folded")
}

/// `el`'s top margin, in its region's CSS px (layout px are `zoom` times
/// those).
fn top_margin(ui: &UiDocument, el: NodeId, zoom: f32) -> f32 {
	let width = ui
		.parent(el)
		.map_or(0.0, |p| ui.node(p).layout().width / zoom);
	ui.node(el).style().computed.px(Property::MarginTop, width)
}

/// The room `el` takes in its column, which it gives back as it goes (CSS
/// px, [`top_margin`]): its `height` as laid out, and the bottom margin
/// that, that height gone, gives back the rest (the gap before it, its top
/// margin, paddings and borders).
fn room(ui: &UiDocument, el: NodeId, zoom: f32) -> (f32, f32) {
	let gap = ui
		.parent(el)
		.map_or(0.0, |p| ui.node(p).style().computed.px(Property::RowGap, 0.0));
	let node = ui.node(el);
	let (l, style) = (node.layout(), &node.style().computed);
	let frame = (l.padding.top + l.padding.bottom + l.border.top + l.border.bottom) / zoom;
	let height = l.height / zoom
		- if style.keyword(Property::BoxSizing) == Some(Keyword::BorderBox) {
			0.0
		} else {
			frame
		};
	(height, -(gap + top_margin(ui, el, zoom) + frame))
}

/// What a closing or growing `el` shows: its box, and what spills past its
/// sides and top (a ring, a shadow); what overflows its shrunken bottom is
/// cut.
pub(crate) fn cut() -> Value {
	inset(-40.0, -40.0, 0.0, -40.0, 0.0)
}

/// Has `el`, seated as a closing began and now laid out, take its [`room`]
/// over `ms`: it grows from nothing where it stands, fading in and revealed
/// from the top, while what follows it moves down from where it showed.
fn grow(ui: &mut UiDocument, el: NodeId, ms: f64, zoom: f32) {
	let (height, bottom) = room(ui, el, zoom);
	ui.animate(
		el,
		vec![
			Keyframe::new()
				.set(Property::Height, 0.0_f32)
				.set(Property::MinHeight, 0.0_f32)
				.set(Property::MarginBottom, bottom)
				.set(Property::ClipPath, cut())
				.set(Property::Opacity, 0.0_f32),
			Keyframe::new()
				.set(Property::Height, height)
				.set(Property::MinHeight, 0.0_f32)
				.set(Property::ClipPath, cut()),
		],
		timing(ms, OUT, Fill::None),
	);
}

/// Eases `el`'s top margin from `from` (CSS px, as it showed) to what its
/// marks give it now, over `ms`.
fn ease_top(ui: &mut UiDocument, el: NodeId, from: f32, ms: f64) {
	ui.animate(
		el,
		vec![Keyframe::new().set(Property::MarginTop, from), Keyframe::new()],
		timing(ms, OUT, Fill::None),
	);
}

/// Projects only the document suffix invalidated since the previous scan.
/// Rail lengths and call stats are memoized inputs, not measurements: this
/// produces the same model whether no window has mounted or every step has one.
fn project_suffix(
	doc: &Document,
	main: &Node,
	kept: usize,
	resume: Resume,
	archived: bool,
	mut lens: Option<&mut HashMap<String, Derived<usize>>>,
	stats: &mut Stats,
) -> (Vec<Run>, usize) {
	stats.prune(doc);
	let (mut suffix, waiting) = runs(doc, main, kept, resume, archived, stats);
	for step in suffix.iter_mut().flat_map(|run| &mut run.steps) {
		if matches!(step.act, Act::Thoughts) {
			let lens = if step.live { None } else { lens.as_deref_mut() };
			step.bodies = bodies(doc, &step.ids, lens);
		}
	}
	(suffix, waiting)
}

/// Scans `main`'s suffix and returns its runs and the first run waiting at
/// EOF, indexed with the `kept` runs before `state.next`.
fn runs(
	doc: &Document,
	main: &Node,
	kept: usize,
	mut state: Resume,
	archived: bool,
	stats: &mut Stats,
) -> (Vec<Run>, usize) {
	let mut out: Vec<Run> = Vec::new();
	let mut cur: Vec<Step> = Vec::new();
	// The block before is a reply holding only thoughts: the next one
	// chains to it, as `crate::thoughts` draws them.
	let mut thinking = false;
	let ids = main.children();
	let mut from = state.next;
	if std::mem::take(&mut state.closing) {
		let node = ids.get(from).and_then(|id| doc.get(id));
		if let Some(t) = node.and_then(|n| Thoughts::closing(doc, n)) {
			thinking = !t.live;
			cur.push(Step::closing(t));
		}
		from += 1;
	}
	let blocks = ids
		.iter()
		.enumerate()
		.skip(from)
		.flat_map(|(i, id)| unpacked(doc, id).map(move |id| (i, id)));
	for (i, id) in blocks {
		let node = doc.get(id);
		// A toast shows over the transcript, not in the run.
		if node.is_some_and(|n| n.kind() == Kind::Toast) {
			continue;
		}
		let work = node.and_then(|n| work(doc, n, stats));
		let finished = node.is_some_and(|n| answer(doc, n) && !streams(doc, n));
		// Thoughts and events are not the agent going on: a turn interrupted
		// while thinking leaves the run before it open.
		if finished || (matches!(work, Some(Work::Call(..))) && !state.unfinished) {
			for run in &mut out[state.waiting.saturating_sub(kept)..] {
				run.header.done = true;
			}
			state.waiting = kept + out.len();
		}
		match node {
			Some(n) if part::chat(n) == Some(Chat::Prompt) => state.unfinished = false,
			Some(n) if work.is_none() && part::reply_shaped(n) && !carried(doc, n) => {
				state.unfinished = !finished;
			},
			_ => {},
		}
		let ran = out.len();
		// A streaming thought joins no chain until it ends, as in
		// `crate::thoughts`.
		let after_thought =
			std::mem::replace(&mut thinking, matches!(work, Some(Work::Thoughts(..))));
		let chains = after_thought && matches!(work, Some(Work::Thoughts(_, false)));
		let worked = work.is_some();
		match work {
			Some(Work::Thoughts(took, _)) if chains => {
				if let Some(step) = cur.last_mut() {
					step.ids.push((**id).to_owned());
					step.took = sum(step.took, took);
				}
			},
			Some(Work::Thoughts(took, live)) => {
				cur.push(Step { live, ..Step::new(id, took, Act::Thoughts) });
			},
			Some(Work::Call(call, took)) => match cur.last_mut() {
				Some(step) if step.launched(&call) => step.take_wait(id, took),
				_ => cur.push(Step::new(id, took, Act::Call(call))),
			},
			Some(Work::Event(event)) => cur.push(Step::new(id, None, Act::Event(event))),
			None => match (cur.last_mut(), node) {
				(Some(step), Some(node)) if carried(doc, node) => {
					step.ids.push((**id).to_owned());
					step.runs |= spotlight_note(node) && run_act(node).is_some();
					if let Some(note) = Spot::of(node) {
						match &mut step.spot {
							Some(spot) => spot.join(note),
							None => step.spot = Some(note),
						}
					}
				},
				(Some(step), Some(node)) => {
					// The reply ending the run: the thoughts opening it are its
					// last step, or join the thought before them.
					if let Some(t) = Thoughts::opening(doc, node) {
						if after_thought && !t.live {
							step.took = sum(step.took, t.took);
							step.ids.extend(t.ids);
						} else {
							cur.push(Step::opening(t, id));
						}
					}
					close(doc, &mut out, &mut cur, finished, Some(node), archived);
				},
				// An answer opening with thoughts, no work before it in the
				// turn: they are its run's one step, folding once it ends.
				(None, Some(node)) if answer(doc, node) => {
					if let Some(t) = Thoughts::opening(doc, node) {
						cur.push(Step::opening(t, id));
					}
					close(doc, &mut out, &mut cur, finished, Some(node), archived);
				},
				(_, node) => close(doc, &mut out, &mut cur, false, node, archived),
			},
		}
		// The thoughts closing an answer open the next run.
		let closing = node
			.filter(|_| !worked)
			.and_then(|n| Thoughts::closing(doc, n));
		let opens = closing.is_some();
		if let Some(t) = closing {
			thinking = !t.live;
			cur.push(Step::closing(t));
		}
		if let Some(run) = out.get_mut(ran) {
			// Waiting is a suffix: a run can close done only on a block
			// that has just cleared every older run's waiting.
			if run.header.done {
				state.waiting = kept + ran + 1;
			}
			state.next = i + 1;
			// A block whose closing thoughts open the next run is read again
			// from them.
			run.resume = Some(if opens {
				Resume { next: i, closing: true, ..state }
			} else {
				state
			});
		}
	}
	close(doc, &mut out, &mut cur, false, None, archived);
	(out, state.waiting)
}

/// Block `id`, or the calls in it when omp packed them ([`packed`]).
fn unpacked<'d>(doc: &'d Document, id: &'d Arc<str>) -> impl Iterator<Item = &'d Arc<str>> {
	let calls = doc.get(id).and_then(|n| packed(doc, n));
	let own = calls.is_none().then_some(id);
	own.into_iter().chain(calls.into_iter().flatten())
}

/// The calls omp packed in `node`, if it is a column of them ([`COMPACT`],
/// whose read groups are unpacked too, or [`READS`]) holding nothing but
/// calls and what they carry: each is a block of the run as if it sat in
/// `main`. No run ends in such a column, so no scan resumes inside one. A
/// hidden column is a hidden block, not its calls.
fn packed<'d>(
	doc: &'d Document,
	node: &'d Node,
) -> Option<impl Iterator<Item = &'d Arc<str>> + use<'d>> {
	let compact = node.role() == Some(COMPACT);
	if !(compact || reads(node)) || node.is_hidden() || node.children().is_empty() {
		return None;
	}
	let call =
		|n: &Node| n.kind() == Kind::Tool || n.kind() == Kind::Card && part::omp_tool(n).is_some();
	// Only a compact column holds groups; one holding what is no call stands
	// as it is, and so does the column around it.
	let group = move |n: &Node| compact && reads(n) && !n.is_hidden();
	let holds = |n: &Node| call(n) || carried(doc, n);
	doc.children(node)
		.all(|n| {
			if group(n) {
				doc.children(n).all(holds)
			} else {
				holds(n)
			}
		})
		.then(|| {
			node.children().iter().flat_map(move |id| {
				let calls = doc.get(id).filter(|n| group(n)).map(Node::children);
				calls.unwrap_or_else(|| std::slice::from_ref(id))
			})
		})
}

/// Whether `node` is the column of a read group ([`READS`]), not a read.
fn reads(node: &Node) -> bool {
	node.kind() == Kind::Col && node.role() == Some(READS)
}

/// Whether `node` answers: a reply holding more than thoughts and what its
/// reads showed, and no failure (`interrupted`, omp's abort label, a failed
/// request's card): an interrupted reply's partial text answers nothing.
fn answer(doc: &Document, node: &Node) -> bool {
	let failed = |n: &Node| {
		n.role()
			.is_some_and(|r| r.starts_with("omp.assistant.abort") || r.starts_with("omp.error"))
	};
	part::reply_shaped(node)
		&& !Props(node.props()).flag("interrupted")
		&& !carried(doc, node)
		&& !doc.children(node).any(failed)
		&& doc
			.children(node)
			.any(|k| !view::is_thought(k) && !gallery(k) && !footer(k))
}

/// Whether reply `node` is still being written: an `md` in it `stream`s or a
/// thought in it is live, but for thoughts after its words, which open the
/// next run ([`Thoughts::closing`]). An answer goes on only once it ends, so
/// one the user interrupts never folds the work before it.
fn streams(doc: &Document, node: &Node) -> bool {
	let (mut words, mut live) = (false, false);
	for kid in doc.children(node) {
		if Props(kid.props()).flag("stream") {
			return true;
		}
		if view::is_thought(kid) {
			live |= part::live(kid);
		} else if !footer(kid) {
			if live {
				return true;
			}
			words = true;
		}
	}
	live && !words
}

/// Whether `node` is omp's gallery of what a turn's reads showed.
pub(crate) fn gallery(node: &Node) -> bool {
	node.role() == Some("omp.reads")
}

/// Whether `node` is a reply holding only a reads gallery ([`gallery`]) and
/// thoughts: it rides with the run, its pictures over the head ([`Shots`]).
fn reads_only(doc: &Document, node: &Node) -> bool {
	part::reply_shaped(node)
		&& doc.children(node).any(gallery)
		&& doc
			.children(node)
			.all(|k| gallery(k) || view::is_thought(k) || footer(k))
}

/// Whether `node` is omp's turn footer (`omp.turn.usage`): the finished
/// turn's usage, hung under the turn's last reply and shown on hover. It
/// says nothing of its own, so a reply holding only it and thoughts (a turn
/// interrupted, or switched to another model, before it answered) answers
/// nothing.
pub(crate) fn footer(node: &Node) -> bool {
	node.role() == Some("omp.turn.usage")
}

impl Step {
	/// The step of work block `id` (also where its line sits).
	fn new(id: &str, took: Option<f64>, act: Act) -> Self {
		Self {
			ids: vec![id.to_owned()],
			at: id.to_owned(),
			took,
			act,
			spot: None,
			runs: false,
			live: false,
			bodies: Vec::new(),
			waits: Vec::new(),
		}
	}

	/// The step of the thoughts opening reply `at`, before its answer
	/// ([`Thoughts::opening`]).
	fn opening(t: Thoughts, at: &str) -> Self {
		Self { ids: t.ids, live: t.live, ..Self::new(at, t.took, Act::Thoughts) }
	}

	/// The step of the thoughts closing an answer, after its words
	/// ([`Thoughts::closing`]): the first of the next run, its line in the
	/// reply right before them.
	fn closing(t: Thoughts) -> Self {
		let at = t.ids[0].clone();
		Self { ids: t.ids, live: t.live, ..Self::new(&at, t.took, Act::Thoughts) }
	}

	/// What the head counts it as ([`Projection::update`]): its bodies' rail
	/// steps, at least one.
	fn units(&self) -> usize {
		self.bodies.iter().map(|b| b.units).sum::<usize>().max(1)
	}

	/// How many of its first bodies the head holds whole while it holds the
	/// first `held` steps of its rails (a thought shown in part).
	fn covered(&self, held: usize) -> usize {
		if held == 0 {
			return 0;
		}
		let mut left = held;
		self
			.bodies
			.iter()
			.take_while(|body| {
				let rest = left.checked_sub(body.units);
				left = rest.unwrap_or(0);
				rest.is_some()
			})
			.count()
	}

	/// Whether its block `block` (an index into [`Self::ids`]) folds into
	/// the head's line: the block reads rails, all among the first `covered`
	/// bodies ([`Self::covered`]). A step can have thousands of blocks, each
	/// asked about in turn, so this searches the bodies, kept in block order
	/// ([`bodies`]).
	fn covers(&self, block: usize, covered: usize) -> bool {
		let end = self.bodies.partition_point(|body| body.block <= block);
		end <= covered
			&& self.bodies[..end]
				.last()
				.is_some_and(|body| body.block == block)
	}

	/// Whether `wait` is a single-job wait on the job this step's call
	/// launched: the step's line already reads the job's name.
	fn launched(&self, wait: &Call) -> bool {
		matches!(&self.act, Act::Call(c) if wait.job.is_some() && c.intent == wait.job)
	}

	/// Takes in block `id`, a single-job wait that took `took` on the job
	/// this step's call launched ([`Self::launched`]): the step's time runs
	/// on through the wait, which shows only once the step is opened
	/// ([`Self::hides`]).
	fn take_wait(&mut self, id: &str, took: Option<f64>) {
		self.waits.push(self.ids.len());
		self.ids.push(id.to_owned());
		self.took = sum(self.took, took);
	}

	/// Whether its block `block` stays folded however the step shows: a wait
	/// it took in ([`Self::take_wait`]) until the step is in `opened`, even
	/// while it shows whole as the growing run's last step.
	fn hides(&self, block: usize, opened: &HashSet<String>) -> bool {
		self.waits.binary_search(&block).is_ok() && !opened.contains(&self.ids[0])
	}

	/// Its icon: the tool's, a brain for thoughts, an event's own.
	const fn icon(&self) -> Option<Icon> {
		match &self.act {
			Act::Thoughts => Some(Icon::Brain),
			Act::Call(c) => c.icon,
			Act::Event(e) => Some(e.icon),
		}
	}

	/// Whether it is an event, which only rides a run of the agent's work.
	const fn is_event(&self) -> bool {
		matches!(self.act, Act::Event(_))
	}

	/// Whether opening it under its line shows anything: a call without a
	/// body or a block it carries (Spotlight notes stay folded) shows only
	/// what its line already says.
	fn opens(&self) -> bool {
		let Act::Call(c) = &self.act else {
			return true;
		};
		c.body
			|| self.ids[1..]
				.iter()
				.any(|id| self.spot.as_ref().is_none_or(|s| !s.ids.contains(id)))
	}
}

/// Thought sections of a reply that are a step of their own, apart from the
/// rest of it: those opening it before its answer, or closing an answer
/// after its words.
struct Thoughts {
	/// Their ids, in order.
	ids:  Vec<String>,
	/// Their summed `took`.
	took: Option<f64>,
	/// One still streams.
	live: bool,
}

impl Thoughts {
	/// Thought sections `kids`; `None` without any.
	fn of(kids: &[&Node]) -> Option<Self> {
		if kids.is_empty() {
			return None;
		}
		Some(Self {
			ids:  kids.iter().map(|k| k.id().to_owned()).collect(),
			took: kids
				.iter()
				.map(|k| Props(k.props()).num("took"))
				.fold(None, sum),
			live: kids.iter().any(|k| part::live(k)),
		})
	}

	/// The thoughts opening reply `node` before its answer (it holds
	/// something else after them).
	fn opening(doc: &Document, node: &Node) -> Option<Self> {
		if !matches!(node.kind(), Kind::Col | Kind::Message) || part::chat(node) != Some(Chat::Reply)
		{
			return None;
		}
		let kids: Vec<&Node> = doc.children(node).collect();
		let n = kids.iter().take_while(|k| view::is_thought(k)).count();
		if n == kids.len() {
			return None;
		}
		Self::of(&kids[..n])
	}

	/// The thoughts closing answer `node` after its words, nothing but the
	/// turn's footer after them: a model thinking on after a word to the user
	/// (a commentary), before the work it goes on with.
	fn closing(doc: &Document, node: &Node) -> Option<Self> {
		if !answer(doc, node) {
			return None;
		}
		let kids: Vec<&Node> = doc.children(node).filter(|k| !footer(k)).collect();
		let words = kids.iter().rposition(|k| !view::is_thought(k))?;
		Self::of(&kids[words + 1..])
	}
}

/// `a` plus `b`, either when the other is missing.
fn sum(a: Option<f64>, b: Option<f64>) -> Option<f64> {
	match (a, b) {
		(Some(a), Some(b)) => Some(a + b),
		(a, b) => a.or(b),
	}
}

/// The tokens a Spotlight note's words say it saved: their last figure
/// ("saved 1.2K toks" → 1200, "12,345" → 12345), negative for an extra cost
/// ("reshaped, +340 toks" → −340); `None` without a figure.
fn saved(words: &str) -> Option<f64> {
	let word = words
		.split_whitespace()
		.map(|w| w.trim_end_matches([',', '.', ';', ':', ')']))
		.rfind(|w| {
			w.trim_start_matches('+')
				.starts_with(|c: char| c.is_ascii_digit())
		})?;
	let (cost, digits) = match word.strip_prefix('+') {
		Some(rest) => (true, rest),
		None => (false, word),
	};
	let (digits, scale) = match digits.char_indices().last() {
		Some((i, 'k' | 'K')) => (&digits[..i], 1e3),
		Some((i, 'm' | 'M')) => (&digits[..i], 1e6),
		_ => (digits, 1.0),
	};
	let n = digits.replace(',', "").parse::<f64>().ok()? * scale;
	Some(if cost { -n } else { n })
}

/// Token count `n` as the fold writes it: "374", "1.8k", "2k", "1.2m".
fn compact(n: f64) -> String {
	let (n, unit) = match n {
		n if n < 1e3 => return format!("{n:.0}"),
		n if n < 1e6 => (n / 1e3, "k"),
		n => (n / 1e6, "m"),
	};
	let s = format!("{n:.1}");
	format!("{}{unit}", s.strip_suffix(".0").unwrap_or(&s))
}

/// Whether `block` goes with the step before it, adding nothing: a note or
/// notice (chat part `note`, `notice`), omp's usage line and notices, a
/// reply holding nothing or only what the turn's reads showed, or a hidden
/// block.
fn carried(doc: &Document, block: &Node) -> bool {
	matches!(part::chat(block), Some(Chat::Note | Chat::Notice))
		|| annotation(doc, block)
		|| reads_only(doc, block)
		|| empty_reply(doc, block)
		|| block.is_hidden()
}

/// Whether `block` is a `col` omp wraps around a note on the work before
/// it: the request's usage line (`omp.usage.turn`, which the chat sheets set
/// right under the block before it) or a notice (`omp.notice.*`: the rules a
/// stream rewind applied, a todo reminder).
pub(crate) fn annotation(doc: &Document, block: &Node) -> bool {
	block.kind() == Kind::Col
		&& doc
			.children(block)
			.next()
			.and_then(Node::role)
			.is_some_and(|role| role == "omp.usage.turn" || role.starts_with("omp.notice."))
}

/// Whether `block` is a reply holding nothing but maybe the turn's usage
/// footer ([`footer`]): omp sends one for every request, a request that only
/// called tools leaves it empty between their cards, and one interrupted
/// before it wrote (a model switch mid-turn, which omp continues after) keeps
/// only the footer. It shows nothing, so it must not split the run around it.
fn empty_reply(doc: &Document, block: &Node) -> bool {
	part::chat(block) == Some(Chat::Reply) && doc.children(block).all(footer)
}

/// Ends the run in `cur`, keeping it unless it holds only events: `done`
/// when the agent went on after it, `next` the block ending it.
fn close(
	doc: &Document,
	out: &mut Vec<Run>,
	cur: &mut Vec<Step>,
	done: bool,
	next: Option<&Node>,
	archived: bool,
) {
	if cur.iter().all(Step::is_event) {
		cur.clear();
		return;
	}
	let steps = std::mem::take(cur);
	// From the first step's start (past events: the agent's work starts
	// it) to where the last ended, or to the answer's start when later
	// (the thoughts opening the answer, the run's last step then, end past
	// it).
	let stamped = || {
		let work = steps.iter().filter(|s| !s.is_event());
		let start = Props(doc.get(&work.clone().next()?.at)?.props()).num("at")?;
		let answered = next
			.filter(|n| answer(doc, n))
			.and_then(|n| Props(n.props()).num("at"));
		let end = work
			.filter_map(|s| ended(doc, s))
			.chain(answered)
			.reduce(f64::max)?;
		(end >= start).then_some(end - start)
	};
	let took = stamped().or_else(|| steps.iter().filter_map(|s| s.took).reduce(|a, b| a + b));
	// The turn cut its last call (an interrupt, a cancel): nothing works on
	// it, whether a block follows or not.
	let cut = steps
		.iter()
		.rfind(|s| !s.is_event())
		.is_some_and(|s| matches!(&s.act, Act::Call(c) if c.status == "cancelled"));
	let live = !archived
		&& !cut
		&& next.is_none_or(|n| streams(doc, n))
		&& !steps
			.iter()
			.flat_map(|s| &s.ids)
			.filter_map(|id| doc.get(id))
			.any(|n| doc.children(n).any(footer));
	let stat = steps
		.iter()
		.filter_map(|s| match &s.act {
			Act::Call(c) => Some(c.stat),
			Act::Thoughts | Act::Event(_) => None,
		})
		.fold(Stat::default(), |acc, stat| acc + stat);
	let shots = steps
		.iter()
		.flat_map(|s| &s.ids)
		.filter_map(|id| doc.get(id))
		.flat_map(|n| Shot::of(doc, n))
		.collect();
	out.push(Run { steps, header: Header { took, live, done, stat }, shots, resume: None });
}

/// When `step` ended on the program's clock: the latest of its blocks' `at`
/// plus its own `took` (a tool's, a reply's thoughts'), or for the thoughts
/// opening a reply, the reply's `at` plus theirs. `None` without stamps.
fn ended(doc: &Document, step: &Step) -> Option<f64> {
	let at = |id: &str| Props(doc.get(id)?.props()).num("at");
	if step.at != step.ids[0] {
		return Some(at(&step.at)? + step.took.unwrap_or(0.0));
	}
	step
		.ids
		.iter()
		.filter_map(|id| doc.get(id))
		.filter_map(|n| {
			let p = Props(n.props());
			let took = p.num("took").or_else(|| {
				doc.children(n)
					.filter(|k| view::is_thought(k))
					.filter_map(|k| Props(k.props()).num("took"))
					.reduce(|a, b| a + b)
			});
			Some(p.num("at")? + took.unwrap_or(0.0))
		})
		.reduce(f64::max)
}

/// What `node` is as work: a tool call (the `tool` kind, or an omp tool
/// card, [`part::omp_tool`]), a reply holding only thoughts or an event
/// ([`Event::of`]); `None` for everything else (messages, answers, notices)
/// and hidden blocks.
fn work(doc: &Document, node: &Node, stats: &mut Stats) -> Option<Work> {
	if node.is_hidden() {
		return None;
	}
	if let Some(event) = Event::of(doc, node) {
		return Some(Work::Event(event));
	}
	let p = Props(node.props());
	match node.kind() {
		Kind::Tool => Some(call(doc, node, p.str("title").or_else(|| p.str("name")), stats)),
		Kind::Card => part::omp_tool(node).map(|name| call(doc, node, Some(name), stats)),
		Kind::Col | Kind::Message if part::chat(node) == Some(Chat::Reply) => {
			// The turn's footer rides along: a thought-only reply ending a turn
			// is still thoughts.
			let mut kids = doc.children(node).filter(|k| !footer(k)).peekable();
			kids.peek()?;
			let (mut took, mut live) = (None, false);
			for kid in kids {
				if !view::is_thought(kid) {
					return None;
				}
				// Each thought's section carries its own `took`.
				took = sum(took, Props(kid.props()).num("took"));
				live |= part::live(kid);
			}
			Some(Work::Thoughts(took, live))
		},
		_ => None,
	}
}

/// Tool call `node` titled `title` (else "Tool") as work.
fn call(doc: &Document, node: &Node, title: Option<&str>, stats: &mut Stats) -> Work {
	let p = Props(node.props());
	let name = p
		.str("name")
		.or_else(|| part::omp_tool(node))
		.unwrap_or_default();
	let output_wait = kinds::tool::wait_output_only(p);
	let wait_title = output_wait.then(|| p.text("title"));
	let intent = if !output_wait {
		p.str("intent")
			.map(str::trim)
			.filter(|s| !s.is_empty())
			.map(capitalized)
	} else {
		None
	};
	let (cmd, href) = match p.str("command").filter(|c| !c.is_empty()) {
		Some(cmd) => (cmd.to_owned(), None),
		None => (
			text::plain(&p.text("target")),
			// An omp tool drawn as a `card` has no link on its target.
			if node.kind() == Kind::Tool {
				kinds::tool::target_href(node)
			} else {
				None
			},
		),
	};
	let intent_only = kinds::tool::wait_with_details(p);
	let call = Call {
		icon: icons::for_role(&format!("omp.tool.{name}")),
		title: if let Some(spans) = &wait_title {
			text::plain(spans)
		} else if intent_only {
			capitalized(name)
		} else {
			title
				.filter(|t| !t.is_empty())
				.map_or_else(|| tr!("fold.tool").into_owned(), str::to_owned)
		},
		intent_only,
		intent,
		// Its title's first span: back-to-back waits add their count after it.
		job: wait_title
			.as_ref()
			.and_then(|spans| spans.first())
			.map(|span| capitalized(span.t.trim())),
		cmd: one_line(&cmd),
		href,
		status: p.str("status").unwrap_or_default().to_owned(),
		access: p.str("access").and_then(Access::parse),
		stat: stats.of(doc, node),
		expired: p.flag("expired"),
		// omp sends the body of a call it draws as one row only once it opens.
		body: doc.children(node).next().is_some() || p.flag("collapsible") && p.flag("collapsed"),
	};
	Work::Call(call, p.num("took"))
}

/// `s` with its first letter in capitals: models write intents as fragments
/// ("check the diff"), lines read them as sentences.
fn capitalized(s: &str) -> String {
	let mut chars = s.chars();
	chars
		.next()
		.map_or_default(|c| c.to_uppercase().chain(chars).collect())
}

/// `s`'s first line, with an ellipsis when more follow.
fn one_line(s: &str) -> String {
	let mut lines = s.lines();
	let first = lines.next().unwrap_or_default().trim_end();
	if lines.next().is_some() {
		format!("{first} …")
	} else {
		first.to_owned()
	}
}

/// Creates a `div.sf-deco` with `class`, a button for the keyboard.
fn deco(ui: &mut UiDocument, class: &str) -> NodeId {
	let el = ui.create(Tag::Div);
	ui.add_class(el, "sf-deco");
	ui.add_class(el, class);
	ui.set_attr(el, "role", "button");
	ui.set_attr(el, "tabindex", "0");
	el
}

/// Creates a `tag` element with `class` under `parent`.
fn el_in(ui: &mut UiDocument, parent: NodeId, tag: Tag, class: &str) -> NodeId {
	let el = ui.create(tag);
	ui.add_class(el, class);
	ui.append(parent, el);
	el
}

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};
	use stencil_term::{Config, Document, Screen};

	use super::{Act, Body, Resume, Stat, Stats, Step, compact, project_suffix, saved};

	#[test]
	fn a_thought_shown_in_part_folds_only_the_blocks_whose_every_rail_is_held() {
		// Block 1 reads no rail, block 2 two of them, block 3 an empty one.
		let bodies = [(0, 2), (2, 1), (2, 3), (3, 0), (4, 1)];
		let step = Step {
			bodies: bodies
				.map(|(block, units)| Body { md: String::new(), block, units, live: false })
				.into(),
			..Step::new("a", None, Act::Thoughts)
		};
		let folded = |held: usize| {
			let covered = step.covered(held);
			(0..6)
				.filter(|&block| step.covers(block, covered))
				.collect::<Vec<_>>()
		};
		assert_eq!(folded(0), [0; 0], "nothing held folds nothing");
		assert_eq!(folded(1), [0; 0], "a rail held in part still shows");
		assert_eq!(folded(2), [0]);
		assert_eq!(folded(3), [0], "block 2 still shows its second rail");
		assert_eq!(folded(6), [0, 2, 3]);
		assert_eq!(folded(7), [0, 2, 3, 4]);
	}

	/// A surface's screen fed `ops` as its frame `seq`.
	fn feed(screen: &mut Screen, seq: u64, ops: &Value) {
		let frame = json!({"sf": "s1", "s": seq, "ops": ops});
		screen.feed(format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
	}

	fn doc(screen: &Screen) -> &Document {
		screen.surfaces().iter().next().expect("a surface").doc()
	}

	/// A run of one agent holding agents `a` and `b`, two edits in each, `b`'s
	/// under a section.
	fn agents() -> Screen {
		let edit = |id: &str, meta: &str| json!({"id": id, "k": "tool", "p": {"name": "edit", "meta": [meta]}});
		let mut screen = Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
		screen.feed(b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\"}\x1b\\");
		feed(
			&mut screen,
			1,
			&json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "run", "k": "tool", "p": {"name": "task"}, "c": [
					{"id": "a", "k": "tool", "p": {"name": "task"}, "c": [edit("a1", "+1 −2"), edit("a2", "+10")]},
					{"id": "b", "k": "tool", "p": {"name": "task"}, "c": [
						{"id": "b.s", "k": "section", "c": [edit("b1", "+100"), edit("b2", "−30")]},
					]},
				]},
			]}]]),
		);
		screen
	}

	#[test]
	fn remembered_stats_follow_every_edit_below_a_call() {
		let mut screen = agents();
		let mut stats = Stats::default();
		let mut run = |screen: &Screen| {
			let doc = doc(screen);
			let stat = stats.of(doc, doc.get("run").expect("the run's call"));
			(stat.added, stat.removed)
		};
		assert_eq!(run(&screen), (111, 32));
		for (seq, op, want) in [
			(2, json!(["set", "b1", {"meta": ["+200 −1"]}]), (211, 33)),
			(
				3,
				json!(["add", "a3", "a", null, {"id": "a3", "k": "tool", "p": {
				"name": "write", "target": "new.rs", "meta": ["3 lines"]}, "c": [
				{"id": "a3.c", "k": "code", "p": {"text": "x\ny\nz\n"}}]}]),
				(214, 33),
			),
			(4, json!(["set", "a3.c", {"text": "x\n"}]), (212, 33)),
			(5, json!(["set", "a3", {"status": "error"}]), (211, 33)),
			(6, json!(["del", "a1"]), (210, 31)),
			(7, json!(["move", "b1", "main", null]), (10, 30)),
			(8, json!(["move", "b1", "a", null]), (210, 31)),
		] {
			feed(&mut screen, seq, &json!([op]));
			assert_eq!(run(&screen), want, "after {op}");
		}
	}

	#[test]
	fn an_edit_counts_only_the_calls_holding_it_again() {
		let mut screen = agents();
		let mut stats = Stats::default();
		stats.of(doc(&screen), doc(&screen).get("run").expect("the run's call"));
		feed(&mut screen, 2, &json!([["set", "b1", {"meta": ["+200"]}]]));
		let doc = doc(&screen);
		// Figures no reading of the calls gives: they show in the run's total
		// only where it took what was remembered.
		for (id, added) in [("a", 5000), ("b2", 70_000)] {
			let epoch = doc.subtree_epoch(doc.get(id).expect("unchanged call"));
			let known = stats.0.get_mut(id).expect("remembered");
			assert!(known.get(epoch).is_some(), "an edit elsewhere leaves {id} known");
			known.set(epoch, Stat { added, removed: 0 });
		}
		let stat = stats.of(doc, doc.get("run").expect("the run's call"));
		assert_eq!((stat.added, stat.removed), (75_200, 0));
	}

	#[test]
	fn stats_of_calls_gone_from_the_document_are_forgotten() {
		let mut screen = agents();
		let mut stats = Stats::default();
		stats.of(doc(&screen), doc(&screen).get("run").expect("the run's call"));
		assert_eq!(stats.0.len(), 7);
		feed(&mut screen, 2, &json!([["del", "a"], ["del", "b2"]]));
		stats.prune(doc(&screen));
		assert_eq!(stats.0.len(), 3, "the run, b and b1 are left");
	}

	#[test]
	fn stats_of_cards_that_stop_being_calls_are_forgotten() {
		let mut screen = Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
		screen.feed(b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\"}\x1b\\");
		let ids = ["a", "b", "c", "d"];
		let cards = ids.map(|id| json!({"id": id, "k": "col", "p": {"role": "omp.tool.edit"}}));
		let main = json!({"id": "main", "k": "col", "c": cards});
		feed(&mut screen, 1, &json!([["add", "main", "s1", null, main]]));
		let mut stats = Stats::default();
		stats.of(doc(&screen), doc(&screen).get("main").expect("main"));
		assert_eq!(stats.0.len(), 4);
		feed(
			&mut screen,
			2,
			&json!(
				ids[1..]
					.iter()
					.map(|id| json!(["set", id, {"role": null}]))
					.collect::<Vec<_>>()
			),
		);
		stats.prune(doc(&screen));
		assert_eq!(stats.0.len(), 1, "the card still a call is left");
	}

	#[test]
	fn folded_thoughts_do_not_parse_hidden_rail_steps() {
		let mut screen = Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
		screen.feed(b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\"}\x1b\\");
		let text = "Checking the inputs.\nThe inputs are ready.\n\nReading the output.\nThe output \
		            matches.\n\n"
			.repeat(6_000);
		let main = json!({"id": "main", "k": "col", "c": [
			{"id": "reply", "k": "col", "p": {"role": "omp.assistant"}, "c": [
				{"id": "thought", "k": "section", "p": {"role": "omp.thinking"}, "c": [
					{"id": "md", "k": "md", "p": {"text": text}}
				]}
			]}
		]});
		feed(&mut screen, 1, &json!([["add", "main", "s1", null, main]]));
		let mut lens = Default::default();
		for (seq, live, inline, units, count) in [
			(2, false, false, 1, None),
			(3, true, true, 1, None),
			(4, false, true, 12_000, Some(12_000)),
		] {
			feed(&mut screen, seq, &json!([["set", "thought", {"live": live}]]));
			let doc = doc(&screen);
			let main = doc.get("main").expect("main");
			let (runs, _) = project_suffix(
				doc,
				main,
				0,
				Resume::default(),
				false,
				inline.then_some(&mut lens),
				&mut Stats::default(),
			);
			assert_eq!(runs[0].steps[0].units(), units, "live: {live}, inline: {inline}");
			let epoch = doc.node_epoch(doc.get("md").expect("thought body"));
			assert_eq!(lens.get("md").and_then(|v| v.get(epoch)).copied(), count);
		}
	}

	#[test]
	fn saved_reads_the_last_figure_of_a_spotlight_note_and_a_cost_as_negative() {
		assert_eq!(saved("spotlight: saved 1.2K toks"), Some(1200.0));
		assert_eq!(saved("spotlight: reshaped, +340 toks"), Some(-340.0));
		assert_eq!(saved("spotlight: held out · would save 12,345 toks."), Some(12_345.0));
		assert_eq!(saved("spotlight: passthrough"), None);
	}

	#[test]
	fn compact_writes_counts_with_one_decimal_past_a_thousand() {
		assert_eq!(compact(374.0), "374");
		assert_eq!(compact(374.0 + 1800.0), "2.2k");
		assert_eq!(compact(2000.0), "2k");
		assert_eq!(compact(1_250_000.0), "1.2m");
	}
}
