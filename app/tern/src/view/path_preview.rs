//! The phone's link preview: holding a path or a URL in terminal output
//! lifts it into a card over a menu, as iOS context-menu previews do.
//!
//! The background blurs and dims (.25s) and the card grows out of the
//! link's own rect on a smooth spring (.5, 0), with a medium impact. A
//! path's card names it as written (dim directories, strong leaf, a dim
//! `:line:col`) over the lines around its line, numbered and highlighted,
//! the line itself tinted. They come from the window's open document when
//! it holds the file, else from this machine's disk on a worker thread
//! (reading no further than the lines shown, at most [`SCAN_BYTES`]), else
//! through the host's file hub. A file that cannot be read (binary, gone,
//! refused) keeps the header alone; a directory shows only its header.
//!
//! The menu under it unfolds a row at a time, 30ms apart: Open at the
//! line, Insert path at prompt (typed shell-quoted at the pane's cursor,
//! the keyboard as it was), Copy path, then Show in Files and, where the
//! platform has a share sheet, Share…. A URL's card names it; its menu
//! offers Open link (where the settings send links), the other of Open in
//! Tern and Open in browser for a web link, Copy link and Share…. A tap on
//! the card opens it too.
//!
//! A tap outside, Esc or Android's Back dismisses it with a fade.
//!
//! [`hold`] opens it for a link the phone marks under a long press
//! ([`super::termlinks::held`]); [`link`] for the URL the pane menu's
//! route reports under one.

use std::path::Path;

use stencil_code::LineRange;
use stencil_highlight::Grammar;
use stencil_i18n::{Arg, tr};
use stencil_icons::Entry;
use stencil_kit::{
	AttachedPopover, Popover,
	motion::{Pin, fling::SpringParams, reveal_spring},
};
use stencil_ui::{
	Document, Event, InlineStyle, Modifiers, NodeId, Sheet, Tag, anim::Fill, css::Property as P,
	gfx::Rect, sheet, ui,
};
use tern_icons::Icon;

use super::{
	Tern, ask, browser,
	file::{self, FileRef},
	termlinks::{self, Link},
	touch::{self, Haptic},
};
use crate::{pathlink::Kind, session::hosts};

const PATH_PREVIEW: Sheet = sheet!("../../styles/path-preview.css");

/// The terminal's marks and the lifted preview live under separate hosts.
pub(super) fn attach(ui: &mut Document, root: NodeId) {
	ui.attach_component_sheets(root, "tn-path-preview", &[PATH_PREVIEW]);
}

/// The id another machine's file is fetched under for the preview (no
/// block has it; [`super::quicklook::BLOCK`] and the lightbox's sit
/// beside it).
const BLOCK: u64 = u64::MAX - 3;
/// Lines shown either side of the linked one.
const AROUND: u32 = 3;
/// Most characters of a line kept (the card clips long lines anyway).
const MAX_CHARS: usize = 240;
/// Most bytes read of a file on this machine before giving up on the line.
#[cfg(native)]
const SCAN_BYTES: u64 = 8 << 20;
/// The card's inset from the screen's sides (px).
const MARGIN: f32 = 16.0;
/// The card's header height (px), as `path-preview.css` has it.
const HEAD: f32 = 44.0;
/// A code line's height (px).
const LINE: f32 = 20.0;
/// Space above and below the code (px).
const CODE_PAD: f32 = 8.0;
/// Between the card and the menu (px).
const GAP: f32 = 12.0;
/// A menu separator's height (px).
const SEP: f32 = 8.0;
/// The highest the card goes: under the phone's top bar (px).
const TOP: f32 = 60.0;
/// Clear of the home indicator (px).
const FOOT: f32 = 12.0;
/// The card's corner radius (px).
const RADIUS: f32 = 14.0;
/// The dismissal's fade (ms), as `path-preview.css` has it.
const FADE_MS: f64 = 160.0;
/// Whether the platform has a share sheet for Share… (Android's is not
/// reached yet; Linux has none).
const SHARES: bool = cfg!(any(target_os = "ios", target_os = "macos", windows, wasm));

/// The preview's state.
#[derive(Default)]
pub struct Preview {
	/// The preview showing.
	pop: Option<Pop>,
	/// Bumped per preview: a late read for an earlier one is dropped.
	seq: u64,
}

/// A preview on screen.
struct Pop {
	/// Its number ([`Preview::seq`]).
	n:        u64,
	/// The full-screen layer (`.tpp`).
	root:     NodeId,
	/// The card's code area, while it has one.
	code:     Option<NodeId>,
	/// The card's place (viewport px): where Share… points.
	card:     Rect,
	/// Its Escape layer.
	layer:    AttachedPopover,
	/// The pane the link is in.
	pane:     u64,
	/// What it previews.
	target:   Target,
	/// The worker reading the lines on this machine.
	#[cfg(native)]
	rx:       Option<flume::Receiver<Option<Lines>>>,
	/// The lines are being fetched through the host's hub.
	fetching: bool,
}

/// What a preview shows.
#[derive(Clone, Debug)]
enum Target {
	/// A path.
	Path {
		/// Where it points.
		file:    FileRef,
		/// As written.
		written: String,
		/// Line or lines (1-based).
		line:    Option<LineRange>,
		/// Column (1-based).
		col:     Option<u32>,
		/// It names a directory.
		dir:     bool,
	},
	/// A URL.
	Url {
		/// The URL.
		url:       String,
		/// An OSC 8 hyperlink.
		hyperlink: bool,
	},
}

/// Lines of a file around the linked one.
#[derive(Debug, PartialEq, Eq)]
struct Lines {
	/// The first one's number (1-based).
	first: u32,
	/// Their text.
	text:  Vec<String>,
}

/// A menu row's action.
#[derive(Clone, Copy, Debug)]
enum Act {
	/// Open the path at its line, or the URL where links go.
	Open,
	/// Type the path at the pane's prompt.
	Insert,
	/// Copy the path or URL.
	Copy,
	/// Show the path in the Files pane.
	Reveal,
	/// The system share sheet.
	Share,
	/// Open the URL in a Tern browser block.
	OpenTern,
	/// Open the URL in the default browser.
	OpenBrowser,
}

/// Collects the lines `first..first + 2 * AROUND + 1` from a file read a
/// line at a time.
struct Picker {
	/// First line kept (1-based).
	first: u32,
	/// Lines read so far.
	n:     u32,
	/// Those kept.
	text:  Vec<String>,
}

impl Picker {
	/// Keeps the lines around `line` (1-based).
	fn new(line: u32) -> Self {
		Self { first: line.saturating_sub(AROUND).max(1), n: 0, text: Vec::new() }
	}

	/// Takes the next line's bytes: `None` when they are not text (the
	/// file is binary), else whether more lines are wanted.
	fn push(&mut self, bytes: &[u8]) -> Option<bool> {
		if bytes.contains(&0) {
			return None;
		}
		self.n += 1;
		if self.n >= self.first {
			let text = String::from_utf8_lossy(bytes);
			let text = text.trim_end_matches(['\n', '\r']);
			self.text.push(text.chars().take(MAX_CHARS).collect());
		}
		Some(self.n < self.first + 2 * AROUND)
	}

	/// The lines kept; `None` when the file ends before them.
	fn done(self) -> Option<Lines> {
		(!self.text.is_empty()).then_some(Lines { first: self.first, text: self.text })
	}
}

/// The lines around `line` in `bytes`, a file's text.
fn pick(bytes: &[u8], line: u32) -> Option<Lines> {
	let mut picker = Picker::new(line);
	for l in bytes.split_inclusive(|&b| b == b'\n') {
		if !picker.push(l)? {
			break;
		}
	}
	picker.done()
}

/// The lines around `line` in file `path` on this machine, read until
/// them (at most [`SCAN_BYTES`]).
#[cfg(native)]
fn read_local(path: &Path, line: u32) -> Option<Lines> {
	use std::io::{BufRead, Read};
	let file = std::fs::File::open(path).ok()?;
	let mut reader = std::io::BufReader::new(file.take(SCAN_BYTES));
	let mut picker = Picker::new(line);
	let mut buf = Vec::new();
	loop {
		buf.clear();
		if reader.read_until(b'\n', &mut buf).ok()? == 0 || !picker.push(&buf)? {
			break;
		}
	}
	picker.done()
}

/// Lifts the preview of the link the phone marks under viewport point
/// (`x`, `y`) of pane `id`, the press a long press; false (nothing shown)
/// off the phone or off a link.
pub fn hold(app: &mut Tern, id: u64, x: f32, y: f32) -> bool {
	if !super::phone::on(app) {
		return false;
	}
	let Some((link, at)) = termlinks::held(app, id, x, y) else {
		return false;
	};
	let target = match link {
		Link::Path { file, written, line, col } => {
			let dir = termlinks::kind(app, &file) == Some(Kind::Dir);
			Target::Path { file, written, line, col, dir }
		},
		Link::Url { url, hyperlink } => Target::Url { url, hyperlink },
		// A pane or tab has nothing to preview: the press selects the id.
		Link::Id(_) => return false,
	};
	open(app, id, target, at);
	true
}

/// Lifts the preview of `url` (`hyperlink`: an OSC 8 one).
///
/// That is the link a long
/// press at viewport point (`x`, `y`) of pane `id` reported: a `file://`
/// link or one that is a path previews its file, anything else the URL.
/// It grows from the link the phone marks there, else from the point.
pub fn link(app: &mut Tern, id: u64, url: String, hyperlink: bool, x: f32, y: f32) {
	let at = termlinks::held(app, id, x, y)
		.map_or_else(|| Rect::new(x - 24.0, y - 10.0, 48.0, 20.0), |(_, at)| at);
	let host = hosts::host_of(id);
	let path = file::file_url(&url, host, file::pane_dir(app, id))
		.map(|(path, line, col)| (path.display().to_string(), path, line, col))
		.or_else(|| {
			crate::pathlink::linked(&url)
				.zip(file::link_path(app, id, &url))
				.map(|((written, ..), (path, line, col))| (written, path, line, col))
		});
	let target = match path {
		Some((written, path, line, col)) => {
			let file = FileRef { host, path };
			let dir = termlinks::kind(app, &file) == Some(Kind::Dir);
			Target::Path { file, written, line, col, dir }
		},
		None => Target::Url { url, hyperlink },
	};
	open(app, id, target, at);
}

/// Whether a preview shows.
pub const fn is_open(app: &Tern) -> bool {
	app.links.preview.pop.is_some()
}

/// Shows `target`, linked in pane `pane` at viewport rect `from`.
fn open(app: &mut Tern, pane: u64, target: Target, from: Rect) {
	if let Some(old) = app.links.preview.pop.take() {
		drop_pop(app, old);
	}
	super::menus::close(app);
	app.links.preview.seq += 1;
	let n = app.links.preview.seq;
	let acts = acts(app, &target);
	let code = matches!(target, Target::Path { dir: false, .. });
	let (vw, vh) = (app.ui.viewport.w, app.ui.viewport.h);
	#[expect(clippy::cast_precision_loss, reason = "a handful of lines and rows")]
	let (card_h, menu_h) = {
		let lines = (2 * AROUND + 1) as f32;
		let card_h = HEAD
			+ if code {
				lines * LINE + 2.0 * CODE_PAD
			} else {
				0.0
			};
		let seps = acts.iter().filter(|a| a.2).count() as f32;
		(card_h, acts.len() as f32 * touch::ROW + seps * SEP)
	};
	#[expect(clippy::cast_possible_truncation, reason = "CSS px")]
	let bottom = vh - app.home_indicator as f32 - FOOT;
	// The header over the link, the whole on screen; from the top when it
	// cannot all fit.
	let top = (from.center().y - HEAD / 2.0)
		.min(bottom - card_h - GAP - menu_h)
		.max(TOP);
	let card = Rect::new(MARGIN, top, vw - 2.0 * MARGIN, card_h);
	let head = head(&target);
	let ui = &mut app.ui;
	let body = ui.body();
	let root = ui.create(Tag::Div);
	ui.append(body, root);
	attach(ui, root);
	let (mut stack, mut card_el) = (NodeId::default(), NodeId::default());
	let mut code_slot = None;
	ui!(patch ui, root =>
		<div class="tpp" role="dialog" aria-modal="true" aria-label={head.label}>
			<div class="tpp-scrim" on:pointerdown={|doc, ev: &mut Event| {
				ev.prevent();
				ev.stop();
				doc.dismiss_top_layer();
			}}/>
			<div ref={&mut stack} class="tpp-stack">
				<div ref={&mut card_el} class="tpp-card" on:click={Act::Open}>
					<div class="tpp-head" title={head.title}>
						<span class="tpp-ico" aria-hidden="true"><i:{head.icon}/></span>
						<span class="tpp-path"><span class="tpp-dir">{head.dir}</span><span class="tpp-name">{head.name}</span><span class="tpp-at">{head.at}</span></span>
					</div>
					if code {
						<div ref={&mut code_slot} class="tpp-code"/>
					}
				</div>
				<div class="tpp-menu" role="menu">
					for (i, (label, icon, sep, action)) in acts.into_iter().enumerate(), key = action as u8 {
						<div class="tpp-item" role="presentation">
							if sep {
								<div class="tpp-sep" role="separator"/>
							}
							<button class="tpp-row tp-press" role="menuitem" style:--i={i}
								on:click={action}>
								<span class="tpp-lbl">{label}</span>
								<span class="tpp-rico" aria-hidden="true"><i:{icon}/></span>
							</button>
						</div>
					}
				</div>
			</div>
		</div>
	);
	ui.on_action::<Act>(root, move |doc, &action| {
		super::defer(doc, move |app| {
			if app.links.preview.seq == n {
				act(app, action);
			}
		});
		true
	});
	ui.set_style(
		stack,
		InlineStyle::new()
			.with(P::Left, card.x)
			.with(P::Top, card.y)
			.with(P::Width, card.w),
	);
	let layer = Popover::new().attach_with(ui, root, move |doc| {
		super::defer(doc, move |app| {
			if app.links.preview.seq == n {
				close(app);
			}
		});
	});
	// Out of the link's own rect, its content riding the growing top-left
	// corner.
	let smooth = SpringParams::from_response(0.5, 1.0);
	let _grow = reveal_spring(
		ui,
		card_el,
		card,
		(from, card),
		(Pin::Start, Pin::Start),
		RADIUS,
		(smooth.k, smooth.c),
		Fill::Backwards,
	);
	touch::haptic(app, Haptic::Medium);
	app.links.preview.pop = Some(Pop {
		n,
		root,
		code: code_slot,
		card,
		layer,
		pane,
		target,
		#[cfg(native)]
		rx: None,
		fetching: false,
	});
	load(app);
	app.render();
}

/// The card header's parts.
struct Head {
	/// Its icon.
	icon:  Icon,
	/// The dim part before the leaf (a path's directories, a URL's scheme).
	dir:   String,
	/// The strong leaf (a path's name, a URL's host).
	name:  String,
	/// The dim part after it (`:line:col`, a URL's path).
	at:    String,
	/// The dialog's accessible name.
	label: String,
	/// The whole, for the tooltip.
	title: String,
}

/// `target`'s header.
fn head(target: &Target) -> Head {
	match target {
		Target::Path { file, written, line, col, dir } => {
			let trimmed = written.trim_end_matches('/');
			let (parent, name) = trimmed.rsplit_once('/').map_or_else(
				|| (String::new(), written.clone()),
				|(d, _)| (format!("{d}/"), written[d.len() + 1..].to_owned()),
			);
			let at = match (line, col) {
				(Some(l), Some(c)) => format!(":{l}:{c}"),
				(Some(l), None) => format!(":{l}"),
				_ => String::new(),
			};
			let icon = if *dir {
				stencil_icons::Icon::for_entry(file.name(), Entry::Folder { open: false })
			} else {
				file.icon()
			};
			Head {
				icon: icon.into(),
				label: tr!("phone.path_preview.preview", name = &name),
				title: format!("{}{at}", file.path.display()),
				dir: parent,
				name,
				at,
			}
		},
		Target::Url { url, .. } => {
			let (scheme, rest) = url
				.split_once("://")
				.map_or((String::new(), url.as_str()), |(s, r)| (format!("{s}://"), r));
			let (host, path) = rest
				.find('/')
				.map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
			Head {
				icon:  Icon::Globe,
				label: tr!("phone.path_preview.preview", name = host),
				title: url.clone(),
				dir:   scheme,
				name:  host.to_owned(),
				at:    path.to_owned(),
			}
		},
	}
}

/// The menu's rows for `target`: label, icon, a separator before it and
/// what it does.
fn acts(app: &Tern, target: &Target) -> Vec<(String, Icon, bool, Act)> {
	let mut rows = Vec::new();
	match target {
		Target::Path { line, col, dir, .. } => {
			let open = match (line, col) {
				(Some(l), Some(c)) => {
					tr!("phone.path_preview.open_at_column", line = l.first, column = *c)
				},
				(Some(l), None) if l.is_single() => {
					tr!("phone.path_preview.open_at_line", line = l.first)
				},
				(Some(l), None) => {
					tr!("phone.path_preview.open_at_lines", lines = Arg::display(l))
				},
				_ => tr!("phone.path_preview.open").into_owned(),
			};
			let icon = if *dir { Icon::Folder } else { Icon::File };
			rows.push((open, icon, false, Act::Open));
			rows.push((
				tr!("phone.path_preview.insert_path_at_prompt").into_owned(),
				Icon::PathInsert,
				false,
				Act::Insert,
			));
			rows.push((
				tr!("phone.path_preview.copy_path").into_owned(),
				Icon::Copy,
				false,
				Act::Copy,
			));
			rows.push((
				tr!("phone.path_preview.show_in_files").into_owned(),
				Icon::Folder,
				true,
				Act::Reveal,
			));
			if SHARES {
				rows.push((
					tr!("phone.path_preview.share").into_owned(),
					Icon::Share,
					false,
					Act::Share,
				));
			}
		},
		Target::Url { url, .. } => {
			rows.push((
				tr!("phone.path_preview.open_link").into_owned(),
				Icon::Open,
				false,
				Act::Open,
			));
			if browser::is_web(url) {
				rows.push(if app.session.settings.link_target.in_tern(url) {
					(
						tr!("phone.path_preview.open_in_browser").into_owned(),
						Icon::Open,
						false,
						Act::OpenBrowser,
					)
				} else {
					(
						tr!("phone.path_preview.open_in_tern").into_owned(),
						Icon::Globe,
						false,
						Act::OpenTern,
					)
				});
			}
			rows.push((
				tr!("phone.path_preview.copy_link").into_owned(),
				Icon::Copy,
				false,
				Act::Copy,
			));
			if SHARES {
				rows.push((
					tr!("phone.path_preview.share").into_owned(),
					Icon::Share,
					true,
					Act::Share,
				));
			}
		},
	}
	rows
}

/// Reads the lines a path's card shows: from the window's document, this
/// machine's disk (a worker thread) or the host's hub.
fn load(app: &mut Tern) {
	let Some(Pop { target: Target::Path { file, line, dir: false, .. }, .. }) =
		&app.links.preview.pop
	else {
		return;
	};
	let (file, line) = (file.clone(), line.map_or(1, |lines| lines.first));
	if let Some((text, _)) = file::open_text(app, &file) {
		let mut picker = Picker::new(line);
		for i in 0..text.len_lines() {
			if !picker.push(text.line(i).as_bytes()).unwrap_or(false) {
				break;
			}
		}
		show(app, picker.done());
		return;
	}
	#[cfg(native)]
	if hosts::on_this_machine(file.host) {
		let (tx, rx) = flume::bounded(1);
		let wake = app
			.session
			.waker_for(super::services::Capability::Termlinks);
		let path = file.path;
		let spawned =
			stencil_thread::Builder::new("tern-preview", stencil_thread::Qos::User).spawn(move || {
				let _span = tracing::debug_span!("path_preview_read").entered();
				if tx.send(read_local(&path, line)).is_ok() {
					wake.wake();
				}
			});
		match spawned {
			Ok(_) => {
				if let Some(pop) = app.links.preview.pop.as_mut() {
					pop.rx = Some(rx);
				}
			},
			Err(error) => {
				tracing::warn!(error = %error, "cannot start the link preview's reader");
				show(app, None);
			},
		}
		return;
	}
	let n = app.links.preview.seq;
	file::fetch_bytes(app, BLOCK, &file, n.to_string());
	if let Some(pop) = app.links.preview.pop.as_mut() {
		pop.fetching = true;
	}
}

/// Takes the lines read for the preview, when they arrived.
pub(super) fn poll(app: &mut Tern) {
	let Some(pop) = app.links.preview.pop.as_mut() else {
		return;
	};
	#[cfg(native)]
	if let Some(rx) = &pop.rx
		&& let Ok(lines) = rx.try_recv()
	{
		pop.rx = None;
		show(app, lines);
		return;
	}
	if !pop.fetching {
		return;
	}
	let (n, line) = match &pop.target {
		Target::Path { line, .. } => (pop.n, line.map_or(1, |lines| lines.first)),
		Target::Url { .. } => return,
	};
	// Earlier previews' fetches land here too: only this one's shows.
	let fetched = file::fetched_bytes(app, BLOCK);
	if let Some((_, bytes)) = fetched.into_iter().find(|(key, _)| *key == n.to_string()) {
		if let Some(pop) = app.links.preview.pop.as_mut() {
			pop.fetching = false;
		}
		show(app, bytes.ok().and_then(|b| pick(&b, line)));
	}
}

/// Fills the card's code area with `lines`, the linked ones tinted and
/// the text highlighted for the file's language; without lines the card
/// keeps its header alone.
fn show(app: &mut Tern, lines: Option<Lines>) {
	let Tern { ui, links, .. } = app;
	let Some(pop) = links.preview.pop.as_mut() else {
		return;
	};
	let (Some(code), Target::Path { file, line, .. }) = (pop.code, &pop.target) else {
		return;
	};
	let Some(lines) = lines else {
		ui.remove(code);
		pop.code = None;
		return;
	};
	let mut fill: Vec<_> = lines
		.text
		.into_iter()
		.map(|text| (NodeId::default(), text))
		.collect();
	ui!(patch ui, code =>
		<div class="tpp-code">
			for (no, (slot, text)) in (lines.first..).zip(fill.iter_mut()), key = no {
				<div class="tpp-ln" class:on={line.is_some_and(|linked| linked.contains(no))}>
					<span class="tpp-no">{no.to_string()}</span>
					<span ref={slot} class="tpp-tx">{text.as_str()}</span>
				</div>
			}
		</div>
	);
	stencil_highlight::fill(ui, Grammar::Path(file.path.to_string_lossy().into_owned()), fill);
}

/// Runs menu action `a` on the preview's link, closing the preview.
fn act(app: &mut Tern, a: Act) {
	let Some(pop) = app.links.preview.pop.as_ref() else {
		return;
	};
	let (pane, target, card) = (pop.pane, pop.target.clone(), pop.card);
	close(app);
	match (a, target) {
		(Act::Open, Target::Path { file, written, line, col, .. }) => {
			termlinks::open_link(app, pane, &Link::Path { file, written, line, col });
		},
		(Act::Open, Target::Url { url, hyperlink }) => {
			termlinks::open_link(app, pane, &Link::Url { url, hyperlink });
		},
		(Act::Insert, Target::Path { file, .. }) => insert(app, pane, &file.path),
		(Act::Copy, Target::Path { written: text, .. } | Target::Url { url: text, .. }) => {
			app.ui.copy(text);
		},
		(Act::Reveal, Target::Path { file, dir, .. }) => reveal(app, &file, dir),
		(Act::Share, target) => share(app, &target, card),
		(Act::OpenTern, Target::Url { url, hyperlink }) => {
			via(app, url, hyperlink, move |app, url| {
				if !super::github::route(app, pane, &url) {
					browser::open(app, &url);
				}
			});
		},
		(Act::OpenBrowser, Target::Url { url, hyperlink }) => {
			via(app, url, hyperlink, move |app, url| {
				if !super::routed_link(app, pane, &url, Modifiers::default(), super::LinkOrigin::InApp)
				{
					app.system.open_url(url);
				}
			});
		},
		_ => {},
	}
}

/// Opens `url` with `open`; an OSC 8 `hyperlink` through
/// [`ask::hyperlink`].
fn via(
	app: &mut Tern,
	url: String,
	hyperlink: bool,
	open: impl FnOnce(&mut Tern, String) + 'static,
) {
	if hyperlink {
		let shown = url.clone();
		ask::hyperlink(app, &shown, move |app| open(app, url));
	} else {
		open(app, url);
	}
}

/// Types `path` at pane `pane`'s cursor, shell-quoted (relative to its
/// directory when inside it) and followed by a space; focus and the
/// keyboard stay as they are.
fn insert(app: &mut Tern, pane: u64, path: &Path) {
	let Some(cwd) = app.session.pane(pane).map(|p| p.dir.path.clone()) else {
		return;
	};
	let mut text = crate::browse::insert_text(&cwd, &[path.to_path_buf()]);
	text.push(' ');
	app.paste_into(pane, &text, Vec::new());
	app.render();
}

/// Shows `file` in the Files pane: a directory as its row, a file selected
/// in its folder (pinning the folder when the shown root does not hold
/// it).
fn reveal(app: &mut Tern, file: &FileRef, dir: bool) {
	if !dir
		&& let Some(parent) = file.path.parent()
		&& app
			.session
			.files
			.root()
			.and_then(|r| crate::filetree::under_root(r, file.host, &file.path))
			.is_none()
	{
		super::files::open_dir(app, &FileRef { host: file.host, path: parent.to_path_buf() });
	}
	super::files::open_dir(app, file);
}

/// Offers `target` to the system share sheet from the card (`at`): a file
/// on this machine as the file, another machine's path as text, a URL as
/// a URL.
fn share(app: &mut Tern, target: &Target, at: Rect) {
	let data = match target {
		Target::Path { file, dir: false, .. } if hosts::on_this_machine(file.host) => {
			stencil_window::ShareData { files: vec![file.path.clone()], ..Default::default() }
		},
		Target::Path { written, .. } => {
			stencil_window::ShareData { text: Some(written.clone()), ..Default::default() }
		},
		Target::Url { url, .. } => {
			stencil_window::ShareData { urls: vec![url.clone()], ..Default::default() }
		},
	};
	app.system.share(data, at);
}

/// Dismisses the preview with a fade; false when none showed.
pub fn close(app: &mut Tern) -> bool {
	let Some(pop) = app.links.preview.pop.take() else {
		return false;
	};
	pop.layer.close(&mut app.ui);
	let root = pop.root;
	app.ui.add_class(root, "out");
	app.ui.after_for(root, FADE_MS, move |doc| {
		doc.remove(root);
	});
	app.render();
	true
}

/// Takes preview `pop` away at once (another replaces it).
fn drop_pop(app: &mut Tern, pop: Pop) {
	pop.layer.close(&mut app.ui);
	app.ui.remove(pop.root);
}

/// The preview for the `state` JSON: what it shows and its menu.
pub fn state(app: &Tern) -> serde_json::Value {
	let Some(pop) = &app.links.preview.pop else {
		return serde_json::Value::Null;
	};
	let (kind, text) = match &pop.target {
		Target::Path { file, .. } => ("path", file.path.to_string_lossy().into_owned()),
		Target::Url { url, .. } => ("url", url.clone()),
	};
	serde_json::json!({
		"pane": pop.pane,
		"kind": kind,
		"target": text,
		"lines": pop.code.map(|c| app.ui.children(c).len()),
		"menu": acts(app, &pop.target).into_iter().map(|a| a.0).collect::<Vec<_>>(),
	})
}

#[cfg(test)]
mod tests {
	use std::fmt::Write as _;

	use super::*;

	#[test]
	fn the_lines_around_the_linked_one_are_kept() {
		let text = (1..=20).fold(String::new(), |mut text, n| {
			let _ = writeln!(text, "line {n}");
			text
		});
		let lines = pick(text.as_bytes(), 10).expect("lines");
		assert_eq!(lines.first, 7);
		assert_eq!(lines.text.first().map(String::as_str), Some("line 7"));
		assert_eq!(lines.text.last().map(String::as_str), Some("line 13"));
		// Near the top: the first seven.
		let lines = pick(text.as_bytes(), 1).expect("lines");
		assert_eq!((lines.first, lines.text.len()), (1, 7));
		// Near the end: what there is.
		let lines = pick(b"a\r\nb\r\nc", 3).expect("lines");
		assert_eq!(lines, Lines { first: 1, text: vec!["a".into(), "b".into(), "c".into()] });
	}

	#[test]
	fn binary_and_short_files_show_no_lines() {
		assert_eq!(pick(b"\x7fELF\0\0\x01", 1), None);
		assert_eq!(pick(b"one\ntwo\n", 9), None);
	}
}
