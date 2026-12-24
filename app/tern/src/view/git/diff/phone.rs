//! The diff surface on the phone (`html.tn-phone`): a pushed page of its
//! own over the Changes page (or a commit's files), the top bar naming the
//! file ([`super::super::phone_title`]).
//!
//! - One control row under the top bar: the working tree's Unstaged | Staged
//!   sides (the side without a change dims), the whole file or history chip
//!   while one shows, the stats, and View (the options sheet).
//! - A hunk bar pinned over the rows names the change at the top of the view
//!   with its Discard and Stage hunk (or Unstage hunk), 44 px tall, so a hunk's
//!   actions stay at hand while reading it.
//! - A floating thumb bar at the foot steps between the changes (⌃ `1/3` ⌄,
//!   rolling into the next file) beside the white Stage file (Unstage file)
//!   pill, which stages the file and opens the next unstaged one, back to the
//!   Changes page after the last. With lines picked (their −/+ chips), it
//!   becomes the pick's bar: clear, Discard…, Stage N lines.
//!
//! DOM: the row in `.kd-head` (`div.kp-dctl`), the pinned bar `.kp-hpin`
//! over `.kd-cols`, the thumb bar in `.kd-foot` (`div.kp-thumb`).

use stencil_git::{
	model::{DiffRequest, Scope},
	ops::Op,
	repo::{OpenMode, PendingKind, RowAction},
};
use stencil_i18n::tr;
use stencil_kit::{Segmented, SegmentedAction};
use stencil_ui::{Document, NodeId, ui};
use tern_icons::Icon;

use super::{body, head, open, split};
use crate::view::{
	Tern,
	diff::rows,
	git::{
		self, Origin, changes, fmt,
		patch_view::{self, Zeros},
	},
	touch::{self, Haptic},
};

#[derive(Clone, Copy)]
enum PhoneDiffAction {
	CommentFile,
	ToggleScope(bool),
	BackToDiff,
	ViewSheet,
	Step(isize),
	StageFile,
	ClearRows,
	ConfirmRows,
	ApplyRows(RowAction),
}

pub(super) fn install(doc: &mut Document, root: NodeId, id: u64) {
	doc.on_action::<PhoneDiffAction>(root, move |doc, &action| {
		crate::view::defer(doc, move |app| match action {
			PhoneDiffAction::CommentFile => super::comments::file(app, id),
			PhoneDiffAction::ToggleScope(staged) => {
				touch::haptic(app, Haptic::Selection);
				head::toggle_scope(
					app,
					id,
					if staged {
						Scope::Staged
					} else {
						Scope::Unstaged
					},
				);
			},
			PhoneDiffAction::BackToDiff => head::set_mode(app, id, OpenMode::Diff),
			PhoneDiffAction::ViewSheet => super::view_sheet(app, id),
			PhoneDiffAction::Step(delta) => step(app, id, delta),
			PhoneDiffAction::StageFile => stage_file(app, id),
			PhoneDiffAction::ClearRows => {
				git::with_repo(app, id, |repo, _| repo.clear_rows());
				touch::haptic(app, Haptic::Selection);
				app.render();
			},
			PhoneDiffAction::ConfirmRows => changes::confirm_rows(app, id),
			PhoneDiffAction::ApplyRows(action) => {
				git::with_repo(app, id, |repo, notes| repo.apply_rows(action, notes));
				touch::haptic(app, Haptic::Light);
				app.render();
			},
		});
		true
	});
}

/// The working-tree side block `id`'s open file shows (`Some(staged)`).
fn side(app: &Tern, id: u64) -> Option<bool> {
	match open(app, id)?.request.scope {
		Scope::Staged => Some(true),
		Scope::Unstaged => Some(false),
		_ => None,
	}
}

/// Patches block `id`'s control row.
pub(super) fn sync_head(app: &mut Tern, id: u64, ctl: NodeId) {
	let Some(repo) = git::repo(app, id) else {
		return;
	};
	let Some(open) = repo.open.as_ref() else {
		return;
	};
	let req = &open.request;
	let doc = open.diff();
	let sides = side(app, id).map(|on_staged| {
		let other = repo.snap.working.files.iter().any(|f| {
			f.path == req.path
				&& if on_staged {
					f.unstaged.is_some()
				} else {
					f.staged.is_some()
				}
		});
		let props = Segmented::default()
			.option("unstaged", tr!("git.diff_phone.unstaged"))
			.option("staged", tr!("git.diff_phone.staged"))
			.value(if on_staged { "staged" } else { "unstaged" });
		(props, other)
	});
	let mode = match open.mode {
		OpenMode::Diff => None,
		OpenMode::File => Some(tr!("git.diff_phone.whole_file")),
		OpenMode::History => Some(tr!("git.diff_phone.history")),
	};
	let stat_parts = doc.filter(|d| !d.binary).map(|d| {
		patch_view::diffstat_parts(
			stencil_diff::patch::Diffstat { added: d.adds as usize, removed: d.dels as usize },
			Zeros::Show,
		)
	});
	let mut sides_node = None;
	let locked = sides.as_ref().is_some_and(|(_, other)| !other);
	let comment_file = git::review::is(app, id) && open.mode == OpenMode::Diff;
	ui!(patch &mut app.ui, ctl =>
		<div>
		<div class="kp-sides">
			if let Some((props, other)) = sides {
				<Segmented ref={&mut sides_node} props={props} class="kd-sides" class:locked={!other}
					aria-label={tr!("git.diff_phone.side")}
					aria-disabled={(!other).then_some("true")}
					on:action={move |doc, node, act: &SegmentedAction| {
						let SegmentedAction::Select(value) = act;
						if other {
							doc.emit(node, PhoneDiffAction::ToggleScope(value == "staged"));
						}
						true
					}}/>
			}
			if let Some(mode) = mode {
				<button class="kp-mode tp-press tp-btn"
					title={tr!("git.diff_phone.back_to_the_diff")}
					aria-label={tr!("git.diff_phone.mode_back_to_the_diff", mode = &mode)}
					on:click={PhoneDiffAction::BackToDiff}>
					{mode}<i:x/>
				</button>
			}
		</div>
		<span class="spacer"/>
		<span class="kp-dstat">
			if let Some((plus, minus)) = stat_parts
				&& (plus.is_some() || minus.is_some())
			{
				<span class="kd-w">
					if let Some(a) = plus { <span class="a">{a}</span> }
					if let Some(d) = minus { <span class="d">{d}</span> }
				</span>
			}
		</span>
		if comment_file {
			<button class="kp-vbtn tp-press tp-btn kd-comment-file"
				aria-label={tr!("git.diff_head.comment_file")}
				on:click={PhoneDiffAction::CommentFile}><i:message/></button>
		}
		<button class="kp-vbtn tp-press tp-btn"
			title={tr!("git.diff_phone.view_options")}
			aria-label={tr!("git.diff_phone.view_options")}
			on:click={PhoneDiffAction::ViewSheet}><i:sliders/></button>
		</div>
	);
	if let Some(node) = sides_node {
		app.ui.patch_attr(
			node,
			"title",
			locked.then(|| tr!("git.diff_phone.this_file_has_no_change_on")),
		);
	}
}

/// A pick replaces the stepper *inside* the same toolbar. Only that
/// transition plays the morph, not cursor or busy-state changes.
pub(super) fn sync_bar(app: &mut Tern, id: u64, bar: NodeId) {
	let Some(o) = open(app, id) else {
		return;
	};
	let side = side(app, id);
	let pick = side.filter(|_| !o.rows.is_empty());
	let selection = pick.map(|staged| {
		let lines = head::picked_lines(o);
		let count = tr!("git.diff_phone.count_plural_one_line_other_lines", count = lines);
		let (verb, action) = if staged {
			(tr!("git.diff_phone.unstage"), RowAction::Unstage)
		} else {
			(tr!("git.diff_phone.stage"), RowAction::Stage)
		};
		let primary_label = format!("{verb} {count}");
		(staged, lines, count, action, primary_label)
	});
	// A rendered Markdown diff counts its marked changes, as the header does.
	let at = match super::rendered::position(app, id) {
		Some((cur, n)) => head::counter(cur, n, true),
		None => head::counter(o.hunk, o.diff().map_or(0, |d| d.hunks.len()), false),
	};
	let busy = side.is_some()
		&& pick.is_none()
		&& git::repo(app, id).is_some_and(|r| {
			r.running
				.iter()
				.any(|p| r.pending_kind(p.ticket) == Some(PendingKind::Worktree))
		});
	let ui = &mut app.ui;
	if !ui.children(bar).is_empty()
		&& ui
			.children(bar)
			.iter()
			.any(|&node| ui.has_class(node, "kp-step"))
			== pick.is_some()
	{
		ui.add_class(bar, "morph");
		ui.after_for(bar, 300.0, move |doc| doc.remove_class(bar, "morph"));
	}
	ui!(patch ui, bar =>
		<div>
			if pick.is_none() {
				<span class="kp-step">
					<button class="kp-tb tp-press tp-btn"
						title={tr!("git.diff_phone.previous_change")}
						aria-label={tr!("git.diff_phone.previous_change")}
						on:click={PhoneDiffAction::Step(-1)}><i:chev-up/></button>
					<span class="kp-hn" title={tr!("git.diff_phone.current_change")}>{at}</span>
					<button class="kp-tb tp-press tp-btn"
						title={tr!("git.diff_phone.next_change_rolls_into_the_next")}
						aria-label={tr!("git.diff_phone.next_change")}
						on:click={PhoneDiffAction::Step(1)}><i:chev/></button>
				</span>
				<span class="spacer"/>
				if let Some(staged) = side {
					if staged {
						<button class="kp-primary tp-press tp-btn" disabled={busy}
							title={tr!("git.diff_phone.unstage_the_whole_file_and_open")}
							on:click={PhoneDiffAction::StageFile}>
							<i:minus/>{tr!("git.diff_phone.unstage_file")}
						</button>
					} else {
						<button class="kp-primary tp-press tp-btn" disabled={busy}
							title={tr!("git.diff_phone.stage_the_whole_file_and_open")}
							on:click={PhoneDiffAction::StageFile}>
							<i:plus/>{tr!("git.diff_phone.stage_file")}
						</button>
					}
				}
			} else if let Some((staged, lines, count, action, primary_label)) = selection {
				<button class="kp-tb tp-press tp-btn"
					title={tr!("git.diff_phone.clear_the_pick")}
					aria-label={tr!("git.diff_phone.clear_the_pick")}
					on:click={PhoneDiffAction::ClearRows}><i:x/></button>
				if !staged {
					<button class="kp-quiet bad tp-press tp-btn"
						title={tr!("git.diff_phone.discard_count_from_the_working_tree", count = &count)}
						on:click={PhoneDiffAction::ConfirmRows}>
						{tr!("git.diff_phone.discard")}
					</button>
				}
				<span class="spacer"/>
				<button class="kp-primary tp-press tp-btn" disabled={lines == 0}
					title={&primary_label}
					on:click={PhoneDiffAction::ApplyRows(action)}>
					{primary_label}
				</button>
			}
		</div>
	);
}

/// The thumb bar's ⌃ / ⌄: block `id`'s previous or next change, rolling
/// into the adjacent file (a light impact then, a tick otherwise).
fn step(app: &mut Tern, id: u64, delta: isize) {
	let path = open(app, id).map(|o| o.request.path.clone());
	head::hunk(app, id, delta);
	let moved = open(app, id).map(|o| o.request.path.clone()) != path;
	touch::haptic(
		app,
		if moved {
			Haptic::Light
		} else {
			Haptic::Selection
		},
	);
}

/// Stage file (Unstage file): block `id`'s open file goes to the other side
/// with an Undo toast, and the next file of the side it left opens (the
/// Changes page again after the last).
fn stage_file(app: &mut Tern, id: u64) {
	let Some(origin) = Origin::block(app, id) else {
		return;
	};
	let Some((path, scope)) =
		open(app, id).map(|o| (o.request.path.clone(), o.request.scope.clone()))
	else {
		return;
	};
	let staged = scope == Scope::Staged;
	let next = git::repo(app, id).and_then(|repo| {
		let mut side: Vec<&str> = repo
			.snap
			.working
			.files
			.iter()
			.filter(|f| {
				if staged {
					f.staged.is_some()
				} else {
					f.unstaged.is_some()
				}
			})
			.map(|f| f.path.as_str())
			.collect();
		side.sort_unstable();
		let at = side.iter().position(|p| *p == path)?;
		side
			.get(at + 1)
			.or_else(|| at.checked_sub(1).and_then(|i| side.get(i)))
			.map(|p| (*p).to_owned())
	});
	let op = if staged {
		Op::Unstage(vec![path.clone()])
	} else {
		Op::Stage(vec![path.clone()])
	};
	git::run(app, &origin, op);
	touch::haptic(app, Haptic::Light);
	git::with_repo(app, id, |repo, _| match next {
		Some(next) => repo.open_file(
			DiffRequest { path: next, old_path: None, scope, whitespace: Default::default() },
			OpenMode::Diff,
		),
		None => repo.close_file(),
	});
	let (verb, undo) = if staged {
		(tr!("git.diff_phone.unstaged"), Op::Stage(vec![path.clone()]))
	} else {
		(tr!("git.diff_phone.staged"), Op::Unstage(vec![path.clone()]))
	};
	let name = fmt::split_path(&path).1;
	crate::view::phone_sheet::undo_toast(app, &format!("{verb} {name}"), move |app: &mut Tern| {
		git::run(app, &origin, undo.clone());
		app.render();
	});
	app.render();
}

/// Shows the hunk under the top of block `id`'s rows in its pinned bar.
pub fn sync_pin(app: &mut Tern, id: u64) {
	let phone = crate::view::phone::on(app) && open(app, id).is_some();
	let side = side(app, id).filter(|_| open(app, id).is_some_and(|o| body::picks(o, true)));
	let Some((ui, diff)) = split(app, id) else {
		return;
	};
	let pin = super::child(ui, diff.n.view(ui), "kp-hpin");
	let hunk = phone.then(|| body::top_hunk(ui, diff)).flatten();
	let hidden = hunk.is_none();
	ui!(patch ui, pin =>
		<div class:none={hidden}>
		for (revision, h) in hunk.into_iter(), key = (revision, h.row) {
			<div class="kp-hbar" memo={side}>
				{|doc, parent| {
					let (range, context) = patch_view::hunk_header(&h.header);
					ui!(retain doc, parent =>
						<span class="kd-w">
							<span class="kd-hh">{range}</span>
							<span class="kd-hx">{context}</span>
						</span>
					)
				}}
				<span class="spacer"/>
				<span class="kp-hacts">
					match side {
						Some(false) => {
							<button class="kp-hb bad tp-press tp-btn"
								title={tr!("git.diff_phone.discard_this_hunk_from_the_working")}
								on:click={rows::Action::ApplyHunk { revision, header: h.row, action: RowAction::Discard }}>
								{tr!("git.diff_phone.discard_2")}
							</button>
							<button class="kp-hb tp-press tp-btn"
								title={tr!("git.diff_phone.stage_this_hunk")}
								on:click={rows::Action::ApplyHunk { revision, header: h.row, action: RowAction::Stage }}>
								{tr!("git.diff_phone.stage_hunk")}
							</button>
						},
						Some(true) => {
							<button class="kp-hb tp-press tp-btn"
								title={tr!("git.diff_phone.unstage_this_hunk")}
								on:click={rows::Action::ApplyHunk { revision, header: h.row, action: RowAction::Unstage }}>
								{tr!("git.diff_phone.unstage_hunk")}
							</button>
						},
						None => {},
					}
				</span>
			</div>
		}
		</div>
	);
}
