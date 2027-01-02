//! `md` (`docs/src/elements/text.md`): markdown in omp's dialect.
//!
//! It draws through kit's [`MarkdownView`], set in the terminal's mono face
//! unless a chat style sets prose in its own. As omp draws it in a terminal, a
//! line ending inside a paragraph is a line break ([`Options::breaks`]).
//!
//! Streaming: the source is split into top-level block chunks
//! ([`stencil_markdown::chunks`]) and each chunk is its own [`MarkdownView`],
//! resolving reference links against the whole source's
//! [`Definitions`]. An update re-parses only the chunks whose source changed
//! (all of them when the definitions changed), so an `append` re-renders
//! from the last open block on, never the whole document. With `stream:true`
//! the tail chunk is
//! provisional (`.streaming`): it may still be an unclosed fence or list. A
//! mermaid fence it leaves open shows as code
//! ([`MarkdownView::streaming`]) and becomes a diagram once it closes or the
//! stream ends, so no half-written diagram is laid out per append. An SVG
//! fence instead draws as it arrives, shape by shape as a pen draws
//! ([`stencil_diagram_view::figure`]), in the surface's colors (`--fig-*`
//! from the theme's `--omp-*`, `content.css`).
//!
//! A stream arriving as the view watches types out ([`Typing`], hello
//! feature `pace`): what draws is a prefix of the source that catches up at
//! a steady pace, stepped by [`pace`] on the view's clock, rather than each
//! `append` as it lands. It shows whole once `stream` ends, under Reduce
//! Motion, while the pane is hidden and while the node is out of reach.
//!
//! An image (`![alt](src)`) resolves through the host ([`crate::Env::images`],
//! kit's `on_image`): the host reads and decodes the source, and the pixels
//! show in place as they land ([`arrived`], called when the host bumps
//! [`crate::Env::images_version`]); a source the host has nothing for, or a
//! host that resolves none, keeps kit's chip (an image icon and the alt
//! text). A click on a drawn image outside a link asks the host to show it
//! large ([`Output::Image`]).
//!
//! With a `cwd`, the node's relative image sources reach the host joined to
//! it, and so do its relative path links and path spans
//! ([`crate::files::rebase_links`]): the text's folder may be another than
//! the pane's.
//!
//! Prose and marked runs in inline code draw through [`crate::text::append`],
//! so Nerd codepoints become icons and `marks` retain their styles.
//!
//! A mark linking to a fleet item (`href` `agent://<id>` or `job://<id>`,
//! with its `status`) is a live chip instead of a link: `span.sf-fleet
//! [data-fleet=<id>][data-status] > i.sf-fg[data-g] + text` ([`crate::fleet`]),
//! the state's glyph and word color ([`fleet_chip`]). A click on one sends the
//! `md` node `fleet.thread=<id>`, which opens that item: omp shows an agent's
//! chat, else unfolds the item's thread.
//!
//! The node's `links` name link schemes the program claims: Markdown links
//! to them stay links (other unknown schemes draw as their text) and wear
//! `a[data-claimed]`, and a click on one sends the `md` node `link=<href>`
//! instead of opening it ([`claim_links`]). omp's extension links
//! (`registerLinkScheme`) ride on this.
//!
//! A mark with an `expansion` (the whole text a collapsed paste stands for,
//! omp's `📄 #3`) is a button (`span.sf-pasted`): a click asks the host to
//! show that text ([`Output::Pasted`]).
//!
//! The body of a thought (an `md` right under a thought section,
//! [`view::is_thought`]) reads math strictly ([`Math::Strict`]): a model
//! thinking aloud writes shell (`$HOME/…=$HOME`) beside its TeX, so only
//! dollars standing apart from words typeset. It draws on a [`rail`]: its
//! chunks are steps on a line, folded unless they are current or opened by
//! the reader, with a step said again in a row counted `×N`.
//!
//! File paths written in prose or as a whole code span (`src/a.rs:12`,
//! `crates/x/y.rs:10-20`, `src/a.rs#L4`, the forms
//! [`stencil_termview::pathlink`] reads) are drawn as linked `path` spans
//! ([`with_files`], [`code_file`]): the same file badge a `path` span with an
//! `href` is (`span.sf-t-path.sf-link[data-href]`, directory dim, position
//! quiet), opening the file at its line as any surface link does
//! ([`Output::Open`]; the host resolves a relative path against the pane's
//! directory). Without the disk to ask, only what reads as a file is linked
//! ([`stencil_termview::pathlink::names_file`]); text inside a markdown link
//! keeps to that link. A code span that is a web address as a whole
//! (`http://localhost:3000/a`, [`stencil_term::web_url`]) links to it the same
//! way ([`code_link`]).
//!
//! DOM: `div.sf-md > div.md[.streaming]…` (kit's markdown DOM per chunk).
//! Kit's top-level blocks, long lists' rows and long fences' line groups
//! are the lazy layout boundaries. The chunk adds no second boundary around
//! them. A paced transcript measures distant blocks over subsequent frames.
//! Text selected in it copies as drawn; Copy as Markdown
//! (`stencil_ui::input::selection_source`) gives the Markdown that draws it
//! ([`SourceCopy`] on `div.sf-md`): the selection's ends map to the source
//! ([`MarkdownHandle::source_offset`]), and the source between them widens
//! so it cuts no syntax ([`stencil_markdown::SourceMap::copied`]: a
//! heading's `#`s, a list item's marker, a whole fence with its language,
//! a link with its target).
//!
//! A code block's or figure's Copy button, or a plain click on inline code
//! that is no link (one that selected nothing; it reads "Copied" in place),
//! puts its code on the clipboard through the host ([`Output::Copy`]); a
//! mermaid figure's Open or a click on its drawing shows it large
//! ([`Output::Diagram`]), as a click on an SVG figure's drawing does
//! ([`Output::Figure`]); a click on a 3D model figure's
//! drawing (`figure.m3d`) asks the host to show it ([`Output::Model`]; a
//! phone does, its inline models taking no input so a drag scrolls the
//! transcript). Code blocks' heads and Run follow the node's `cwd`, `run`,
//! `icons` and `head` props ([`run::CodeOpts`]); shell code blocks offer Run
//! ([`super::run`]):
//! each chunk render hands its code blocks to it ([`run::decorate`]),
//! which keeps their runs by chunk as chunks change and move.

use std::{
	borrow::Cow,
	cell::RefCell,
	fmt::Write as _,
	ops::Range,
	rc::{Rc, Weak},
	sync::Arc,
};

use stencil_diagram_view::figure;
use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use stencil_markdown::{Block, Definitions, Math, Options, Schemes};
use stencil_markdown_view::{MarkdownHandle, MarkdownView, OnImage};
use stencil_term::{
	Document as TermDoc, Kind, Node,
	surface::{Derived, EpochId},
};
use stencil_termview::pathlink::{self, Found};
use stencil_ui::{
	Document, EventKind, ItemMeasure, NodeId, ScrollBlock, SourceCopy, Tag, TextPos, gfx,
};

pub(crate) use self::typing::Typing;
use crate::{
	fleet::{self, Status},
	kinds::{media, run},
	props::Props,
	text::{self, Span},
	view::{self, CopiedTable, Cx, FitWhen, MarkdownAt, Mounted, Output, Pass, State},
};

mod rail;
mod typing;

/// Inline marks shared by the chunks' Markdown views.
pub(crate) type Marks = Rc<RefCell<Vec<Mark>>>;
type MarkHosts = Rc<RefCell<Vec<(NodeId, String)>>>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Mark {
	span:         Span,
	part:         Option<String>,
	leading_icon: Option<String>,
	/// The text a collapsed paste the mark labels stands for.
	expansion:    Option<Rc<str>>,
}

/// The pasted text a drawn mark (`.sf-pasted`) stands for
/// ([`Mark::expansion`]).
struct Pasted(Rc<str>);

fn read_marks(node: &Node, p: Props<'_>) -> Vec<Mark> {
	if let Some(label) = p.str("marks") {
		return vec![Mark { span: Span::plain(label), ..Mark::default() }];
	}
	let mut marks: Vec<_> = p
		.arr("marks")
		.iter()
		.enumerate()
		.filter_map(|(i, item)| {
			let span = Span::parse_item(item)?;
			let part = item.get("hovercard").and_then(|_| {
				let part = format!("marks.{i}");
				node.part_card(&part).map(|_| part)
			});
			let expansion = item.get("expansion").and_then(|v| v.as_str()).map(Rc::from);
			let leading_icon = item
				.get("leadingIcon")
				.and_then(|v| v.as_str())
				.map(str::to_owned);
			Some(Mark { span, part, leading_icon, expansion })
		})
		.collect();
	// `marked` matches literal text, choosing the first mark on ties. Never
	// draw one model's logo on another chip with the same visible label.
	if marks.len() > 1 && marks.iter().any(|m| m.leading_icon.is_some()) {
		let mut first: HashMap<&str, &mut Option<String>> = HashMap::default();
		for mark in &mut marks {
			if let Some(icon) = first.get_mut(mark.span.t.as_str()) {
				if **icon != mark.leading_icon {
					**icon = None;
				}
			} else {
				first.insert(&mark.span.t, &mut mark.leading_icon);
			}
		}
	}
	marks
}

/// One chunk.
struct Chunk {
	/// Its source.
	src:   String,
	/// Byte position in the complete Markdown source.
	start: usize,
	/// Its view, once drawn.
	view:  Option<MarkdownHandle>,
	/// Hover hosts reported by the retained view's inline renderers.
	hosts: MarkHosts,
	/// Its source, tokens or definitions changed since its view was drawn.
	dirty: bool,
	/// Its view is drawn whole ([`MarkdownHandle::set_source`]): more than its
	/// source growing ([`MarkdownHandle::append`]) made it dirty.
	whole: bool,
	/// Its view was last rendered as the provisional tail of a stream.
	live:  bool,
	/// What it is to a thought's [`rail`], as its source was last drawn.
	line:  rail::Line,
	/// Bytes at its start its view leaves out ([`rail::cut`]): offsets in
	/// the view are offsets in `src` past them.
	cut:   usize,
}

/// A drawn `md` node.
#[derive(Default)]
struct MdState {
	/// Mounted chunks, in order: of `source` up to `shown`.
	chunks:       Vec<Chunk>,
	/// The source (`text`).
	source:       String,
	/// Bytes of `source` drawn: all of them unless it types out
	/// ([`Typing`]).
	shown:        Derived<usize>,
	/// The revision of the retained source and marks used by detached copy
	/// handlers. A fit or pace can update these before the ordinary walk.
	source_epoch: Option<EpochId>,
	/// The last streaming-stable chunk of `source` contains `]:`: text after
	/// it can complete or change a link reference definition.
	def_marker:   bool,
	/// `stream` drawn.
	stream:       bool,
	/// [`crate::Env::run_code`] drawn.
	run_code:     bool,
	/// The code blocks' options drawn (`cwd`, `run`, `icons`, `head`).
	code:         run::CodeOpts,
	/// How to draw this body and interpret its math.
	body:         Body,
	/// The rail of a thought in the live transcript.
	rail:         rail::Rail,
	/// `marks` drawn.
	marks:        Marks,
	/// The source's link reference definitions, shared by the chunks.
	defs:         Rc<Definitions>,
	/// The node's `cwd`, which its chunks' relative images resolve against.
	base:         Base,
	/// The link schemes the node claims (`links`).
	links:        Schemes,
}

/// An `md` node's `cwd`, shared with its chunks' image hooks: what their
/// relative image sources resolve against ([`crate::files::rebased`]).
pub(crate) type Base = Rc<RefCell<Option<String>>>;

/// Source and host context for one retained Markdown chunk.
pub(crate) struct Content<'a> {
	/// The complete source chunk.
	pub source:      &'a str,
	/// An unfinished streamed chunk.
	pub streaming:   bool,
	/// Parse options shared with chunking and source selection.
	pub options:     Options,
	/// Source-backed inline marks.
	pub marks:       Marks,
	/// Collects the painted inline part hosts, even when a chunk is rebuilt.
	pub mark_hosts:  MarkHosts,
	/// The whole document's reference links.
	pub definitions: Rc<Definitions>,
	/// The owning surface view.
	pub state:       Weak<RefCell<State>>,
	/// The host's images ([`crate::Env::images`]): what the chunk's
	/// `![alt](src)` images resolve through, `None` for their chips.
	pub images:      Option<OnImage>,
	/// Code blocks' language and Copy are icons ([`MarkdownView::code_icons`]).
	pub code_icons:  bool,
	/// The node's `cwd`: where file location chips resolve
	/// ([`MarkdownView::cwd`]).
	pub cwd:         Option<&'a str>,
	/// The node's `cwd` as it changes: where relative images resolve.
	pub base:        Base,
	/// Diff fences offer a per-file layout toggle.
	pub diff_tools:  bool,
}

/// Mounts a markdown view of `src` into `parent`.
///
/// `src` is a chunk of a document with `defs`, its prose drawn with `marks`,
/// `streaming` while `src` is still arriving; its Copy buttons and clicked
/// code spans queue [`Output::Copy`], its mermaid figures' Open buttons and
/// drawings [`Output::Diagram`], its SVG figures' drawings [`Output::Figure`],
/// its 3D model figures' drawings [`Output::Model`], and its drawn images
/// [`Output::Image`] on the view state.
pub(crate) fn mount_view(
	ui: &mut Document,
	parent: NodeId,
	content: Content<'_>,
) -> MarkdownHandle {
	let Content {
		source,
		streaming,
		options,
		marks,
		mark_hosts,
		definitions,
		state: st,
		images,
		code_icons,
		cwd,
		base,
		diff_tools,
	} = content;
	let code_marks = Rc::clone(&marks);
	let code_hosts = Rc::clone(&mark_hosts);
	let mut view = MarkdownView::default()
		.source(footnote_marks(source).into_owned())
		.options(options)
		.code_icons(code_icons)
		.copy_code(true)
		.cwd(cwd)
		.diff_layout_toggle(diff_tools)
		.streaming(streaming)
		.definitions(definitions)
		.fences(true)
		.sources(true)
		.on_prose(move |ui, el, prose| {
			for (run, note) in footnote_runs(prose) {
				if let Some(n) = note {
					footnote_ref(ui, el, n);
					continue;
				}
				if let Some(spans) = marked(run, &marks.borrow()) {
					let linked = ui.closest(el, "a,.ilink").is_some();
					marked_spans(ui, el, spans, linked, &mark_hosts);
				} else if may_name_file(run) || run.chars().any(text::is_icon) {
					let linked = ui.closest(el, "a,.ilink").is_some();
					prose_spans(ui, el, vec![Span::plain(run)], linked);
				} else {
					ui.append_text(el, run);
				}
			}
		})
		.on_code_span(move |ui, el, code| {
			if let Some(spans) = marked(code, &code_marks.borrow()) {
				marked_spans(ui, el, spans, true, &code_hosts);
			} else if let Some(spans) = code_link(code)
				&& ui.closest(el, "a,.ilink").is_none()
			{
				text::append(ui, el, &spans);
			} else {
				ui.append_text(el, code);
			}
		})
		.on_copy({
			let st = st.clone();
			move |_ui, text: &str| {
				push(&st, Output::Copy { text: text.to_owned(), node: None });
			}
		})
		.on_zoom({
			let st = st.clone();
			move |ui, fig| {
				if let Some(source) = figure::source_at(ui, fig)
					&& let Some(palette) = figure::palette_at(ui, fig)
					&& let Some(svg) = media::standalone_svg(ui, fig, &source, &palette)
				{
					push(&st, Output::Figure { svg, source });
				}
			}
		})
		.on_open({
			let st = st.clone();
			move |_ui, _, source: &str, _| {
				push(&st, Output::Diagram(source.to_owned()));
			}
		});
	if let Some(images) = images {
		let st = st.clone();
		let zoom_base = Rc::clone(&base);
		view = view
			.on_image(move |ui, src| match rebase(&base, src) {
				Some(src) => images(ui, &src),
				None => images(ui, src),
			})
			.on_image_zoom(move |_ui, image| {
				let src = rebase(&zoom_base, image.src).unwrap_or_else(|| image.src.to_owned());
				push(&st, Output::Image { src, name: image.name.to_owned() });
			});
	}
	let handle = view.mount(ui, parent);
	// Model figures come from an embed with no hooks of its own: a click on
	// one's drawing (not its header's buttons) is caught as it bubbles.
	ui.on(handle.root, EventKind::Click, move |ui, ev| {
		if ui.closest(ev.target, ".m3d-body").is_some()
			&& let Some(figure) = ui.closest(ev.target, ".m3d")
		{
			push(&st, Output::Model { figure });
		}
	});
	handle
}

/// Image source `src` against the node's `cwd` ([`Base`]); `None` when it
/// stays as written.
fn rebase(base: &Base, src: &str) -> Option<String> {
	crate::files::rebased(src, base.borrow().as_deref()?)
}

/// Draws again the `md` images whose pixels the host has since uploaded
/// ([`crate::Env::images_version`]); [`crate::View::sync`] calls it when
/// that version moved. Returns whether any node had images waiting for it.
pub(crate) fn arrived(cx: &mut Cx<'_>) -> bool {
	let waiting: Vec<String> = cx
		.st
		.nodes
		.iter()
		.filter(|(_, m)| m.kind == Kind::Md)
		.filter_map(|(id, m)| {
			let s = m.get::<MdState>()?;
			s.chunks
				.iter()
				.any(|chunk| {
					chunk
						.view
						.as_ref()
						.is_some_and(|view| view.waiting_images() > 0)
				})
				.then(|| id.clone())
		})
		.collect();
	for id in &waiting {
		let Some(mut m) = cx.st.nodes.remove(id) else {
			continue;
		};
		if let Some(s) = m.state.as_mut().and_then(|s| s.downcast_mut::<MdState>()) {
			for chunk in &mut s.chunks {
				if let Some(view) = chunk.view.as_mut() {
					view.refresh_images(cx.ui);
				}
			}
		}
		cx.st.nodes.insert(id.clone(), m);
	}
	!waiting.is_empty()
}

/// Queues `out` on the view state, when it is still there.
fn push(st: &Weak<RefCell<State>>, out: Output) {
	if let Some(st) = st.upgrade()
		&& let Ok(mut st) = st.try_borrow_mut()
	{
		st.out.push(out);
		st.dirty = true;
	}
}

/// Drawn `md` node `m`'s Markdown source (its `text`).
pub(crate) fn source(m: &Mounted) -> Option<&str> {
	m.get::<MdState>().map(|s| s.source.as_str())
}

/// The bytes of drawn `md` node `m`'s Markdown source that text positions
/// `from` and `to` in it stand for ([`MarkdownHandle::source_offset`]):
/// exactly where the selection ends, not widened as a copy widens it.
/// `None` when either is not in its drawn chunks.
pub(crate) fn source_span(
	ui: &Document,
	m: &Mounted,
	from: TextPos,
	to: TextPos,
) -> Option<(usize, usize)> {
	let s = m.get::<MdState>()?;
	let offset = |pos: TextPos, end: bool| {
		s.chunks.iter().find_map(|chunk| {
			Some(chunk.start + chunk.cut + chunk.view.as_ref()?.source_offset(ui, pos, end)?)
		})
	};
	let start = offset(from, false)?.min(s.source.len());
	let end = offset(to, true)?.min(s.source.len());
	(start <= end).then_some((start, end))
}

/// The text positions drawing bytes `from..to` of drawn `md` node `m`'s
/// Markdown source ([`MarkdownHandle::text_pos`]): a start in markup moves
/// on to the first text after it, an end in markup back to the last text
/// before it, across chunks. `None` when no text the chunks draw lies
/// between them.
pub(crate) fn text_span(
	ui: &Document,
	m: &Mounted,
	from: usize,
	to: usize,
) -> Option<(TextPos, TextPos)> {
	let s = m.get::<MdState>()?;
	let to = s.source.floor_char_boundary(to.min(s.source.len()));
	let from = s.source.floor_char_boundary(from.min(to));
	// Byte `offset` of the source in `chunk`'s view: clamped to the bytes
	// it draws, so a chunk after it takes its first text and one before it
	// its last.
	let at = |chunk: &Chunk, offset: usize, end: bool| {
		let view = chunk.view.as_ref()?;
		let base = chunk.start + chunk.cut;
		let len = chunk.src.len().saturating_sub(chunk.cut);
		view.text_pos(ui, offset.saturating_sub(base).min(len), end)
	};
	let start = s
		.chunks
		.iter()
		.filter(|c| c.start + c.src.len() > from)
		.find_map(|c| at(c, from, false))?;
	let end = s
		.chunks
		.iter()
		.rev()
		.filter(|c| c.start + c.cut < to)
		.find_map(|c| at(c, to, true))?;
	Some((start, end))
}

/// What a selection in a drawn `md` node copies: the Markdown that draws
/// what it selects (see the module docs).
struct MdCopy {
	/// The view state holding the node's [`MdState`].
	st: Weak<RefCell<State>>,
	/// The node.
	id: String,
}

impl SourceCopy for MdCopy {
	fn copy(&self, doc: &Document, from: Option<TextPos>, to: Option<TextPos>) -> Option<String> {
		let st = self.st.upgrade()?;
		let st = st.try_borrow().ok()?;
		let s = st.nodes.get(&self.id)?.get::<MdState>()?;
		let drawn = s.source.get(..*s.shown.get(s.source_epoch?)?)?;
		// A selection end in the node is in one of its chunks.
		let offset = |pos: TextPos, end: bool| {
			s.chunks.iter().find_map(|chunk| {
				Some(chunk.start + chunk.cut + chunk.view.as_ref()?.source_offset(doc, pos, end)?)
			})
		};
		let start = match from {
			Some(pos) => offset(pos, false)?,
			None => 0,
		};
		let end = match to {
			Some(pos) => offset(pos, true)?,
			None => drawn.len(),
		};
		// Parsed as the chunks draw it: a whole parse maps as the chunks'.
		let opts = s.body.options(s.links);
		let (_, map) = stencil_markdown::parse_mapped(drawn, &opts, &Definitions::default());
		let range = u32::try_from(start).ok()?..u32::try_from(end).ok()?;
		let copied = map.copied(drawn, range);
		Some(drawn[copied.start as usize..copied.end as usize].to_owned())
	}
}

/// Only transcript Markdown participates in a paced fill; a dock or layer
/// widget with a virtual list of its own keeps its normal sizing contract.
pub(crate) fn pace_measurements(
	ui: &mut Document,
	doc: &TermDoc,
	id: &str,
	el: NodeId,
	pace: bool,
) {
	let measure = if pace && run::in_main(doc, id) {
		ItemMeasure::Paced
	} else {
		ItemMeasure::Mount
	};
	ui.set_item_measure(el, measure);
}

/// Rewind picks a whole recorded thought, so its body is readable Markdown, not
/// folding rail steps.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Body {
	#[default]
	Prose,
	Reply,
	Thought,
	Rail,
}

impl Body {
	fn of(cx: &Cx<'_>, node: &Node) -> Self {
		let parent = node.parent().and_then(|id| cx.doc().get(id));
		if parent.is_some_and(|p| Props(p.props()).str("role") == Some("omp.assistant")) {
			Self::Reply
		} else if !parent.is_some_and(view::is_thought) {
			Self::Prose
		} else if crate::rewind::is_page(cx.surface) {
			Self::Thought
		} else {
			Self::Rail
		}
	}

	fn options(self, schemes: Schemes) -> Options {
		Options {
			breaks: true,
			// Give the prose hook the whole run, not the tail of a path
			// that Markdown already turned into a location link.
			skip_bare_locations: true,
			recover_svg: self == Self::Reply,
			math: self.math(),
			schemes,
			..Options::default()
		}
	}

	/// Thoughts may contain shell variables beside TeX; read their math
	/// strictly.
	const fn math(self) -> Math {
		match self {
			Self::Prose | Self::Reply => Math::On,
			Self::Thought | Self::Rail => Math::Strict,
		}
	}
}

/// Re-renders the chunks whose source, marks, definitions or streaming
/// changed, and the prefix of the source a typing stream shows by now. The
/// walk's draw also takes the view's paced fill for the node's
/// measurements.
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	let doc = cx.doc();
	pace_measurements(cx.ui, doc, node.id(), m.el, cx.st.transcript.paced(cx.env.visible));
	draw_node(cx, node, m, pass.first);
}

/// The node's own redraw between the walk's: a typing step, a rail that
/// settles, a fit before the walk drew a new revision. Everything it draws
/// is keyed by the node's revision ([`MdState::source_epoch`]), so it reads
/// the node as it stands.
fn redraw(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	draw_node(cx, node, m, false);
}

/// [`render`] and [`redraw`]: `first` when the node was just mounted.
fn draw_node(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, first: bool) {
	let p = Props(node.props());
	let source = p.str("text").unwrap_or_default();
	let stream = p.flag("stream");
	let doc = cx.doc();
	let body = Body::of(cx, node);
	let el = m.el;
	if first {
		let copy = MdCopy { st: Rc::downgrade(cx.rc), id: node.id().to_owned() };
		cx.ui.set_copy_source(el, Some(Rc::new(copy)));
		// A pasted text's label shows its text; a claimed link goes to the
		// program; a fleet chip unfolds its item's thread; a thought's step
		// head opens or folds its step.
		let id = node.id().to_owned();
		cx.on(el, EventKind::Click, move |st: &mut State, ui, ev| {
			if let Some(link) = ui.closest(ev.target, "a[data-claimed]") {
				// Never opened as a link, whatever the modifiers.
				ev.stop();
				if !view::click_selected(ui)
					&& let Some(act) = ui
						.attr(link, "href")
						.and_then(|v| v.text())
						.map(|href| format!("link={href}"))
				{
					view::run_action(st, ui, &id, &act, ev);
				}
				return;
			}
			if let Some(chip) = ui.closest(ev.target, ".sf-pasted") {
				if !view::click_selected(ui)
					&& let Some(Pasted(text)) = ui.state::<Pasted>(chip)
				{
					ev.stop();
					st.out
						.push(Output::Pasted { text: text.to_string(), card: None });
				}
				return;
			}
			let Some(chip) = ui.closest(ev.target, ".sf-fleet") else {
				rail::press(st, ui, &id, ev);
				return;
			};
			if view::click_selected(ui) {
				return;
			}
			let Some(item) = ui.attr(chip, "data-fleet").and_then(|v| v.text()) else {
				return;
			};
			let act = format!("fleet.thread={item}");
			ev.stop();
			view::run_action(st, ui, &id, &act, ev);
		});
		let id = node.id().to_owned();
		cx.on(el, EventKind::KeyDown, move |st: &mut State, ui, ev| {
			rail::press(st, ui, &id, ev);
		});
	}
	let s = m.state::<MdState>();
	let epoch = doc.node_epoch(node);
	let new_revision = s.source_epoch != Some(epoch);
	let marks = new_revision
		.then(|| read_marks(node, p))
		.filter(|marks| *s.marks.borrow() != *marks);
	let remark = marks.is_some();
	if let Some(marks) = marks {
		*s.marks.borrow_mut() = marks;
	}
	// Any pass reads the node's text as it stands: a fit or a typing step
	// can come before the pass that brings the node's new props (a fit
	// before the view syncs, a node the walk did not draw again). The
	// typing and the chunks follow the text then too, else they would cut
	// the new text where the old one was cut.
	let (changed, appended) = if new_revision {
		if source.len() > s.source.len() && source.as_bytes().starts_with(s.source.as_bytes()) {
			(true, Some(&source[s.source.len()..]))
		} else if s.source != source {
			(true, None)
		} else {
			(false, None)
		}
	} else {
		(false, None)
	};
	let links = Schemes::new(p.arr("links").iter().filter_map(serde_json::Value::as_str));
	let options = body.options(links);
	let scan_defs = if s.body != body {
		true
	} else if let Some(delta) = appended {
		s.def_marker || delta.contains("]:") || (s.source.ends_with(']') && delta.starts_with(':'))
	} else {
		changed
	};
	let redefined = if scan_defs {
		s.def_marker = tail_has_def_marker(&options, source);
		let definitions = options.definitions(source);
		if *s.defs == definitions {
			false
		} else {
			s.defs = Rc::new(definitions);
			true
		}
	} else {
		false
	};
	let old = changed.then_some(s.source.as_str());
	let shown = typed(cx, node, old, source, stream, body.math(), first);
	let drawn = &source[..shown];
	let drawn_changed = if appended.is_some() {
		shown > s.source.len()
	} else {
		changed && s.source.get(..shown) != Some(drawn)
	};
	if first || body != s.body || Some(&shown) != s.shown.get(epoch) || drawn_changed {
		let prev_drawn_len = s
			.chunks
			.last()
			.map_or(0, |last| last.start + last.src.len());
		let can_tail_chunk = !first
			&& body == s.body
			&& (!changed || appended.is_some())
			&& !s.chunks.is_empty()
			&& shown >= prev_drawn_len;
		if !(can_tail_chunk && shown == prev_drawn_len) {
			let (base_index, base_offset) = if can_tail_chunk {
				let tail_idx = s.chunks.len() - 1;
				// Eager chunking (thought rails) splits before an unfinished
				// last line, which a later append can merge back into the
				// preceding chunk (e.g. a growing bare fence).
				let from_idx = if body == Body::Rail && !s.chunks[tail_idx].src.contains('\n') {
					tail_idx.saturating_sub(1)
				} else {
					tail_idx
				};
				(from_idx, s.chunks[from_idx].start)
			} else {
				(0, 0)
			};
			// A thought's rail steps by paragraph: the one being written is a
			// chunk of its own before its line ends.
			let slice = &drawn[base_offset..];
			let chunks = options.chunk_iter(slice);
			let mut parts_len = base_index;
			// Runs follow their chunks: forgotten with the code they ran, moved
			// with chunks the text before them moved (all at once, from the old
			// starts, so no run moves twice).
			let mut moves = Vec::new();
			let mut apply = |range: Range<usize>| {
				let abs_start = base_offset + range.start;
				let part = &slice[range];
				let index = parts_len;
				parts_len += 1;
				match s.chunks.get_mut(index) {
					Some(chunk) if chunk.src == part => {
						if chunk.start != abs_start {
							moves.push((chunk.start, abs_start));
						}
						chunk.start = abs_start;
					},
					Some(chunk) => {
						// The menu still copies the previous source.
						if let Some(view) = &chunk.view {
							cx.ui.remove_class(view.root, "copy-target");
						}
						run::lose(cx.st, node.id(), chunk.start, |code| part.contains(code));
						if chunk.start != abs_start {
							moves.push((chunk.start, abs_start));
						}
						if part.len() > chunk.src.len()
							&& part.as_bytes().starts_with(chunk.src.as_bytes())
						{
							chunk.src.push_str(&part[chunk.src.len()..]);
						} else {
							part.clone_into(&mut chunk.src);
							chunk.whole = true;
						}
						chunk.start = abs_start;
						chunk.dirty = true;
					},
					None => {
						s.chunks.push(Chunk {
							src:   part.to_owned(),
							start: abs_start,
							view:  None,
							hosts: MarkHosts::default(),
							dirty: true,
							whole: false,
							live:  false,
							line:  rail::Line::default(),
							cut:   0,
						});
					},
				}
			};
			if body == Body::Rail {
				for range in chunks.eager() {
					apply(range);
				}
			} else {
				for range in chunks {
					apply(range);
				}
			}
			for gone in s.chunks.drain(parts_len..) {
				forget_hosts(cx.st, &gone.hosts);
				run::lose(cx.st, node.id(), gone.start, |_| false);
				if let Some(view) = gone.view {
					cx.ui.remove(view.root);
				}
			}
			if !moves.is_empty() {
				cx.st.resources.runs.relocate(node.id(), &moves);
			}
		}
		s.shown.set(epoch, shown);
	}
	if let Some(delta) = appended {
		s.source.push_str(delta);
	} else if changed {
		source.clone_into(&mut s.source);
	}
	s.source_epoch = Some(epoch);
	let run_code = cx.env.run_code;
	let code = run::CodeOpts::of(p, cx.st.look.skin);
	if remark
		|| redefined
		|| s.stream != stream
		|| s.run_code != run_code
		|| s.code != code
		|| s.body != body
		|| s.links != links
	{
		for chunk in &mut s.chunks {
			chunk.dirty = true;
			chunk.whole = true;
		}
	}
	s.links = links;
	s.stream = stream;
	s.run_code = run_code;
	if s.code.cwd() != code.cwd() {
		*s.base.borrow_mut() = code.cwd().map(str::to_owned);
	}
	s.code = code;
	s.body = body;
	if !first
		&& !new_revision
		&& !stream
		&& !s.rail.held()
		&& s.chunks.iter().all(|c| !c.dirty && c.view.is_some())
	{
		m.fit = Some(FitWhen { resize: true, ..FitWhen::default() });
		return;
	}
	draw(cx, node.id(), el, s);
	m.fit = Some(FitWhen { resize: true, ..FitWhen::default() });
}

/// Whether the last streaming-stable chunk of `source` contains `]:`.
fn tail_has_def_marker(options: &Options, source: &str) -> bool {
	if !source.contains("]:") {
		return false;
	}
	let last_start = options.chunk_iter(source).last().map_or(0, |r| r.start);
	source[last_start..].contains("]:")
}

/// How much of `source` (bytes) `node` draws, `old` the source it drew from
/// until now when that changed: all of it, unless it streams. A stream in a
/// pane in sight ([`crate::view::State::out_of_sight`]: not on the frame
/// that shows text that arrived while it was away) without Reduce Motion
/// types out ([`Typing`]); otherwise it shows what [`typing::streamed`]
/// shows: all but a last line of block markers still arriving.
fn typed(
	cx: &mut Cx<'_>,
	node: &Node,
	old: Option<&str>,
	source: &str,
	stream: bool,
	math: Math,
	first: bool,
) -> usize {
	let id = node.id();
	if !stream || cx.env.reduce_motion {
		cx.st.clocks.typing.remove(id);
		return if stream {
			typing::streamed(source)
		} else {
			source.len()
		};
	}
	let now = cx.env.now;
	let epoch = cx.doc().node_epoch(node);
	let settle = cx.st.out_of_sight() || cx.st.settled_on_return(epoch);
	// A stream arriving as the view watches types out from its start; one
	// on the screen the view first draws, coming into reach as it was, or
	// starting to stream later shows what it has.
	let fresh = !settle && first && cx.st.arrived(cx.doc().birth_epoch(node));
	let typing =
		cx.st.clocks.typing.entry(id.to_owned()).or_insert_with(|| {
			Typing::new(epoch, if fresh { 0 } else { typing::streamed(source) }, now)
		});
	if settle {
		let shown = typing::streamed(source);
		typing.finish(epoch, shown);
		return shown;
	}
	let kept = old
		.filter(|_| !first)
		.map(|old| text::common_prefix(old, source));
	typing.step(epoch, source, kept, now, math)
}

/// Whether `typing` (for `id`) needs [`pace`] to run at `now`: when
/// `settle` is true (out of sight or returning), any tracked stream whose
/// document node moved past what it last showed, stopped streaming, or
/// disappeared must catch up immediately even without a deadline; otherwise
/// only a stream whose next typing step is due.
fn typing_due(doc: &TermDoc, id: &str, typing: &Typing, now: f64, settle: bool) -> bool {
	if !settle {
		return typing.ready(now);
	}
	doc.get(id).is_none_or(|node| {
		let p = Props(node.props());
		!p.flag("stream")
			|| !typing.settled(doc.node_epoch(node), p.str("text").map_or(0, typing::streamed))
	})
}

/// Whether any tracked typing stream needs [`pace`] in this sync.
pub(crate) fn needs_pace(st: &State, doc: &TermDoc, now: f64) -> bool {
	let settle = st.out_of_sight();
	st.clocks
		.typing
		.iter()
		.any(|(id, typing)| typing_due(doc, id, typing, now, settle))
}

/// Steps the typing streams due by now ([`Typing::ready`]), or settles every
/// tracked stream when out of sight or returning: draws each mounted one;
/// one out of reach catches up in place so a later mount never replays the
/// hidden backlog. [`crate::View::sync`] calls it on the frames
/// [`crate::View::tick`] asks for. Returns whether any drew.
pub(crate) fn pace(cx: &mut Cx<'_>) -> bool {
	let now = cx.env.now;
	let settle = cx.st.out_of_sight();
	let doc = cx.doc();
	let due: Vec<String> = cx
		.st
		.clocks
		.typing
		.iter()
		.filter(|(id, typing)| typing_due(doc, id, typing, now, settle))
		.map(|(id, _)| id.clone())
		.collect();
	let mut drew = false;
	for id in &due {
		match cx.doc().get(id) {
			Some(_) if cx.st.nodes.contains_key(id) => {
				view::with_mounted(cx, id, redraw);
				drew = true;
			},
			Some(node) => {
				let p = Props(node.props());
				if p.flag("stream") {
					let len = p.str("text").map_or(0, typing::streamed);
					let epoch = cx.doc().node_epoch(node);
					if let Some(typing) = cx.st.clocks.typing.get_mut(id) {
						typing.finish(epoch, len);
					}
				} else {
					cx.st.clocks.typing.remove(id);
				}
			},
			None => {
				cx.st.clocks.typing.remove(id);
			},
		}
	}
	drew
}

/// Folds the rails whose steps stayed open past their stream's end
/// ([`rail::hold`]) once due by now, or immediately when out of sight or
/// returning: draws each mounted one again; one out of reach drops its
/// clock, as nothing of it is in view. [`crate::View::sync`] calls it on
/// the frames [`crate::View::tick`] asks for. Returns whether any drew.
pub(crate) fn settle(cx: &mut Cx<'_>) -> bool {
	let now = cx.env.now;
	let settle = cx.st.out_of_sight();
	let due: Vec<String> = cx
		.st
		.clocks
		.rails
		.iter()
		.filter(|&(_, &t)| settle || t <= now)
		.map(|(id, _)| id.clone())
		.collect();
	let mut drew = false;
	for id in &due {
		if cx.doc().get(id).is_some() && cx.st.nodes.contains_key(id) {
			view::with_mounted(cx, id, redraw);
			drew = true;
		}
		cx.st.clocks.rails.remove(id);
	}
	drew
}

/// Eases the rail steps that opened or folded since the last layout
/// ([`rail::ease`]). The view's fit calls it; returns whether any moved.
pub(crate) fn ease(ui: &mut Document, st: &mut State) -> bool {
	rail::ease(ui, st)
}

/// Forgets the typing, the rails holding their steps open, the steps picked
/// on the rails, and the rails counted or held by the work fold, of nodes no
/// longer in `doc`.
pub(crate) fn prune(st: &mut State, doc: &TermDoc) {
	st.clocks.typing.retain(|id, _| doc.get(id).is_some());
	st.clocks.rails.retain(|id, _| doc.get(id).is_some());
	st.local.steps.retain(|id, _| doc.get(id).is_some());
	st.transcript
		.rail_lens
		.retain(|id, _| doc.get(id).is_some());
	st.transcript
		.rail_seats
		.retain(|id, _| doc.get(id).is_some());
}

/// Updates the rails that gained or lost their automatic opening, without
/// waiting for their own Markdown or any tool output to change.
pub(crate) fn sync_rail_tail(cx: &mut Cx<'_>, tail: HashSet<Arc<str>>) {
	let old = std::mem::replace(&mut cx.st.transcript.rail_tail, tail);
	let changed: Vec<_> = old
		.symmetric_difference(&cx.st.transcript.rail_tail)
		.cloned()
		.collect();
	for id in changed {
		view::with_mounted(cx, &id, |cx, _, m| {
			if m.get::<MdState>().is_some() {
				draw(cx, &id, m.el, m.state::<MdState>());
			}
		});
	}
}

/// How many steps thought body `node` reads on its rail once finished
/// ([`rail::count`]), remembered in `lens` at the node's version so a body
/// is counted again only when it changed.
pub(crate) fn rail_len(
	lens: &mut HashMap<String, Derived<usize>>,
	doc: &TermDoc,
	node: &Node,
) -> usize {
	let epoch = doc.node_epoch(node);
	if let Some(&steps) = lens.get(node.id()).and_then(|v| v.get(epoch)) {
		return steps;
	}
	*lens
		.entry(node.id().to_owned())
		.or_default()
		.update(epoch, |_| rail::count(Props(node.props()).str("text").unwrap_or_default()))
}

/// Where the work fold seats a thought body's rail in the run step showing it,
/// inline or opened from its line ([`crate::fold`]): the step's rails read as
/// one, the brain (inline) on the first step shown and one line through the
/// rest. The default stands alone and shows every step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Seat {
	/// The first steps the run's head holds out of sight.
	pub skip:  usize,
	/// A rail of the step shows above it: its first step takes a dot, not
	/// the brain (`sf-rail-join`).
	pub above: bool,
	/// A rail of the step shows below it: its last step's line runs on
	/// (`sf-rail-on`).
	pub below: bool,
}

/// Seats thought body `id`'s rail in its run step ([`Seat`]); a drawn rail
/// eases to its new height ([`rail::ease`]).
pub(crate) fn seat(ui: &mut Document, st: &mut State, id: &str, seat: Seat) {
	let seats = &mut st.transcript.rail_seats;
	let was = if seat == Seat::default() {
		seats.remove(id)
	} else {
		seats.insert(id.to_owned(), seat)
	};
	if was.unwrap_or_default() == seat {
		return;
	}
	let Some(m) = st.nodes.get(id) else {
		return;
	};
	if let Some(s) = m.get::<MdState>() {
		s.rail.seat(
			ui,
			m.el,
			seat,
			st.transcript.rail_tail.contains(id),
			st.local.steps.get(id),
			&mut st.rail_moves,
		);
	}
}

/// Draws the chunks whose views are missing or stale, in order.
fn draw(cx: &mut Cx<'_>, id: &str, el: NodeId, s: &mut MdState) {
	let images = cx.env.images.clone();
	let mut order = Vec::with_capacity(s.chunks.len());
	let tail = s.chunks.len().saturating_sub(1);
	for (index, chunk) in s.chunks.iter_mut().enumerate() {
		let live = s.stream && index == tail;
		// A fence the stream has moved on from is complete: drawn again, its
		// shell code offers Run ([`run::decorate`]).
		if chunk.live != live && (chunk.src.contains("```") || chunk.src.contains("~~~")) {
			chunk.dirty = true;
			chunk.whole = true;
		}
		if chunk.view.is_none() || chunk.dirty {
			(chunk.line, chunk.cut) = if s.body == Body::Rail {
				let line = rail::line(&chunk.src);
				(line, rail::cut(&chunk.src, line))
			} else {
				(rail::Line::default(), 0)
			};
		}
		let redraw = chunk.view.is_none() || chunk.dirty;
		let mut rebuilt_from = 0;
		if chunk.view.is_none() {
			chunk.view = Some(mount_view(cx.ui, el, Content {
				source:      &rail::shown(&chunk.src, chunk.cut),
				streaming:   live,
				options:     s.body.options(s.links),
				marks:       Rc::clone(&s.marks),
				mark_hosts:  Rc::clone(&chunk.hosts),
				definitions: Rc::clone(&s.defs),
				state:       Rc::downgrade(cx.rc),
				images:      images.clone(),
				code_icons:  s.code.icons,
				cwd:         s.code.cwd(),
				base:        Rc::clone(&s.base),
				diff_tools:  true,
			}));
			chunk.dirty = false;
			chunk.whole = false;
			chunk.live = live;
		}
		let view = chunk.view.as_mut().expect("a selected chunk is mounted");
		if chunk.dirty {
			view.set_streaming(live);
			view.set_options(s.body.options(s.links));
			view.set_code_icons(s.code.icons);
			view.set_cwd(s.code.cwd());
			view.set_definitions(Rc::clone(&s.defs));
			let shown = rail::shown(&chunk.src, chunk.cut);
			let rendered = footnote_marks(&shown);
			if chunk.whole {
				forget_hosts(cx.st, &chunk.hosts);
				view.set_source(cx.ui, &rendered);
			} else if let Some(delta) = rendered.strip_prefix(view.source()) {
				rebuilt_from = view.append(cx.ui, delta);
				chunk.hosts.borrow_mut().retain(|(host, _)| {
					let alive = cx.ui.contains(*host);
					if !alive {
						cx.st.chrome.hover.forget(*host);
					}
					alive
				});
			} else {
				forget_hosts(cx.st, &chunk.hosts);
				view.set_source(cx.ui, &rendered);
			}
			chunk.dirty = false;
			chunk.whole = false;
			chunk.live = live;
		}
		if redraw {
			for (host, part) in chunk.hosts.borrow().iter() {
				cx.st.chrome.hover.host_part(*host, id, part);
			}
			// Claimed first: the path link passes leave claimed links alone.
			for &(_, section) in &view.sections()[rebuilt_from..] {
				claim_links(cx.ui, section, &s.links);
				if let Some(base) = s.code.cwd() {
					crate::files::rebase_links(cx.ui, section, base);
				}
				crate::files::note_links(cx.ui, section);
			}
			crate::files::recheck(cx.ui, cx.st, view.root);
		}
		cx.ui.toggle_class(view.root, "streaming", live);
		order.push(view.root);
		let fences = view.take_fences();
		if !fences.is_empty() {
			run::decorate(cx, id, chunk.start, live, fences, &s.code);
		}
	}
	if s.body == Body::Rail {
		let steps = rail::steps(
			s.chunks
				.iter()
				.enumerate()
				.map(|(index, chunk)| (chunk.src.as_str(), chunk.line, s.stream && index == tail)),
		);
		let st = &mut *cx.st;
		let current = st.transcript.rail_tail.contains(id);
		let out_of_sight = st.out_of_sight();
		let hold = rail::hold(
			&mut st.clocks.rails,
			id,
			current,
			s.stream,
			s.rail.held() && !out_of_sight,
			cx.env.now,
		);
		s.rail.draw(
			cx.ui,
			el,
			&order,
			steps,
			st.local.steps.get(id),
			current && s.stream,
			current,
			hold,
			st.look.expand_thoughts,
			st.transcript
				.rail_seats
				.get(id)
				.copied()
				.unwrap_or_default(),
			&mut st.rail_moves,
		);
	} else {
		crate::view::place(cx.ui, el, &order);
		s.rail.clear(cx.ui, el);
	}
}

/// Marks the links under `root`, a chunk just drawn, whose scheme the node
/// claims (`a[data-claimed]`): a click on one is the program's, and the host
/// offers it nowhere ([`stencil_termview::link_at`]). Their target is
/// the program's own, so it titles none of them.
fn claim_links(ui: &mut Document, root: NodeId, links: &Schemes) {
	if links.is_empty() {
		return;
	}
	let mut stack = vec![root];
	while let Some(n) = stack.pop() {
		if ui.node(n).tag() == Some(Tag::A)
			&& ui
				.attr(n, "href")
				.and_then(|v| v.text())
				.is_some_and(|href| links.claims(&href))
		{
			ui.set_attr(n, "data-claimed", "");
			ui.remove_attr(n, "title");
		}
		stack.extend_from_slice(ui.children(n));
	}
}

/// Fits run output panels and brings the drawn chunks up to date.
///
/// A run output panel that moved has the node (and `main`) measure again
/// once that is laid out.
pub fn fit(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	if run::fit(cx, node.id()) {
		cx.st.refit.push(node.id().to_owned());
		cx.st.refit.push(String::from("main"));
	}
	// A plain, current view reflows through CSS alone. Don't reread its
	// source, code options or chunk list on every geometry revision. A
	// changed role in its parent can still turn it into a thought rail.
	if let Some(s) = m.get::<MdState>()
		&& s.source_epoch == Some(cx.doc().node_epoch(node))
		&& !s.stream
		&& !s.rail.held()
		&& s.run_code == cx.env.run_code
		&& s.body == Body::of(cx, node)
	{
		return;
	}
	redraw(cx, node, m);
}

/// The element drawing a find occurrence (its code line, list item or
/// table row, else its chunk) and the occurrence's number within it,
/// scrolled into view inside `main` so it is laid out (the pane around
/// `main` is the host's to scroll). While its chunk, or a lazy block in it,
/// lays nothing out (far from the viewport: `content-visibility: auto`),
/// the box standing in for it instead (viewport px): where the host scrolls
/// to, the occurrence marked once laid out there.
pub(crate) fn reveal_hit(
	cx: &mut Cx<'_>,
	node: &Node,
	m: &Mounted,
	query: &crate::find::Query,
	nth: usize,
) -> Option<Result<(NodeId, usize), gfx::Rect>> {
	let byte = query
		.find_in(Props(node.props()).str("text")?)
		.nth(nth)?
		.start;
	let state = m.get::<MdState>()?;
	let at = state
		.chunks
		.iter()
		.position(|chunk| byte >= chunk.start && byte < chunk.start + chunk.src.len())?;
	let chunk = &state.chunks[at];
	// A repeat on a rail never shows: its step's head, the same words up to
	// the occurrence, stands in for it. A view draws its chunk past the cut.
	let shown = state.rail.step_of(at).map_or(at, |(_, words)| words);
	let view = state.chunks[shown].view.as_ref()?;
	let local = (byte - chunk.start).saturating_sub(chunk.cut);
	let (range, target) = view
		.source_row(local)
		.unwrap_or((0..chunk.src.len(), view.root));
	let skipped = query
		.find_in(&state.source[..chunk.start + chunk.cut + range.start])
		.count();
	// The nearest box around the target: a code line is an inline span.
	let el = view.source_element(cx.ui, local);
	if let Some(el) = el {
		cx.ui
			.scroll_into_view_within(el, cx.st.regions[0], ScrollBlock::Nearest);
	}
	let standing_in = cx
		.ui
		.inclusive_ancestors(el.unwrap_or(target))
		.take_while(|&n| n != m.el)
		.filter(|&n| cx.ui.skips_contents(n))
		.last();
	if let Some(away) = standing_in {
		return Some(Err(cx.ui.rect(away).raw()));
	}
	Some(Ok((target, nth.saturating_sub(skipped))))
}

/// The viewport boxes of the text drawn from occurrence `nth` of `query` in
/// drawn `md` node `m`'s Markdown source, for one crossing markup, which the
/// drawn text does not hold; empty when it draws none (a link's URL).
pub(crate) fn hit_rects(
	ui: &Document,
	m: &Mounted,
	query: &crate::find::Query,
	nth: usize,
) -> Vec<gfx::Rect> {
	let rects = || {
		let hit = query.find_in(source(m)?).nth(nth)?;
		let (from, to) = text_span(ui, m, hit.start, hit.end)?;
		// Markup alone has its ends the wrong way round, on the texts beside it.
		source_span(ui, m, from, to)?;
		Some(ui.text_rects(from, to).into_vec())
	};
	rects().unwrap_or_default()
}

/// Opens the folded step of thought body `id`'s [`rail`] that holds
/// occurrence `nth` of `query`, for find to show it; true when it opened one.
pub(crate) fn open_hit(cx: &mut Cx<'_>, id: &str, query: &crate::find::Query, nth: usize) -> bool {
	let folded = cx
		.st
		.nodes
		.get(id)
		.and_then(|m| m.get::<MdState>())
		.and_then(|s| {
			let byte = query.find_in(&s.source).nth(nth)?.start;
			let at = s
				.chunks
				.iter()
				.position(|chunk| byte >= chunk.start && byte < chunk.start + chunk.src.len())?;
			let (step, _) = s.rail.step_of(at)?;
			(!s.rail.is_open(cx.ui, step)).then_some(step)
		});
	let Some(step) = folded else {
		return false;
	};
	rail::set_open(cx.st, cx.ui, id, step, true);
	true
}

/// Hides the runs of node `id` (still in the document) as it unmounts.
pub fn unmount(_ui: &mut Document, st: &mut State, id: Option<&str>, m: &mut Mounted) {
	if let Some(s) = m.get::<MdState>() {
		for chunk in &s.chunks {
			forget_hosts(st, &chunk.hosts);
		}
	}
	if let Some(id) = id {
		st.resources.runs.hide(id, None);
	}
}

fn forget_hosts(st: &mut State, hosts: &MarkHosts) {
	for (host, _) in hosts.borrow_mut().drain(..) {
		st.chrome.hover.forget(host);
	}
}

/// The markdown of the block (top-level chunk) of drawn `md` node `m` that
/// element `el` is in, with the mermaid or SVG figure, table and formula
/// (kit's `data-tex`) `el` is in; `None` when `el` is in none of them.
pub fn block_of(ui: &Document, m: &Mounted, el: NodeId) -> Option<MarkdownAt> {
	let inside = |root: NodeId| ui.inclusive_ancestors(el).any(|n| n == root);
	let state = m.get::<MdState>()?;
	let chunk = state
		.chunks
		.iter()
		.find(|c| c.view.as_ref().is_some_and(|view| inside(view.root)))?;
	let view = chunk.view.as_ref()?;
	let diagram = view
		.figures
		.iter()
		.find(|f| inside(f.el))
		.map(|f| f.source.to_string());
	let tex = ui
		.inclusive_ancestors(el)
		.find_map(|n| ui.attr(n, "data-tex")?.text().map(Cow::into_owned));
	let table = ui
		.inclusive_ancestors(el)
		.find(|&n| ui.node(n).tag() == Some(Tag::Table))
		.and_then(|table| {
			let opts = state.body.options(state.links);
			copied_table(ui, view.root, table, &chunk.src, opts, &state.defs)
		});
	let figure = stencil_diagram_view::figure::source_at(ui, el)
		.zip(stencil_diagram_view::figure::palette_at(ui, el))
		.filter(|_| inside(view.root));
	let markdown = chunk.src.trim_end().to_owned();
	Some(MarkdownAt { root: view.root, markdown, diagram, figure, table, tex })
}

/// The clipboard flavors of rendered `table` in the chunk drawn from `src`
/// into `root`: the table parsed with `opts` at the same place among the
/// chunk's tables (in tree order, nested ones included).
fn copied_table(
	ui: &Document,
	root: NodeId,
	table: NodeId,
	src: &str,
	opts: Options,
	defs: &Definitions,
) -> Option<CopiedTable> {
	let mut index = 0;
	let mut stack = vec![root];
	loop {
		let node = stack.pop()?;
		if node == table {
			break;
		}
		if ui.node(node).tag() == Some(Tag::Table) {
			index += 1;
		}
		stack.extend(ui.children(node).iter().rev());
	}
	let doc = stencil_markdown::parse_with(src, &opts, defs);
	let mut tables = Vec::new();
	tables_in(&doc.blocks, &mut tables);
	let found = *tables.get(index)?;
	let Block::Table { head, rows, .. } = found else {
		return None;
	};
	Some(CopiedTable {
		text: stencil_markdown::tsv::table(head, rows),
		html: stencil_markdown::html::render_block(found),
	})
}

/// Appends the tables among `blocks` (nested ones included) in source
/// order.
fn tables_in<'d, 'a>(blocks: &'d [Block<'a>], out: &mut Vec<&'d Block<'a>>) {
	for b in blocks {
		match b {
			Block::Table { .. } => out.push(b),
			Block::Callout { blocks, .. } | Block::Details { blocks, .. } | Block::Quote(blocks) => {
				tables_in(blocks, out);
			},
			Block::Tabs(panes) | Block::Columns(panes) => {
				for pane in panes {
					tables_in(&pane.blocks, out);
				}
			},
			Block::List { items, .. } => {
				for item in items {
					tables_in(&item.blocks, out);
				}
			},
			_ => {},
		}
	}
}

/// Draws marked runs, keeping each card's hit target local to its inline run.
fn marked_spans(
	ui: &mut Document,
	el: NodeId,
	spans: Vec<(Span, Option<&Mark>)>,
	linked: bool,
	hosts: &MarkHosts,
) {
	let mut run = Vec::new();
	for (span, mark) in spans {
		let Some(mark) =
			mark.filter(|m| m.part.is_some() || m.expansion.is_some() || m.leading_icon.is_some())
		else {
			run.push(span);
			continue;
		};
		prose_spans(ui, el, std::mem::take(&mut run), linked);
		let start = ui.children(el).len();
		let icon = mark.leading_icon.as_deref().and_then(crate::icons::named);
		if let Some(id) = span.href.as_deref().and_then(fleet_ref) {
			fleet_chip(ui, el, &span, id, icon);
		} else if linked {
			text::append_with_icon(ui, el, std::slice::from_ref(&span), icon);
		} else {
			text::append_with_icon(ui, el, &with_files(vec![span]), icon);
		}
		let chip = match ui.children(el).get(start..) {
			Some(&[only]) if !ui.node(only).is_text() => only,
			Some(children) if !children.is_empty() => {
				// A plain or icon-split mark needs one inline box for its whole
				// hit area.
				let count = children.len();
				let chip = ui.create(Tag::Span);
				ui.append(el, chip);
				for _ in 0..count {
					let child = ui.children(el)[start];
					ui.append(chip, child);
				}
				chip
			},
			_ => continue,
		};
		if let Some(part) = &mark.part {
			hosts.borrow_mut().push((chip, part.clone()));
		}
		if let Some(text) = &mark.expansion {
			ui.add_class(chip, "sf-pasted");
			ui.set_attr(chip, "role", "button");
			ui.set_state(chip, Pasted(Rc::clone(text)));
		}
	}
	prose_spans(ui, el, run, linked);
}

/// Draws prose `spans` into `el`: fleet mentions as chips ([`fleet_chip`]),
/// the rest as text with the file paths in it linked unless the prose is
/// inside a link already.
fn prose_spans(ui: &mut Document, el: NodeId, spans: Vec<Span>, linked: bool) {
	fn fleet(s: &Span) -> Option<&str> {
		s.href.as_deref().and_then(fleet_ref)
	}
	let flush = |ui: &mut Document, run: Vec<Span>| {
		if linked {
			text::append(ui, el, &run);
		} else {
			text::append(ui, el, &with_files(run));
		}
	};
	if !spans.iter().any(|s| fleet(s).is_some()) {
		flush(ui, spans);
		return;
	}
	let mut run = Vec::new();
	for span in spans {
		match fleet(&span) {
			Some(id) => {
				let id = id.to_owned();
				flush(ui, std::mem::take(&mut run));
				fleet_chip(ui, el, &span, &id, None);
			},
			None => run.push(span),
		}
	}
	flush(ui, run);
}

/// The fleet item a mention's `href` names: the id after `agent://` or
/// `job://`; `None` for any other link.
pub fn fleet_ref(href: &str) -> Option<&str> {
	href
		.strip_prefix("agent://")
		.or_else(|| href.strip_prefix("job://"))
		.filter(|id| !id.is_empty())
}

/// Draws fleet mention `span` of item `id` into `parent` as a chip: the
/// state's glyph, then the text, in the state's color, titled with the
/// name, its state and what a click does.
fn fleet_chip(
	ui: &mut Document,
	parent: NodeId,
	span: &Span,
	id: &str,
	icon: Option<tern_icons::Icon>,
) {
	let chip = ui.create(Tag::Span);
	ui.add_class(chip, "sf-fleet");
	ui.set_attr(chip, "data-fleet", id.to_owned());
	ui.set_attr(chip, "role", "button");
	let status = span.status.as_deref().and_then(Status::known);
	if let Some(status) = status {
		ui.set_attr(chip, "data-status", status.name());
		fleet::glyph(ui, chip, status);
		ui.set_attr(
			chip,
			"title",
			tr!("md.fleet_chip", name = span.t.as_str(), state = status.word()),
		);
	} else {
		ui.set_attr(chip, "title", tr!("md.fleet_chip_bare", name = span.t.as_str()));
	}
	let label = text::append_leading_icon(ui, chip, &span.t, icon);
	if !label.is_empty() {
		ui.append_text(chip, label);
	}
	ui.append(parent, chip);
}

/// Split text when a mark occurs. Earliest match wins; longer wins a tie.
/// Identical labels use the first mark, including its part card.
fn marked<'a>(prose: &str, marks: &'a [Mark]) -> Option<Vec<(Span, Option<&'a Mark>)>> {
	let mut out = Vec::new();
	let mut rest = prose;
	loop {
		let next = marks
			.iter()
			.filter(|m| !m.span.t.is_empty())
			.filter_map(|m| rest.find(m.span.t.as_str()).map(|at| (at, m)))
			.min_by_key(|&(at, m)| (at, std::cmp::Reverse(m.span.t.len())));
		let Some((at, mark)) = next else { break };
		if at > 0 {
			out.push((Span::plain(&rest[..at]), None));
		}
		out.push((mark.span.clone(), Some(mark)));
		rest = &rest[at + mark.span.t.len()..];
	}
	if out.is_empty() {
		return None;
	}
	if !rest.is_empty() {
		out.push((Span::plain(rest), None));
	}
	Some(out)
}

/// Stands in for a Markdown footnote reference's `[^` in the source the
/// view parses (a private-use char, the same 3 bytes as `[^` plus `]`, so
/// source offsets hold); the prose hook draws it as a citation chip.
const FOOTNOTE: char = '\u{E000}';

/// `src` with each footnote reference `[^n]` (1–3 digits) written as
/// [`FOOTNOTE`] and `n`, which the parser keeps as one text run.
fn footnote_marks(src: &str) -> Cow<'_, str> {
	if !src.contains("[^") {
		return Cow::Borrowed(src);
	}
	let mut out = String::with_capacity(src.len());
	let mut rest = src;
	while let Some(at) = rest.find("[^") {
		out.push_str(&rest[..at]);
		let tail = &rest[at + 2..];
		let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
		if (1..=3).contains(&digits) && tail.as_bytes().get(digits) == Some(&b']') {
			out.push(FOOTNOTE);
			out.push_str(&tail[..digits]);
			rest = &tail[digits + 1..];
		} else {
			out.push_str("[^");
			rest = tail;
		}
	}
	out.push_str(rest);
	Cow::Owned(out)
}

/// `prose` split into plain runs and footnote numbers ([`footnote_marks`]).
fn footnote_runs(mut prose: &str) -> impl Iterator<Item = (&str, Option<&str>)> {
	std::iter::from_fn(move || {
		if prose.is_empty() {
			return None;
		}
		if let Some(tail) = prose.strip_prefix(FOOTNOTE) {
			let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
			let (note, rest) = tail.split_at(digits);
			prose = rest;
			Some(("", Some(note)))
		} else {
			let (run, rest) = prose.split_at(prose.find(FOOTNOTE).unwrap_or(prose.len()));
			prose = rest;
			Some((run, None))
		}
	})
}

/// Draws footnote `n` as a superscript citation chip (`span.sf-fnref`,
/// cite.css) with its number.
fn footnote_ref(ui: &mut Document, parent: NodeId, n: &str) {
	let el = ui.create(Tag::Span);
	ui.add_class(el, "sf-fnref");
	ui.set_attr(el, "title", tr!("md.source_number", number = n));
	ui.append_text(el, n);
	ui.append(parent, el);
}

/// Whether `text` may hold a path [`pathlink::names_file`] takes. Avoid
/// reading its characters when it cannot contain a file reference.
fn may_name_file(text: &str) -> bool {
	if text.contains('.') {
		text.contains(['/', '\\', ':', '#', '(', '"'])
	} else {
		text.contains(['/', '\\']) && text.contains([':', '#', '(', '"'])
	}
}

/// `spans` (prose) with the file paths in their plain runs
/// ([`pathlink::files`]) drawn as `path` spans linked to them.
fn with_files(spans: Vec<Span>) -> Vec<Span> {
	let plain = |s: &Span| s.s.is_empty() && s.fx.is_empty() && s.href.is_none();
	if !spans.iter().any(|s| plain(s) && may_name_file(&s.t)) {
		return spans;
	}
	let mut out = Vec::with_capacity(spans.len() + 2);
	for span in spans {
		if !plain(&span) || !may_name_file(&span.t) {
			out.push(span);
			continue;
		}
		let chars: Vec<char> = span.t.chars().collect();
		let files = pathlink::files(&chars);
		if files.is_empty() {
			out.push(span);
			continue;
		}
		let mut at = 0;
		for found in files {
			if found.span.start > at {
				out.push(Span { t: chars[at..found.span.start].iter().collect(), ..Span::default() });
			}
			at = found.span.end;
			out.push(file_span(&chars, &found));
		}
		if at < chars.len() {
			out.push(Span { t: chars[at..].iter().collect(), ..Span::default() });
		}
	}
	out
}

/// The spans a code span is when it is a link as a whole: a web address, or
/// a file path ([`code_file`]).
fn code_link(code: &str) -> Option<Vec<Span>> {
	match stencil_term::web_url(code) {
		Some(url) => {
			Some(vec![Span { t: code.to_owned(), href: Some(url.into_owned()), ..Span::default() }])
		},
		None => code_file(code),
	}
}

/// The spans a code span is when it is a file path as a whole: the `path`
/// span, after a mention's `@` as written (`@src/a.rs`).
fn code_file(code: &str) -> Option<Vec<Span>> {
	if !may_name_file(code) {
		return None;
	}
	let chars: Vec<char> = code.chars().collect();
	let found = pathlink::whole(&chars).filter(|found| pathlink::names_file(&chars, found))?;
	let mut spans = Vec::with_capacity(2);
	if found.span.start > 0 {
		spans.push(Span::plain(&chars[..found.span.start].iter().collect::<String>()));
	}
	spans.push(file_span(&chars, &found));
	Some(spans)
}

/// The path `found` in `chars` as written, a `path` span linked to it.
///
/// The link is the path with shell-escaped spaces decoded (`%` and `#`
/// URL-encoded), plus its position as a fragment: `#L12`, `#L12C4` or
/// `#L10-L20`, which the host opens at that line.
fn file_span(chars: &[char], found: &Found) -> Span {
	let mut href = String::with_capacity(found.path.len() + 12);
	for c in found.path_chars(chars) {
		match c {
			'%' => href.push_str("%25"),
			'#' => href.push_str("%23"),
			c => href.push(c),
		}
	}
	if let Some(line) = found.line {
		let _ = write!(href, "#L{line}");
		if let Some(col) = found.col {
			let _ = write!(href, "C{col}");
		} else if let Some(end) = found.end {
			let _ = write!(href, "-L{end}");
		}
	}
	Span {
		t:      chars[found.span.clone()].iter().collect(),
		s:      String::from("path"),
		fx:     String::new(),
		href:   Some(href),
		title:  None,
		cite:   Vec::new(),
		status: None,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// What prose draws as: plain text as written, a file as `[text →
	/// href]`.
	fn drawn(prose: &str) -> String {
		with_files(vec![Span::plain(prose)])
			.iter()
			.map(|s| match &s.href {
				Some(href) => format!("[{} → {href}]", s.t),
				None => s.t.clone(),
			})
			.collect()
	}

	#[test]
	fn prose_paths_link_to_their_file_and_line() {
		assert_eq!(
			drawn("See crates/x/y.rs:10-20, src/a.ts#L4 and ./b.md:3:7."),
			"See [crates/x/y.rs:10-20 → crates/x/y.rs#L10-L20], [src/a.ts#L4 → src/a.ts#L4] and \
			 [./b.md:3:7 → ./b.md#L3C7]."
		);
		// `%` and `#` in a path are escaped in the link, not read as a position.
		assert_eq!(drawn("open a/100%.md now"), "open [a/100%.md → a/100%25.md] now");
		// A mention's `@` stays out of the link.
		assert_eq!(drawn("tell @src/a.rs"), "tell @[src/a.rs → src/a.rs]");
		assert_eq!(
			drawn("See build/Makefile:3–7."),
			"See [build/Makefile:3–7 → build/Makefile#L3-L7]."
		);
		// Words that are not files stay as written.
		for not in ["call ui.now or app.render", "and/or TCP/IP", "https://x.io/a.html", "v1.2/3"] {
			assert_eq!(drawn(not), not);
		}
	}

	#[test]
	fn a_code_span_links_only_when_it_is_a_file_path() {
		let href = |code: &str| code_file(code).and_then(|s| s.last()?.href.clone());
		assert_eq!(href("src/lib.rs:30-34").as_deref(), Some("src/lib.rs#L30-L34"));
		// A mention's `@` stays as written, out of the link.
		let mention = code_file("@crates/edit/a.lark").expect("a path");
		assert_eq!(mention[0], Span::plain("@"));
		assert_eq!(mention[1].href.as_deref(), Some("crates/edit/a.lark"));
		assert_eq!(href("app/(auth)/page.tsx:4").as_deref(), Some("app/(auth)/page.tsx#L4"));
		assert_eq!(href("a#b/c.rs").as_deref(), Some("a%23b/c.rs"));
		for not in ["cargo test", "ui.now", "Vec::new", "src/*.rs", "crates/app"] {
			assert_eq!(href(not), None, "{not:?}");
		}
	}

	#[test]
	fn marks_take_the_earliest_then_longest_match() {
		let mark = |t: &str, part: Option<&str>| Mark {
			span: Span { t: t.into(), s: "accent strong".into(), ..Span::default() },
			part: part.map(str::to_owned),
			..Mark::default()
		};
		let marks = [mark("#1", None), mark("#12", Some("marks.1")), mark("", None)];
		assert_eq!(marked("see #12 and #1.", &marks).unwrap(), [
			(Span::plain("see "), None),
			(marks[1].span.clone(), Some(&marks[1])),
			(Span::plain(" and "), None),
			(marks[0].span.clone(), Some(&marks[0])),
			(Span::plain("."), None),
		]);
		assert!(marked("plain", &marks).is_none());
		assert_eq!(marked("#1#1", &marks).unwrap(), [
			(marks[0].span.clone(), Some(&marks[0])),
			(marks[0].span.clone(), Some(&marks[0])),
		]);
	}

	/// A window and the way to send its surface a frame of ops, drawn at once.
	fn surface() -> (Document, impl FnMut(&mut Document, serde_json::Value)) {
		use stencil_math::Size;
		use stencil_term::{Config, Screen, Surfaces};

		use crate::view::{
			Chat, ChatWidth, DESIGN_FONT, Env, Hosts, Intro, Place, TAB_WIDTH, Tags, View,
		};

		fn make_env(surfaces: &Surfaces, now: f64) -> Env<'_> {
			Env {
				surfaces,
				dark: false,
				reduce_motion: true,
				font: DESIGN_FONT,
				ui_font: DESIGN_FONT,
				cell: Size::new(8.0, 17.0),
				advance: 8.0,
				now,
				visible: true,
				sized_headings: false,
				theme_markdown: false,
				split_diffs: false,
				plain_ask: false,
				tab_width: TAB_WIDTH,
				fold_work: false,
				fold_finished: false,
				expand_thoughts: false,
				thought_lines: 1,
				wrap_code: false,
				chat: Chat::default(),
				focused: true,
				fold_unfocused: false,
				window_focused: true,
				phone: false,
				compact: false,
				caption: Default::default(),
				place: Place::default(),
				dir: "",
				tags: Tags::default(),
				chat_width: ChatWidth::default(),
				times: crate::MessageTimes::default(),
				intro: Intro::default(),
				settings_window: false,
				native_editing: true,
				markdown_composer: false,
				plain_links: false,
				run_code: false,
				native_output: true,
				images: None,
				images_version: 0,
				attach: false,
				draft_editor: false,
				web: None,
			}
		}

		let mut ui = Document::new();
		ui.set_viewport(800.0, 600.0, 1.0);
		ui.set_lazy(false);
		let body = ui.body();
		let mut make_host = || {
			let el = ui.create(Tag::Div);
			ui.append(body, el);
			el
		};
		let hosts = Hosts { main: make_host(), dock: make_host(), layer: make_host() };
		let mut view = View::mount(&mut ui, hosts);
		let mut screen = Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
		screen.feed(b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\"}\x1b\\");
		let mut seq = 0u64;
		let send = move |ui: &mut Document, ops: serde_json::Value| {
			seq += 1;
			let frame = serde_json::json!({"sf": "s1", "s": seq, "ops": ops});
			screen.feed(format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
			let surfaces = screen.surfaces();
			let surface = surfaces.active_inline().unwrap();
			let now = ui.now;
			let env = make_env(surfaces, now);
			view.sync(ui, surface, &env);
			ui.update(now);
			view.fit(ui, surface, &env);
		};
		(ui, send)
	}

	/// The frame mounting `main` around the streaming `md` node `m`.
	fn streaming(text: &str) -> serde_json::Value {
		serde_json::json!([["add", "main", "s1", null, {
			"id": "main",
			"k": "col",
			"c": [{"id": "m", "k": "md", "p": {"text": text, "cwd": "sub", "stream": true}}],
		}]])
	}

	#[test]
	fn a_line_being_written_leaves_the_block_before_it_in_place() {
		let code = "```rust\nfn main() {}\n```\n\n";
		let (mut ui, mut send) = surface();
		send(&mut ui, streaming(&format!("{code}It")));
		let pre = ui.query_all("pre").unwrap();
		assert_eq!(pre.len(), 1);
		for text in ["It prints", "It prints nothing"] {
			send(&mut ui, serde_json::json!([["set", "m", {"text": format!("{code}{text}")}]]));
			assert_eq!(ui.query_all("pre").unwrap(), pre, "{text}");
			assert!(ui.text_content(ui.body()).contains(text), "{text}");
		}
	}

	#[test]
	fn relative_cwd_links_are_not_double_rebased_across_streaming_appends() {
		use serde_json::json;

		let (mut ui, mut send) = surface();
		let link_hrefs = |ui: &Document| -> Vec<String> {
			ui.query_all("a[href]")
				.unwrap()
				.into_iter()
				.filter_map(|el| ui.attr(el, "href")?.text().map(Cow::into_owned))
				.collect()
		};
		let path_hrefs = |ui: &Document| -> Vec<String> {
			ui.query_all(".sf-link[data-href]")
				.unwrap()
				.into_iter()
				.filter_map(|el| ui.attr(el, "data-href")?.text().map(Cow::into_owned))
				.collect()
		};

		send(&mut ui, streaming("See [first](a.rs) and dir/one.rs\n\nSecond"));
		assert_eq!(link_hrefs(&ui), ["sub/a.rs"]);
		assert_eq!(path_hrefs(&ui), ["sub/dir/one.rs"]);

		send(
			&mut ui,
			json!([["set", "m", {
				"text": "See [first](a.rs) and dir/one.rs\n\nSecond line",
			}]]),
		);
		assert_eq!(link_hrefs(&ui), ["sub/a.rs"]);
		assert_eq!(path_hrefs(&ui), ["sub/dir/one.rs"]);

		send(
			&mut ui,
			json!([["set", "m", {
				"text": "See [first](a.rs) and dir/one.rs\n\nSecond line\n\nThird [second](b.rs)\n",
			}]]),
		);
		assert_eq!(link_hrefs(&ui), ["sub/a.rs", "sub/b.rs"]);
		assert_eq!(path_hrefs(&ui), ["sub/dir/one.rs"]);

		send(&mut ui, json!([["set", "m", {"stream": false}]]));
		assert_eq!(link_hrefs(&ui), ["sub/a.rs", "sub/b.rs"]);
		assert_eq!(path_hrefs(&ui), ["sub/dir/one.rs"]);
	}
}
