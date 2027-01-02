//! The surface header, the find bar and the floating bar for picked lines.

use std::path::Path;

use stencil_code::find::FindOption;
use stencil_git::{
	Encoding,
	model::{Scope, Whitespace},
	ops::Op,
	repo::{Open, OpenMode, PendingKind, RowAction},
};
use stencil_i18n::tr;
use stencil_kit::{MenuItem, Segmented, SegmentedAction};
use stencil_ui::{Document, Event, Key, NodeId, ui};
use tern_icons::Icon;

use super::{
	super::patch_view::{self, Zeros},
	nodes, open,
};
use crate::view::{
	Tern, diff,
	git::{
		self, Origin,
		dialog::{self, AfterUnsaved},
		editor, fmt, menus,
	},
};

#[derive(Clone, Copy)]
enum HeadAction {
	SetMode(OpenMode),
	ToggleScope(bool),
	ToggleWrap,
	ToggleRendered,
	ToggleContext,
	ToggleBlame,
	ToggleSyntaxHighlight,
	CycleWs,
	SetLayout(bool, bool),
	SetImageSplit(bool),
	EncodingMenu(NodeId),
	Hunk(isize),
	OpenSearch,
	StartEdit,
	SaveInline,
	StageFile,
	ExternalEditor,
	ExternalDiff,
	CloseFile,
	Apply(RowAction),
	DiscardRows,
	Comment,
	CommentFile,
	CopyPicked,
	ClearRows,
}

pub(super) fn install(doc: &mut Document, root: NodeId, id: u64) {
	doc.on_action::<HeadAction>(root, move |doc, &action| {
		crate::view::defer(doc, move |app| match action {
			HeadAction::SetMode(mode) => set_mode(app, id, mode),
			HeadAction::ToggleScope(staged) => {
				toggle_scope(
					app,
					id,
					if staged {
						Scope::Staged
					} else {
						Scope::Unstaged
					},
				);
			},
			HeadAction::ToggleWrap => diff::toggle_wrap(app),
			HeadAction::ToggleRendered => super::rendered::toggle(app, id),
			HeadAction::ToggleContext => super::toggle_all_context(app, id),
			HeadAction::ToggleBlame => toggle_blame(app, id),
			HeadAction::ToggleSyntaxHighlight => diff::toggle_syntax_highlight(app),
			HeadAction::CycleWs => cycle_whitespace(app, id),
			HeadAction::SetLayout(split, full) => diff::set_layout_mode(app, split, full),
			HeadAction::SetImageSplit(split) => set_image_split(app, id, split),
			HeadAction::EncodingMenu(anchor) => encoding_menu(app, id, anchor),
			HeadAction::Hunk(delta) => hunk(app, id, delta),
			HeadAction::OpenSearch => super::open_search(app, id),
			HeadAction::StartEdit => editor::start_inline(app, id),
			HeadAction::SaveInline => editor::save(app, id, false),
			HeadAction::StageFile | HeadAction::ExternalEditor | HeadAction::ExternalDiff => {
				let (Some(origin), Some(o)) = (Origin::block(app, id), open(app, id)) else {
					return;
				};
				let path = o.request.path.clone();
				if matches!(action, HeadAction::StageFile) {
					let op = match o.request.scope {
						Scope::Staged => Op::Unstage(vec![path]),
						Scope::Unstaged => Op::Stage(vec![path]),
						_ => return,
					};
					git::run(app, &origin, op);
					app.render();
				} else if matches!(action, HeadAction::ExternalDiff) {
					#[cfg(desktop)]
					menus::external_diff(app, &origin, &path);
				} else {
					#[cfg(desktop)]
					menus::external_editor(app, &origin, Some(&path));
				}
			},
			HeadAction::CloseFile => {
				if let Some(origin) = Origin::block(app, id)
					&& dialog::guard_unsaved(app, &origin, AfterUnsaved::CloseFile)
				{
					app.render();
					return;
				}
				git::with_repo(app, id, |repo, _| repo.close_file());
				app.render();
			},
			HeadAction::Apply(action) => apply(app, id, action),
			HeadAction::DiscardRows => {
				if let Some(origin) = Origin::block(app, id) {
					dialog::open(app, &origin, dialog::Form::DiscardRows);
				}
			},
			HeadAction::Comment => super::comment(app, id),
			HeadAction::CommentFile => super::comments::file(app, id),
			HeadAction::CopyPicked => {
				let text = super::picked_text(app, id);
				menus::copy(app, &text);
			},
			HeadAction::ClearRows => {
				git::with_repo(app, id, |repo, _| repo.clear_rows());
				app.render();
			},
		});
		true
	});
}

/// The header's two slots are mutually exclusive. Within one shell the
/// controls keep their nodes (and focus) as the current change moves.
pub fn sync(app: &mut Tern, id: u64) {
	sync_find(app, id);
	let Some(n) = nodes(app, id) else {
		return;
	};
	let showing = open(app, id).is_some();
	let phone = crate::view::phone::on(app);
	let mut slot = None;
	let head = super::child(&app.ui, n.root, "kd-head");
	ui!(patch &mut app.ui, head =>
		<header>
			if showing {
				if phone {
					<div ref={&mut slot} class="kp-dctl"/>
				} else {
					<div ref={&mut slot} class="kd-w"/>
				}
			}
		</header>
	);
	let Some(w) = slot else {
		return;
	};
	if phone {
		super::phone::sync_head(app, id, w);
		return;
	}
	let Some(origin) = Origin::block(app, id) else {
		return;
	};
	let Some(repo) = app.session.repos.get(&origin.root) else {
		return;
	};
	let Some(open) = repo.open.as_ref() else {
		return;
	};
	let req = &open.request;
	let doc = open.diff();
	let wip = matches!(req.scope, Scope::Staged | Scope::Unstaged);
	let sides = wip.then(|| {
		let file = repo.snap.working.files.iter().find(|f| f.path == req.path);
		file.map_or_default(|f| (f.staged.is_some(), f.unstaged.is_some()))
	});
	let busy = repo
		.running
		.iter()
		.any(|p| repo.pending_kind(p.ticket) == Some(PendingKind::Worktree));
	let file_mode = open.mode == OpenMode::File;
	// A Markdown diff offers Rendered Markdown; shown, its changes are the
	// marked blocks, and whitespace and wrapping do not apply.
	let markdown = super::rendered::offered(app, id);
	let md_on = markdown && super::rendered::on(app);
	let rendered = super::rendered::position(app, id);
	let hunks = if file_mode {
		editor::change_position(app, id).unwrap_or((0, 0))
	} else if let Some(position) = rendered {
		position
	} else {
		(open.hunk, doc.map_or_default(|d| d.hunks.len()))
	};
	let counted = file_mode || rendered.is_some();
	let from = req.old_path.as_deref().filter(|o| *o != req.path);
	let stats = doc.filter(|d| !d.binary).map(|d| (d.adds, d.dels));
	let split = diff::splits(app);
	let full_ctx = diff::full_context(app);
	let hl_on = diff::syntax_highlight(app);
	let ws = repo.whitespace;
	let wrap = diff::wraps(app);
	let encoding = repo.encoding_for(&req.path);
	let kind = doc
		.and_then(|d| d.assets.as_deref())
		.map(|a| super::media::change_kind(a, &req.path));
	// A picture changed on both sides: the layout pair picks the
	// before/after slider or side by side instead.
	let pictures = doc
		.and_then(|d| d.assets.as_deref())
		.is_some_and(|a| super::media::pictures(a, &req.path));
	let image_split = app.session.settings.git.diff_image_split;
	let inline_editing = editor::is_editing(app, id);
	let inline_dirty = editor::is_dirty(app, id);
	let can_edit = open.home == Scope::Unstaged
		&& open.mode != OpenMode::History
		&& !open.file.as_ref().is_some_and(|f| f.binary)
		&& editor::can_edit(app, &Origin::repo(repo.location()), &req.path);
	let review = git::review::is(app, id);
	let comment_file = review && open.mode == OpenMode::Diff;
	let (dir, name) = fmt::split_path(&req.path);
	let icon = Icon::from(stencil_icons::Icon::for_path(Path::new(name)));
	let stat_parts = match (kind.as_deref(), stats) {
		(None, Some((a, d))) => Some(patch_view::diffstat_parts(
			stencil_diff::patch::Diffstat {
				added:   usize::try_from(a).expect("diffstat count fits usize"),
				removed: usize::try_from(d).expect("diffstat count fits usize"),
			},
			Zeros::Show,
		)),
		_ => None,
	};
	let stat_none = kind.is_none() && stats.is_none();

	let selected_mode = match open.mode {
		OpenMode::Diff => "Diff",
		OpenMode::File => "File",
		OpenMode::History => "History",
	};
	let mode_props = Segmented::default()
		.option("Diff", tr!("git.diff_head.diff"))
		.option("File", tr!("git.diff_head.file"))
		.option("History", tr!("git.diff_head.history"))
		.value(selected_mode);

	let sides = sides.filter(|_| !review).map(|(staged, unstaged)| {
		let on_staged = req.scope == Scope::Staged;
		let other = if on_staged { unstaged } else { staged };
		let props = Segmented::default()
			.option("unstaged", tr!("git.diff_head.unstaged"))
			.option("staged", tr!("git.diff_head.staged"))
			.value(if on_staged { "staged" } else { "unstaged" });
		(props, other)
	});
	let mut sides_node = None;
	let side_title = sides.as_ref().map(|(_, other)| {
		if *other {
			tr!("git.diff_head.switch_between_the_staged_and_unstaged")
		} else {
			tr!("git.diff_head.this_file_has_no_change_on")
		}
	});
	let (cur, n) = hunks;
	let hunk_label = counter(cur, n, counted);
	let find_label = if file_mode {
		tr!("git.diff_head.find_in_file")
	} else {
		tr!("git.diff_head.find_in_diff")
	};
	let ws_title = tr!("git.diff_head.whitespace_value_b", value = ws.label());
	let formatting = ws == Whitespace::IgnoreFormatting;
	// The full-file layout's button says it for every file.
	let unfolded = super::unfolded(app, id).filter(|_| split || !full_ctx);
	let context_label = tr!("git.palette.toggle_all_unchanged_lines");
	let here_ext = cfg!(desktop) && menus::here(&origin);
	let blame_offered = kind.is_none()
		&& !md_on
		&& !doc.is_some_and(|d| d.binary)
		&& !open.file.as_ref().is_some_and(|f| f.binary)
		&& super::body::blame_fits(app, id, open);
	let blame_on = app.session.settings.git.diff_blame;

	ui!(patch &mut app.ui, w =>
		<div>
		<div class="kd-h1">
			<div class="kd-id">
				<span class="kd-fic"><i:{icon}/></span>
				<div class="kd-path" title={&req.path}>
					<span class="dir">{dir}</span><span class="nm">{name}</span>
				</div>
				if inline_dirty {
					<span class="kd-dirty" aria-hidden="true"/>
				}
				<span class="kd-from">
					if let Some(from) = from {
						<span class="kd-w">
							<span class="old" title={tr!("git.diff_head.renamed_from_from", from = from)}>{from}</span>
							<i:chev-r/>
						</span>
					}
				</span>
				<span class="kd-stat" class:none={stat_none}>
					if let Some(kind) = kind {
						<span class="kd-kind">{kind}</span>
					} else if let Some((plus, minus)) = stat_parts {
						<span class="kd-w">
							if let Some(a) = plus { <span class="a">{a}</span> }
							if let Some(d) = minus { <span class="d">{d}</span> }
						</span>
					}
				</span>
			</div>
			<span class="spacer"/>
			<div class="kd-acts">
				if comment_file {
					<button class="icon-btn kd-comment-file"
						title={tr!("git.diff_head.comment_file")}
						aria-label={tr!("git.diff_head.comment_file")}
						on:click={HeadAction::CommentFile}><i:message/></button>
				}
					if inline_editing {
						<button class="btn sm kd-save-btn" class:tint={inline_dirty}
							disabled={!inline_dirty}
							on:click={HeadAction::SaveInline}>
							<i:save/>{tr!("git.diff_head.save_changes")}
						</button>
					} else if can_edit {
						<button class="btn sm kd-edit-btn"
							on:click={HeadAction::StartEdit}>
							<i:pen/>{tr!("git.diff_head.edit_this_file")}
						</button>
					}
					if req.scope == Scope::Unstaged {
						<button class="btn sm tint kd-stage" disabled={busy}
							title={tr!("git.diff_head.stage_the_whole_file")}
							on:click={HeadAction::StageFile}>
							<i:plus/>{tr!("git.diff_head.stage_file")}
						</button>
					} else if req.scope == Scope::Staged {
						<button class="btn sm kd-stage" disabled={busy}
							title={tr!("git.diff_head.unstage_the_whole_file")}
							on:click={HeadAction::StageFile}>
							<i:minus/>{tr!("git.diff_head.unstage_file")}
						</button>
					}
					<span class="kd-w">
						if here_ext && open.mode != OpenMode::History {
							<button class="icon-btn kd-ext-diff"
								title={crate::view::git::titled(
									&tr!("git.diff_head.open_in_external_diff_tool"),
									crate::view::keymap::GitKey::ExternalDiff,
								)}
								aria-label={tr!("git.diff_head.open_in_external_diff_tool")}
								on:click={HeadAction::ExternalDiff}>
								<i:diff/>
							</button>
						}
						if here_ext {
							<button class="icon-btn" title={tr!("git.diff_head.open_in_editor")}
								aria-label={tr!("git.diff_head.open_in_editor")}
								on:click={HeadAction::ExternalEditor}>
								<i:open/>
							</button>
						}
						if !review {
							<button class="icon-btn kd-x" title={tr!("git.diff_head.close_esc")}
								aria-label={tr!("git.diff_head.close")}
								on:click={HeadAction::CloseFile}>
								<i:x/>
							</button>
						}
					</span>
			</div>
		</div>
		<div class="kd-h2">
			<div>
				<Segmented props={mode_props} class="kd-seg"
					aria-label={tr!("git.diff_head.view")}
					on:action={|doc, node, action: &SegmentedAction| {
						let SegmentedAction::Select(value) = action;
						let mode = match value.as_str() {
							"File" => OpenMode::File,
							"History" => OpenMode::History,
							_ => OpenMode::Diff,
						};
						doc.emit(node, HeadAction::SetMode(mode))
					}}/>
			</div>
			<div class="kd-tools">
				if let Some((props, other)) = sides {
					<Segmented ref={&mut sides_node} props={props} class="kd-sides" class:locked={!other}
						aria-label={tr!("git.diff_head.side")}
						aria-disabled={(!other).then_some("true")}
						on:action={move |doc, node, action: &SegmentedAction| {
							let SegmentedAction::Select(value) = action;
							if other {
								doc.emit(node, HeadAction::ToggleScope(value == "staged"));
							}
							true
						}}/>
				}
				if markdown {
					<button class="kd-chip kd-md" class:on={md_on}
						aria-pressed={if md_on { "true" } else { "false" }}
						title={tr!("git.diff_head.rendered_markdown")}
						aria-label={tr!("git.diff_head.rendered_markdown")}
						on:click={HeadAction::ToggleRendered}>
						<i:eye/>
					</button>
				}
				if blame_offered {
					<button class="kd-chip kd-blame" class:on={blame_on}
						aria-pressed={if blame_on { "true" } else { "false" }}
						title={tr!("git.diff_head.blame")}
						aria-label={tr!("git.diff_head.blame")}
						on:click={HeadAction::ToggleBlame}>
						<i:commit/>
					</button>
				}
				if file_mode {
					<button class="kd-chip" class:on={wrap}
						aria-pressed={if wrap { "true" } else { "false" }}
						title={tr!("git.diff_head.wrap_long_lines_w")}
						aria-label={tr!("git.diff_head.wrap_long_lines")}
						on:click={HeadAction::ToggleWrap}>
						<i:wrap/>
					</button>
				} else if rendered.is_none() {
					<span class="kd-w">
						<button class="kd-chip" class:on={ws != Whitespace::Exact}
							title={ws_title} aria-label={tr!("git.diff_head.cycle_whitespace_handling")}
							on:click={HeadAction::CycleWs}>
							<i:pilcrow/>
							if formatting { <b>"+"</b> }
						</button>
						<button class="kd-chip" class:on={wrap}
							aria-pressed={if wrap { "true" } else { "false" }}
							title={tr!("git.diff_head.wrap_long_lines_w")}
							aria-label={tr!("git.diff_head.wrap_long_lines")}
							on:click={HeadAction::ToggleWrap}>
							<i:wrap/>
						</button>
						if let Some(unfolded) = unfolded {
							<button class="kd-chip kd-ctx" class:on={unfolded}
								aria-pressed={if unfolded { "true" } else { "false" }}
								title={crate::view::git::titled(
									&context_label,
									crate::view::keymap::GitKey::AllContext,
								)}
								aria-label={context_label}
								on:click={HeadAction::ToggleContext}>
								<i:unfold/>
							</button>
						}
						<button class="kd-chip kd-hl" class:on={hl_on}
							aria-pressed={if hl_on { "true" } else { "false" }}
							title={tr!("git.diff_head.syntax_highlighting")}
							aria-label={tr!("git.diff_head.syntax_highlighting")}
							on:click={HeadAction::ToggleSyntaxHighlight}>
							<i:code/>
						</button>
					</span>
				}
				if open.mode != OpenMode::History {
					<button class="kd-chip kd-enc" type="button" aria-haspopup="menu"
						disabled={inline_dirty}
						title={tr!("git.diff_head.text_encoding")}
						aria-label={tr!("git.diff_head.text_encoding")}
						on:click={|doc: &mut Document, ev: &mut Event| {
							doc.emit(ev.current, HeadAction::EncodingMenu(ev.current));
						}}>
						<span>{encoding.label()}</span>
						<i:chev/>
					</button>
				}
			</div>
			<span class="spacer"/>
			<div class="kd-grp">
				if !file_mode {
					<span class="kd-w">
						if pictures {
							<button class="icon-btn kd-lay-u" class:on={!image_split}
								aria-pressed={if image_split { "false" } else { "true" }}
								title={tr!("git.diff_head.slider")}
								aria-label={tr!("git.diff_head.before_and_after_slider")}
								on:click={HeadAction::SetImageSplit(false)}>
								<i:swipe/>
							</button>
							<button class="icon-btn kd-lay-s" class:on={image_split}
								aria-pressed={if image_split { "true" } else { "false" }}
								title={tr!("git.diff_head.side_by_side")}
								aria-label={tr!("git.diff_head.split_view")}
								on:click={HeadAction::SetImageSplit(true)}>
								<i:split/>
							</button>
						} else {
							<button class="icon-btn kd-lay-u" class:on={!split && !full_ctx}
								aria-pressed={if !split && !full_ctx { "true" } else { "false" }}
								title={tr!("git.diff_head.hunk_view")}
								aria-label={tr!("git.diff_head.hunk_view")}
								on:click={HeadAction::SetLayout(false, false)}>
								<i:unified/>
							</button>
							<button class="icon-btn kd-lay-i" class:on={!split && full_ctx}
								aria-pressed={if !split && full_ctx { "true" } else { "false" }}
								title={tr!("git.diff_head.inline_full_file")}
								aria-label={tr!("git.diff_head.inline_full_file")}
								on:click={HeadAction::SetLayout(false, true)}>
								<i:align-justify/>
							</button>
							<button class="icon-btn kd-lay-s" class:on={split}
								aria-pressed={if split { "true" } else { "false" }}
								title={tr!("git.diff_head.side_by_side")}
								aria-label={tr!("git.diff_head.split_view")}
								on:click={HeadAction::SetLayout(true, false)}>
								<i:split/>
							</button>
						}
						<span class="kd-sep"/>
					</span>
				}
				<span class="kd-w">
					<button class="icon-btn" title={crate::view::git::titled(
						&tr!("git.diff_head.previous_change_rolls_into_the_previous"),
						crate::view::keymap::GitKey::PrevHunk,
					)} aria-label={tr!("git.diff_head.previous_change")}
						on:click={HeadAction::Hunk(-1)}>
						<i:chev-up/>
					</button>
					<span class="kd-hn" title={tr!("git.diff_head.current_change")}>{hunk_label}</span>
					<button class="icon-btn" title={crate::view::git::titled(
						&tr!("git.diff_head.next_change_rolls_into_the_next"),
						crate::view::keymap::GitKey::NextHunk,
					)} aria-label={tr!("git.diff_head.next_change")}
						on:click={HeadAction::Hunk(1)}>
						<i:chev/>
					</button>
				</span>
				<span class="kd-w">
					<span class="kd-sep"/>
					<button class="icon-btn"
						title={crate::view::git::titled(&find_label, crate::view::keymap::GitKey::Find)}
						aria-label={find_label}
						on:click={HeadAction::OpenSearch}>
						<i:search/>
					</button>
				</span>
			</div>
		</div>
		</div>
	);
	if let Some(node) = sides_node {
		app.ui.patch_attr(node, "title", side_title);
	}
}

/// Switches block `id`'s file between Diff / File / History (remembering
/// Diff vs File), guarding unsaved inline edits.
pub(super) fn set_mode(app: &mut Tern, id: u64, mode: OpenMode) {
	if open(app, id).is_some_and(|o| o.mode == mode) {
		return;
	}
	if let Some(origin) = Origin::block(app, id)
		&& dialog::guard_unsaved(app, &origin, AfterUnsaved::SetMode(mode))
	{
		app.render();
		return;
	}
	git::with_repo(app, id, |repo, _| repo.set_mode(mode));
	if mode != OpenMode::History {
		let file = mode == OpenMode::File;
		if app.session.settings.git.diff_file_view != file {
			app.session.settings.git.diff_file_view = file;
			app.session.save_settings();
		}
	}
	app.render();
}

/// Shows the `scope` side of block `id`'s working-tree file.
pub(super) fn toggle_scope(app: &mut Tern, id: u64, scope: Scope) {
	if open(app, id).is_some_and(|o| o.request.scope != scope) {
		if let Some(origin) = Origin::block(app, id)
			&& dialog::guard_unsaved(app, &origin, AfterUnsaved::ToggleScope)
		{
			app.render();
			return;
		}
		git::with_repo(app, id, |repo, _| repo.toggle_scope());
		app.render();
	}
}

/// Opens the per-file encoding dropdown menu under `anchor`.
fn encoding_menu(app: &mut Tern, id: u64, anchor: NodeId) {
	if !app.ui.contains(anchor) || editor::is_dirty(app, id) {
		return;
	}
	let Some((path, current)) = git::repo(app, id).and_then(|repo| {
		let path = repo.open.as_ref()?.request.path.clone();
		let current = repo.encoding_for(&path);
		Some((path, current))
	}) else {
		return;
	};
	let items: Vec<MenuItem> = Encoding::ALL
		.into_iter()
		.map(|enc| {
			let p = path.clone();
			MenuItem::new(enc.label())
				.radio(enc == current)
				.on_click(move |doc: &mut Document| {
					let p = p.clone();
					crate::view::defer(doc, move |app| {
						if editor::is_dirty(app, id) {
							return;
						}
						git::with_repo(app, id, |repo, _| repo.set_file_encoding(p, Some(enc)));
						app.render();
					});
				})
		})
		.collect();
	menus::toggle_below(app, anchor, items);
}

/// Shows pictures changed on both sides side by side (`split`) or under the
/// before/after slider (persisted), laying block `id`'s out at once.
pub(super) fn set_image_split(app: &mut Tern, id: u64, split: bool) {
	let on = &mut app.session.settings.git.diff_image_split;
	if *on != split {
		*on = split;
		app.session.save_settings();
		super::media::layout(app, id);
		app.render();
	}
}

/// A change counter's label: change `cur` of `n`. `counted` changes (a
/// rendered or whole-file view's, numbered from 1) show a dash before the
/// first; hunks are numbered from 0.
pub(super) fn counter(cur: usize, n: usize, counted: bool) -> String {
	match (n, counted) {
		(0, _) => String::from("0/0"),
		(_, true) if cur == 0 => format!("–/{n}"),
		(_, true) => format!("{cur}/{n}"),
		_ => format!("{}/{n}", cur + 1),
	}
}

/// Steps block `id` to the next or previous hunk, rolling into the
/// adjacent file at either end (a review's: of its side,
/// [`git::review::step_change`]).
pub fn hunk(app: &mut Tern, id: u64, delta: isize) {
	let from = open(app, id).map(|o| o.request.path.clone());
	step_hunk(app, id, delta);
	// Stepped back into the previous file: its rendered view lands on its
	// last change, as its rows land on their last hunk.
	if delta < 0 && open(app, id).map(|o| &o.request.path) != from.as_ref() {
		super::rendered::land_last(app, id);
	}
}

/// [`hunk`]'s step.
fn step_hunk(app: &mut Tern, id: u64, delta: isize) {
	let review = git::review::is(app, id);
	let file = open(app, id).is_some_and(|o| o.mode == OpenMode::File) && editor::shown(app, id);
	let rendered = super::rendered::shown(app, id);
	if file || rendered {
		// The whole file: its code view's changes; a rendered Markdown diff:
		// its marked changes; past either end, the adjacent file.
		let stepped = if rendered {
			super::rendered::step(app, id, delta)
		} else {
			editor::step_change(app, id, delta)
		};
		if stepped {
			return;
		}
		if review {
			git::review::step_file(app, id, delta);
			return;
		}
		if let Some(origin) = Origin::block(app, id)
			&& dialog::guard_unsaved(app, &origin, AfterUnsaved::StepFile {
				delta: delta.signum(),
				last:  delta < 0,
			}) {
			app.render();
			return;
		}
		git::with_repo(app, id, |repo, _| {
			repo.step_file(delta.signum(), delta < 0);
		});
		app.render();
		return;
	}
	if review {
		git::review::step_change(app, id, delta);
		return;
	}
	git::with_repo(app, id, |repo, _| repo.hunk_or_file(delta));
	app.render();
}

/// `]` / `[`: block `id`'s next or previous changed file (a review's: of
/// its side).
pub fn step_file(app: &mut Tern, id: u64, delta: isize) {
	if git::review::is(app, id) {
		git::review::step_file(app, id, delta);
		return;
	}
	if let Some(origin) = Origin::block(app, id)
		&& dialog::guard_unsaved(app, &origin, AfterUnsaved::StepFile { delta, last: false })
	{
		app.render();
		return;
	}
	git::with_repo(app, id, |repo, _| {
		repo.step_file(delta, false);
	});
	app.render();
}

/// Cycles exact → ignore whitespace → ignore formatting (persisted; every
/// repository follows when the settings are saved).
pub fn cycle_whitespace(app: &mut Tern, _id: u64) {
	let settings = &mut app.session.settings.git;
	settings.diff_whitespace = settings.diff_whitespace.next();
	app.session.save_settings();
	app.render();
}

/// Toggles inline git blame in the diff / file / history surface (persisted).
pub fn toggle_blame(app: &mut Tern, id: u64) {
	let on = {
		let settings = &mut app.session.settings.git;
		settings.diff_blame = !settings.diff_blame;
		settings.diff_blame
	};
	app.session.save_settings();
	if on
		&& !crate::view::phone::on(app)
		&& open(app, id).is_some_and(|o| super::body::blame_fits(app, id, o))
	{
		git::with_repo(app, id, |repo, _| repo.load_blame());
	}
	app.render();
}

// ------------------------------------------------------------------ find

/// Shows, hides and counts block `id`'s find bar.
fn sync_find(app: &mut Tern, id: u64) {
	let Some(find) = super::find(app, id) else {
		return;
	};
	let search = git::root(app, id)
		.and_then(|root| app.session.repos.get(&root))
		.and_then(|repo| repo.open.as_ref())
		.and_then(|o| o.search.as_ref());
	let ui = &mut app.ui;
	ui.toggle_class(find.root, "on", search.is_some());
	let (case, word, regex) = search.map_or((false, false, false), |s| (s.case, s.word, s.regex));
	for (node, on) in [(find.case, case), (find.word, word), (find.regex, regex)] {
		ui.set_attr(node, "aria-pressed", if on { "true" } else { "false" });
		ui.toggle_class(node, "on", on);
	}
	if let Some(search) = search {
		ui.sync_input_value(find.query, None, &search.query);
		let total = search.hits.len();
		let label = match total {
			_ if search.query.is_empty() => String::new(),
			0 => tr!("git.diff_head.no_matches").into_owned(),
			_ => format!("{}/{total}", search.cur + 1),
		};
		ui.set_text(find.count, &label);
		ui.toggle_class(find.count, "none", total == 0 && !search.query.is_empty());
	} else {
		if ui.focused() == Some(find.query) {
			ui.blur();
		}
		if !ui.input_value(find.query).is_empty() {
			ui.set_input_value(find.query, "");
		}
	}
}

/// Flips Match Case, Whole Word, or Regular Expression in block `id`'s diff
/// search bar.
pub(super) fn find_toggle(app: &mut Tern, id: u64, opt: FindOption) {
	git::with_repo(app, id, |repo, _| {
		let Some(search) = repo.open.as_ref().and_then(|o| o.search.as_ref()) else {
			return;
		};
		let (mut case, mut word, mut regex) = (search.case, search.word, search.regex);
		match opt {
			FindOption::Case => case = !case,
			FindOption::Word => word = !word,
			FindOption::Regex => regex = !regex,
			FindOption::Within => return,
		}
		repo.set_diff_search_options(case, word, regex);
	});
	app.render();
}

/// Block `id`'s find field changed.
pub(super) fn find_input(app: &mut Tern, id: u64) {
	let Some(input) = super::find(app, id).map(|n| n.query) else {
		return;
	};
	let query = app.ui.input_value(input).to_owned();
	git::with_repo(app, id, |repo, _| repo.set_diff_search(Some(&query)));
	app.render();
}

/// Arrow keys step through block `id`'s find results.
pub(super) fn find_arrow(doc: &mut Document, id: u64, ev: &mut Event) {
	let delta = match ev.key {
		Some(Key::Down) => 1,
		Some(Key::Up) => -1,
		_ => return,
	};
	ev.stop();
	ev.prevent();
	crate::view::defer(doc, move |app| find_step(app, id, delta));
}

/// Moves block `id`'s find to the next or previous hit.
pub fn find_step(app: &mut Tern, id: u64, delta: isize) {
	git::with_repo(app, id, |repo, _| repo.diff_search_step(delta));
	app.render();
}

/// Closes block `id`'s find bar.
pub fn find_close(app: &mut Tern, id: u64) {
	git::with_repo(app, id, |repo, _| repo.set_diff_search(None));
	let in_bar = super::find(app, id).is_some_and(|f| app.ui.focused_within(f.root).is_some());
	app.render();
	// Focus in the closed bar goes to the diff it searched.
	if in_bar && let Some(scroll) = nodes(app, id).map(|n| n.scroll) {
		stencil_kit::focus::focus(&mut app.ui, scroll);
	}
}

// ------------------------------------------------------------ picked bar

/// Count the same change rows as `Open::line_selection` without materializing
/// a patch-sized selection just to label a control.
pub(super) fn picked_lines(o: &Open) -> usize {
	o.doc.as_ref().map_or(0, |doc| {
		o.rows
			.iter()
			.filter_map(|&row| doc.rows.get(row))
			.filter(|row| diff::model::is_change(row.kind))
			.count()
	})
}

/// The comment composer takes the place of the desktop pick bar. On the
/// phone the same thumb bar remains mounted while a pick starts and ends.
pub fn sync_bar(app: &mut Tern, id: u64) {
	let Some(n) = nodes(app, id) else {
		return;
	};
	let phone = crate::view::phone::on(app);
	let file = open(app, id).filter(|o| o.mode == OpenMode::Diff);
	let picked = file.filter(|o| !o.rows.is_empty() && !super::comments::drafting(app, id));
	let desktop = !phone && picked.is_some();
	let thumb = phone && file.is_some();
	let mut bar = None;
	let foot = super::child(&app.ui, n.root, "kd-foot");
	ui!(patch &mut app.ui, foot =>
		<div>
			if thumb {
				<div ref={&mut bar} class="kp-thumb" role="toolbar"
					aria-label={tr!("git.diff_phone.diff_actions")}/>
			} else if desktop {
				<div ref={&mut bar} class="kd-bar"/>
			}
		</div>
	);
	let Some(bar) = bar else {
		return;
	};
	if phone {
		super::phone::sync_bar(app, id, bar);
		return;
	}
	let Some(o) = open(app, id) else {
		return;
	};
	let count = picked_lines(o);
	let staged_side = match o.request.scope {
		Scope::Staged if count > 0 => Some(true),
		Scope::Unstaged if count > 0 => Some(false),
		_ => None,
	};
	let review = git::review::is(app, id);
	let lines = tr!("git.diff_head.count_plural_one_line_other_lines", count = count);
	ui!(patch &mut app.ui, bar =>
		<div>
		<span class="kd-bar-n"><b>{count}</b>{tr!("git.diff_head.line_picked", count = count)}</span>
		<span class="kd-bar-acts">
			if let Some(staged) = staged_side {
				if staged {
					<button class="btn sm" title={tr!("git.diff_head.unstage_lines_2", lines = &lines)}
						on:click={HeadAction::Apply(RowAction::Unstage)}>
						<i:minus/>{tr!("git.diff_head.unstage_lines")}
					</button>
				} else {
					<span class="kd-w">
						<button class="btn sm tint" title={tr!("git.diff_head.stage_lines_2", lines = &lines)}
							on:click={HeadAction::Apply(RowAction::Stage)}>
							<i:plus/>{tr!("git.diff_head.stage_lines")}
						</button>
						<button class="btn sm bad" title={tr!("git.diff_head.discard_lines_from_the_working_tree", lines = &lines)}
							on:click={HeadAction::DiscardRows}>
							<i:revert/>{tr!("git.diff_head.discard")}
						</button>
					</span>
				}
			}
			if review {
				<button class="btn sm quiet" title={tr!("git.diff_head.comment_on_the_picked_lines_c")}
					on:click={HeadAction::Comment}>
					<i:message/>{tr!("git.diff_head.comment")}
				</button>
			}
			<span class="kd-w">
				<button class="btn sm quiet" title={tr!("git.diff_head.copy_the_picked_lines")}
					on:click={HeadAction::CopyPicked}>
					<i:copy/>{tr!("git.diff_head.copy")}
				</button>
				<span class="kd-sep"/>
				<button class="icon-btn" title={tr!("git.diff_head.clear_the_pick")}
					aria-label={tr!("git.diff_head.clear_the_pick")}
					on:click={HeadAction::ClearRows}>
					<i:x/>
				</button>
			</span>
		</span>
		</div>
	);
}

/// Applies `action` to block `id`'s picked rows.
fn apply(app: &mut Tern, id: u64, action: RowAction) {
	git::with_repo(app, id, |repo, notes| repo.apply_rows(action, notes));
	app.render();
}
