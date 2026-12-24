//! Markdown text → document tree.
//!
//! This crate's own parser ([`parse_mapped`]) reads the text; its tree and
//! [`SourceMap`] (one [`BlockSpan`] per block and list item, in pre-order)
//! are walked together, so every node gets its markup (bullet, fence,
//! setext underline) and its source (see the module docs) from the spans.
//!
//! The rich blocks of the directive syntax (`:::` callouts, folds, tab and
//! column groups) and titled `> [!KIND] Title` callouts have no node of their
//! own: each is an opaque HTML block of its source, which edits as text and
//! writes back byte for byte.

use std::{ops::Range, sync::Arc};

use super::{Style, blank_line, line_end, line_start, next_line, prev_line};
use crate::{
	Block, BlockKind, BlockSpan, Cell, Definitions, Inline, Math, Options, SourceMap,
	edit::model::{Attrs, Fence, Fragment, Image, Mark, MarkSet, MarkType, Node, NodeType},
	markup, parse_mapped,
	tag::HtmlBlock,
};

/// How the editor parses: as CommonMark, but keeping the spaces that end a
/// paragraph's or heading's lines as text (a typed space stays where it was
/// typed), as the old editor did.
pub const OPTIONS: Options = Options {
	skip_title:          false,
	skip_bare_locations: false,
	trailing_spaces:     true,
	breaks:              false,
	recover_svg:         false,
	math:                Math::On,
	schemes:             crate::Schemes::NONE,
};

/// A parsed document.
#[derive(Clone, Debug)]
pub struct Parsed {
	/// The document.
	pub doc:    Node,
	/// The source span of each top-level child of [`Self::doc`], in order:
	/// from its first line's start (its indentation included, but for an
	/// ATX heading's) to the end of its last line, without the line ending. An
	/// empty paragraph's span is its empty line (`at..at`). The bytes
	/// between spans are separators (blank lines, link reference
	/// definitions) the tree does not hold.
	pub blocks: Vec<Range<usize>>,
	/// The document's conventions.
	pub style:  Style,
}

/// Parses Markdown `src` into a document.
pub fn parse(src: &str) -> Parsed {
	let _span = tracing::trace_span!("markdown_edit_parse", bytes = src.len()).entered();
	let mut style = Style::default();
	let (mut nodes, mut blocks, _) =
		part(src, &Definitions::default(), (true, true), Some(&mut style), None);
	style.endings(src);
	if nodes.is_empty() {
		// An empty (or blank) document is one empty paragraph.
		nodes.push(empty_paragraph());
		blocks.push(0..0);
	}
	let doc = NodeType::Doc.create(None, Fragment::from_vec(nodes), MarkSet::none());
	Parsed { doc, blocks, style }
}

/// The top-level nodes of `src` and their spans (relative to `src`), a
/// region of a larger document: it starts at a line start (a chunk start
/// or the document's start, `doc_start`) and ends at a chunk start or the
/// document's end (`doc_end`). The nodes are what [`parse`] gives for
/// these blocks of the whole document: front matter is read only at the
/// document's start, the region's last line is followed by a non-blank
/// line unless it ends the document, and reference links resolve against
/// the whole document's `defs`. An empty region has no nodes.
pub(super) fn parse_part(
	src: &str,
	defs: &Definitions,
	doc_start: bool,
	doc_end: bool,
) -> (Vec<Node>, Vec<Range<usize>>) {
	let (nodes, blocks, _) = part(src, defs, (doc_start, doc_end), None, None);
	(nodes, blocks)
}

/// Where a textblock of [`parse_anchored`] comes from in its source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Anchor {
	/// Built from leaf `map.blocks[i]` of the parse's source map (its runs;
	/// a mermaid or SVG fence is one atom run).
	Leaf(usize),
	/// A table cell or header: its trimmed source (an empty range at its
	/// row's end when the row lacks the cell).
	Cell(Range<usize>),
	/// A synthesized empty paragraph: the end of the line it is written on
	/// (its caret stop).
	Empty(usize),
}

/// [`parse_part`] of a region that does not start the document, read as
/// ending it (`doc_end`), with the parse's [`SourceMap`] (offsets relative to
/// `src`) and one [`Anchor`] per textblock of the nodes (paragraphs, empty
/// ones included, headings, code blocks, table headers and cells), in
/// document pre-order.
pub(super) fn parse_anchored(src: &str, defs: &Definitions) -> (Vec<Node>, SourceMap, Vec<Anchor>) {
	let mut anchors = Vec::new();
	let (nodes, _, map) = part(src, defs, (false, true), None, Some(&mut anchors));
	(nodes, map, anchors)
}

/// [`parse_part`] (`edges`: whether the region starts and ends the
/// document), also scanning the region's conventions into `style` and
/// recording the textblocks' [`Anchor`]s into `anchors` (front matter has
/// none: anchored regions do not start the document).
fn part(
	src: &str,
	defs: &Definitions,
	(doc_start, doc_end): (bool, bool),
	style: Option<&mut Style>,
	mut anchors: Option<&mut Vec<Anchor>>,
) -> (Vec<Node>, Vec<Range<usize>>, SourceMap) {
	let mut top: Vec<(Node, Range<usize>, usize)> = Vec::new();
	let base = match front_matter(src).filter(|_| doc_start) {
		Some(fm) => {
			let text = src[fm.body].replace("\r\n", "\n");
			let content = if text.is_empty() {
				Fragment::empty()
			} else {
				Fragment::from_node(Node::text_node(text, MarkSet::none()))
			};
			let node = NodeType::FrontMatter.create(None, content, MarkSet::none());
			top.push((node.with_source(Arc::from(&src[..fm.end])), 0..fm.end, 0));
			fm.rest
		},
		None => 0,
	};
	let rest = &src[base..];
	let (tree, map) = parse_mapped(rest, &OPTIONS, defs);
	if let Some(style) = style {
		*style = Style::scan(rest, &map);
	}
	let mut builder = Builder {
		src:     rest,
		map:     &map,
		next:    0,
		anchors: anchors.is_some().then(Vec::new),
	};
	let mut stack = Vec::new();
	for block in &tree.blocks {
		let before = builder.anchored();
		let (node, span) = builder.block(block, &mut stack);
		let count = builder.anchored() - before;
		top.push((node, span.start + base..span.end + base, count));
	}
	let spans: Vec<Range<usize>> = top.iter().map(|(_, s, _)| s.clone()).collect();
	let gaps = gaps(src, &spans, doc_end);
	let mut nodes = Vec::with_capacity(top.len() + gaps.len());
	let mut blocks = Vec::with_capacity(top.len() + gaps.len());
	let built = builder.anchors.take().unwrap_or_default();
	let mut built = built.into_iter();
	let mut gaps = gaps.into_iter().peekable();
	for (node, span, count) in top {
		while let Some(at) = gaps.next_if(|&at| at < span.start) {
			nodes.push(empty_paragraph());
			blocks.push(at..at);
			if let Some(out) = anchors.as_deref_mut() {
				out.push(Anchor::Empty(at));
			}
		}
		nodes.push(node);
		blocks.push(span);
		if let Some(out) = anchors.as_deref_mut() {
			out.extend(built.by_ref().take(count));
		}
	}
	for at in gaps {
		nodes.push(empty_paragraph());
		blocks.push(at..at);
		if let Some(out) = anchors.as_deref_mut() {
			out.push(Anchor::Empty(at));
		}
	}
	(nodes, blocks, map)
}

/// An empty paragraph (written as an empty line).
fn empty_paragraph() -> Node {
	NodeType::Paragraph
		.create(None, Fragment::empty(), MarkSet::none())
		.with_source(Arc::from(""))
}

/// YAML front matter opening a document.
pub(super) struct FrontMatter {
	/// The YAML between the fence lines.
	pub(super) body: Range<usize>,
	/// The end of the closing fence line (before its line ending).
	pub(super) end:  usize,
	/// Where the document after it starts.
	pub(super) rest: usize,
}

/// The YAML front matter opening `src`: a `---` line, the YAML, a `---` or
/// `...` line, as Jekyll, Hugo and Obsidian write it (the old editor's
/// `chunks::front_matter`). Front matter holding a backtick or tilde fence
/// line is not read as such.
pub(super) fn front_matter(src: &str) -> Option<FrontMatter> {
	let first = src.find('\n')?;
	if src[..first].trim_end_matches('\r') != "---" {
		return None;
	}
	let mut at = first + 1;
	while at < src.len() {
		let end = memchr::memchr(b'\n', &src.as_bytes()[at..]).map_or(src.len(), |k| at + k + 1);
		let line = src[at..end].trim_end_matches(['\n', '\r']);
		if line == "---" || line == "..." {
			let body = src[first + 1..at]
				.trim_end_matches('\n')
				.trim_end_matches('\r');
			return Some(FrontMatter {
				body: first + 1..first + 1 + body.len(),
				end:  at + line.len(),
				rest: end,
			});
		}
		if line.starts_with("```") || line.starts_with("~~~") {
			return None;
		}
		at = end;
	}
	None
}

/// The empty paragraphs of the top level (the old editor's `ops::gaps`): the
/// starts of empty lines outside every block (`spans`, sorted) whose
/// neighbor lines are blank or the document's edges (`src`'s end is the
/// document's when `doc_end`; else a non-blank line follows it).
fn gaps(src: &str, spans: &[Range<usize>], doc_end: bool) -> Vec<usize> {
	let mut out = Vec::new();
	let mut span = 0;
	let mut at = 0;
	while at < src.len() {
		let next = next_line(src, at);
		while spans.get(span).is_some_and(|s| s.end < at) {
			span += 1;
		}
		if line_end(src, at) == at
			&& spans.get(span).is_none_or(|s| s.start > at)
			&& prev_line(src, at).is_none_or(|p| blank_line(src, p))
			&& (if next >= src.len() {
				doc_end
			} else {
				blank_line(src, next)
			}) {
			out.push(at);
		}
		at = next;
	}
	out
}

/// A container whose prefix continuation lines carry.
#[derive(Clone, Copy, Debug)]
enum Prefix {
	/// A quote or callout: `>` and one optional space.
	Quote,
	/// A list item: `cols` columns of indentation (on its marker line, the
	/// marker and its padding), from where the outer prefixes end.
	Indent {
		/// The item's content column, relative to its container's.
		cols:  usize,
		/// The start of the item's marker line.
		first: usize,
	},
}

/// Walks a parse's tree and source map together.
struct Builder<'s> {
	/// The parsed text.
	src:     &'s str,
	/// Its source map.
	map:     &'s SourceMap,
	/// The next block span to take.
	next:    usize,
	/// The textblocks' anchors, when recorded.
	anchors: Option<Vec<Anchor>>,
}

/// The column a tab at `col` advances to.
const fn tab_stop(col: usize) -> usize {
	(col / 4 + 1) * 4
}

/// A source map range as offsets.
const fn range(r: &Range<u32>) -> Range<usize> {
	r.start as usize..r.end as usize
}

impl<'s> Builder<'s> {
	/// The number of anchors recorded.
	fn anchored(&self) -> usize {
		self.anchors.as_ref().map_or_default(Vec::len)
	}

	/// Records `anchor` (when recording).
	fn anchor(&mut self, anchor: Anchor) {
		if let Some(a) = &mut self.anchors {
			a.push(anchor);
		}
	}

	/// Skips the source map's blocks inside block `at` (they follow it in
	/// pre-order).
	fn skip_inside(&mut self, at: usize) {
		let blocks = &self.map.blocks;
		while let Some(block) = blocks.get(self.next) {
			let mut parent = block.parent;
			while parent != BlockSpan::ROOT && parent as usize > at {
				parent = blocks[parent as usize].parent;
			}
			if parent as usize != at {
				break;
			}
			self.next += 1;
		}
	}

	/// The next block span (pre-order).
	fn take(&mut self) -> &'s BlockSpan {
		let span = self
			.map
			.blocks
			.get(self.next)
			.expect("the source map has a span for every block and list item");
		self.next += 1;
		span
	}

	/// Where the line starting at `ls` continues after the prefixes of
	/// `stack`, and that offset's column (where stripping stops when a
	/// prefix is missing: a lazy continuation line).
	fn strip(&self, ls: usize, stack: &[Prefix]) -> (usize, usize) {
		let b = self.src.as_bytes();
		let le = line_end(self.src, ls);
		let (mut at, mut col) = (ls, 0);
		for p in stack {
			match *p {
				Prefix::Quote => {
					let (mut k, mut c) = (at, col);
					while k < le && b[k] == b' ' && c - col < 3 {
						k += 1;
						c += 1;
					}
					if k >= le || b[k] != b'>' {
						return (at, col);
					}
					k += 1;
					c += 1;
					match b.get(k) {
						Some(b' ') if k < le => {
							k += 1;
							c += 1;
						},
						Some(b'\t') if k < le => {
							k += 1;
							c = tab_stop(c);
						},
						_ => {},
					}
					(at, col) = (k, c);
				},
				Prefix::Indent { cols, first } => {
					let goal = col + cols;
					if ls != first && self.src[at..le].trim().is_empty() {
						return (le, col);
					}
					while col < goal && at < le {
						match b[at] {
							b'\t' => col = tab_stop(col),
							b' ' => col += 1,
							_ if ls == first => col += 1,
							_ => return (at, col),
						}
						at += 1;
					}
				},
			}
		}
		(at, col)
	}

	/// The column of `at` on the line starting at `ls`.
	fn column(&self, ls: usize, at: usize) -> usize {
		self.src.as_bytes()[ls..at].iter().fold(
			0,
			|col, &b| {
				if b == b'\t' { tab_stop(col) } else { col + 1 }
			},
		)
	}

	/// A list item's content column relative to its container's, from its
	/// `marker` (CommonMark: the marker's indentation and width plus 1–4
	/// spaces of padding; one when more, or when nothing follows).
	fn content_cols(&self, marker: &Range<usize>, stack: &[Prefix]) -> usize {
		let ls = line_start(self.src, marker.start);
		let (_, outer) = self.strip(ls, stack);
		let at = self.column(ls, marker.start) - outer;
		let end = self.column(ls, marker.end);
		let le = line_end(self.src, marker.end);
		let after = &self.src[marker.end..le];
		let ws = after.len() - after.trim_start_matches([' ', '\t']).len();
		let spaces = self.column(ls, marker.end + ws) - end;
		let padding = if ws == after.len() || !(1..=4).contains(&spaces) {
			1
		} else {
			spaces
		};
		at + marker.len() + padding
	}

	/// Where a block starting at `start` starts with its indentation (when
	/// only spaces and tabs come between the prefixes of `stack` and it).
	fn lead(&self, start: usize, stack: &[Prefix]) -> usize {
		let (s0, _) = self.strip(line_start(self.src, start), stack);
		if s0 <= start && self.src[s0..start].bytes().all(|c| c == b' ' || c == b'\t') {
			s0
		} else {
			start
		}
	}

	/// The source of `span`: its lines without the prefixes of `stack` (the
	/// first line from its indentation when it keeps some), their line
	/// endings as written.
	fn source(&self, span: Range<usize>, stack: &[Prefix]) -> Arc<str> {
		let src = self.src;
		if span.is_empty() {
			return Arc::from("");
		}
		let mut ls = line_start(src, span.start);
		let mut at = self.lead(span.start, stack);
		let mut out = String::with_capacity(span.len());
		loop {
			let le = line_end(src, at);
			if le >= span.end {
				out.push_str(&src[at..span.end]);
				break;
			}
			let next = next_line(src, ls);
			out.push_str(&src[at..next]);
			if next >= src.len() {
				break;
			}
			ls = next;
			at = self.strip(ls, stack).0.max(ls);
		}
		Arc::from(out)
	}

	/// The node of `block` and its span.
	fn block(&mut self, block: &Block<'s>, stack: &mut Vec<Prefix>) -> (Node, Range<usize>) {
		let leaf = self.next;
		let bs = self.take();
		let opaque = match block {
			Block::Details { .. }
			| Block::Tabs(_)
			| Block::Columns(_)
			| Block::Cards(_)
			| Block::Steps { .. }
			| Block::Stats { .. }
			| Block::Tree { .. } => true,
			Block::Callout { title, .. } => {
				!title.is_empty() || self.src[range(&bs.span)].starts_with(':')
			},
			_ => false,
		};
		if opaque {
			// Its source, as an HTML block's: the blocks inside it are its text.
			self.skip_inside(leaf);
			self.anchor(Anchor::Leaf(leaf));
			let span = self.lead(bs.span.start as usize, stack)..bs.span.end as usize;
			let source = self.source(span.clone(), stack);
			return (html_block(&source).with_source(source), span);
		}
		if matches!(
			block,
			Block::Heading { .. }
				| Block::Code { .. }
				| Block::Mermaid { .. }
				| Block::Svg { .. }
				| Block::Diff { .. }
				| Block::Html(_)
		) {
			self.anchor(Anchor::Leaf(leaf));
		}
		let span = range(&bs.span);
		let atx = matches!(&bs.kind, BlockKind::Heading { marker, .. } if self.src[range(marker)].starts_with('#'));
		// An ATX heading's source starts after its `#`s: its indentation
		// stays outside its span.
		let span = if atx {
			span
		} else {
			self.lead(span.start, stack)..span.end
		};
		let node = match block {
			Block::Paragraph(content) => {
				let source = self.source(span.clone(), stack);
				if empty_math(&source) {
					NodeType::MathBlock.create(
						Some(Attrs::Tex(Arc::from(""))),
						Fragment::empty(),
						MarkSet::none(),
					)
				} else if html_paragraph(content, &source) {
					self.anchor(Anchor::Leaf(leaf));
					html_block(&source)
				} else {
					self.anchor(Anchor::Leaf(leaf));
					textblock(NodeType::Paragraph, Attrs::None, content).with_source(source)
				}
			},
			Block::Heading { level, content, .. } => self.heading(bs, *level, content, stack),
			Block::Code { text, .. }
			| Block::Mermaid { source: text, .. }
			| Block::Svg { source: text, .. }
			| Block::Diff { text, .. } => self.code(&span, text),
			Block::Math { tex } => NodeType::MathBlock.create(
				Some(Attrs::Tex(Arc::from(&**tex))),
				Fragment::empty(),
				MarkSet::none(),
			),
			Block::Html(html) => html_block(html),
			Block::Rule => {
				let ch = self.src[span.clone()]
					.trim_start()
					.bytes()
					.next()
					.filter(|c| matches!(c, b'-' | b'*' | b'_'))
					.unwrap_or(b'-');
				NodeType::HorizontalRule.create(
					Some(Attrs::Rule(ch)),
					Fragment::empty(),
					MarkSet::none(),
				)
			},
			Block::Table { align, head, rows } => self.table(bs, align, head, rows),
			Block::Quote(blocks) => {
				self.quote(NodeType::Blockquote, Attrs::None, &span, blocks, stack)
			},
			Block::Callout { kind, blocks, .. } => {
				self.quote(NodeType::Callout, Attrs::Callout(*kind), &span, blocks, stack)
			},
			Block::Details { .. }
			| Block::Tabs(_)
			| Block::Columns(_)
			| Block::Cards(_)
			| Block::Steps { .. }
			| Block::Stats { .. }
			| Block::Tree { .. } => unreachable!("directives are opaque"),
			Block::List { start, tight, items, .. } => self.list(&span, *start, *tight, items, stack),
		};
		let node = match node.kind() {
			NodeType::Paragraph | NodeType::Heading => node,
			_ => node.with_source(self.source(span.clone(), stack)),
		};
		(node, span)
	}

	/// A heading (ATX or setext, from its marker).
	fn heading(&self, bs: &BlockSpan, level: u8, content: &[Inline<'s>], stack: &[Prefix]) -> Node {
		let span = range(&bs.span);
		let marker = match &bs.kind {
			BlockKind::Heading { marker, .. } => range(marker),
			_ => span.start..span.start,
		};
		let setext = !self.src[marker.clone()].starts_with('#');
		let source = if setext {
			self.source(self.lead(span.start, stack)..span.end, stack)
		} else {
			Arc::from(&self.src[marker.end.min(span.end)..span.end])
		};
		textblock(NodeType::Heading, Attrs::Heading { level, setext }, content).with_source(source)
	}

	/// A code block over `span` holding `text`.
	fn code(&self, span: &Range<usize>, text: &str) -> Node {
		let line = &self.src[span.start..line_end(self.src, span.start)];
		let rest = line.trim_start_matches(' ');
		let indent = line.len() - rest.len();
		let fenced = match rest.as_bytes().first() {
			Some(&c @ (b'`' | b'~')) if indent < 4 => {
				let n = rest.bytes().take_while(|&b| b == c).count();
				(n >= 3).then(|| {
					let len = u8::try_from(n).unwrap_or(u8::MAX);
					let fence = if c == b'`' {
						Fence::Backtick(len)
					} else {
						Fence::Tilde(len)
					};
					(fence, rest[n..].trim())
				})
			},
			_ => None,
		};
		let (fence, info) = fenced.unwrap_or((Fence::Indented, ""));
		let content = if text.is_empty() {
			Fragment::empty()
		} else {
			Fragment::from_node(Node::text_node(text, MarkSet::none()))
		};
		NodeType::CodeBlock.create(
			Some(Attrs::Code { info: Arc::from(info), fence }),
			content,
			MarkSet::none(),
		)
	}

	/// A table; each cell keeps its source.
	fn table(
		&mut self,
		bs: &BlockSpan,
		align: &[crate::Align],
		head: &[Vec<Inline<'s>>],
		rows: &[Vec<Cell<'s>>],
	) -> Node {
		let lines: &[Range<u32>] = match &bs.kind {
			BlockKind::Table { rows } => rows,
			_ => &[],
		};
		let sources = |i: usize| -> Vec<&'s str> {
			lines
				.get(i)
				.map_or_default(|r| row_cells(&self.src[range(r)]))
		};
		let cell = |node: Node, sources: &[&str], i: usize| {
			node.with_source(Arc::from(sources.get(i).copied().unwrap_or("")))
		};
		if self.anchors.is_some() {
			let mut cells = Vec::new();
			for (r, n) in std::iter::once((0, head.len()))
				.chain(rows.iter().enumerate().map(|(r, c)| (r + 2, c.len())))
			{
				let row_end = lines.get(r).map_or_default(|l| l.end as usize);
				let src = sources(r);
				for i in 0..n {
					let at = src
						.get(i)
						.and_then(|c| crate::content::offset_in(self.src, c).map(|at| at..at + c.len()));
					cells.push(Anchor::Cell(at.unwrap_or(row_end..row_end)));
				}
			}
			for c in cells {
				self.anchor(c);
			}
		}
		let head_src = sources(0);
		let head_row: Vec<Node> = head
			.iter()
			.enumerate()
			.map(|(i, c)| cell(textblock(NodeType::TableHeader, Attrs::None, c), &head_src, i))
			.collect();
		let mut out = vec![row(head_row)];
		for (r, cells) in rows.iter().enumerate() {
			let src = sources(r + 2);
			let row_nodes: Vec<Node> = cells
				.iter()
				.enumerate()
				.map(|(i, c)| {
					let node = match c {
						Cell::Inline(content) => textblock(NodeType::TableCell, Attrs::None, content),
						Cell::Severity { text, .. } => NodeType::TableCell.create(
							None,
							Fragment::from_node(Node::text_node(*text, MarkSet::none())),
							MarkSet::none(),
						),
					};
					cell(node, &src, i)
				})
				.collect();
			out.push(row(row_nodes));
		}
		NodeType::Table.create(
			Some(Attrs::Table(Arc::from(align))),
			Fragment::from_vec(out),
			MarkSet::none(),
		)
	}

	/// A quote or callout holding `blocks`.
	fn quote(
		&mut self,
		kind: NodeType,
		attrs: Attrs,
		span: &Range<usize>,
		blocks: &[Block<'s>],
		stack: &mut Vec<Prefix>,
	) -> Node {
		stack.push(Prefix::Quote);
		let start = self.anchored();
		let kids = self.kids(blocks, stack);
		stack.pop();
		let mut kids = self.with_empties(span, kids, start, None);
		if kids.is_empty() {
			// Hollow: its caret stop ends its last line.
			kids.push(empty_paragraph());
			self.anchor(Anchor::Empty(line_end(self.src, span.end)));
		}
		kind.create(Some(attrs), Fragment::from_vec(kids), MarkSet::none())
	}

	/// A list.
	fn list(
		&mut self,
		span: &Range<usize>,
		start: Option<u64>,
		tight: bool,
		items: &[crate::ListItem<'s>],
		stack: &mut Vec<Prefix>,
	) -> Node {
		let mut nodes: Vec<Vec<Node>> = Vec::with_capacity(items.len());
		let mut spans: Vec<(Range<usize>, Option<usize>)> = Vec::with_capacity(items.len());
		let mut first_marker = None;
		let mut checked = Vec::with_capacity(items.len());
		let list_start = self.anchored();
		let mut ends = Vec::with_capacity(items.len());
		for item in items {
			let bs = self.take();
			let ispan = range(&bs.span);
			let marker = match &bs.kind {
				BlockKind::ListItem { marker, .. } => range(marker),
				_ => ispan.start..ispan.start,
			};
			first_marker.get_or_insert_with(|| marker.clone());
			let cols = self.content_cols(&marker, stack);
			stack.push(Prefix::Indent { cols, first: line_start(self.src, marker.start) });
			let start = self.anchored();
			let kids = self.kids(&item.blocks, stack);
			stack.pop();
			let col = kids
				.first()
				.map(|(_, s, _)| s.start - line_start(self.src, s.start));
			let first_line = line_start(self.src, ispan.start);
			let lead = kids.first().is_none_or(|(n, s, _)| {
				n.kind() != NodeType::Paragraph || line_start(self.src, s.start) > first_line
			});
			let lead = lead.then(|| line_end(self.src, first_line));
			nodes.push(self.with_empties(&ispan, kids, start, lead));
			ends.push(self.anchored());
			spans.push((ispan, col));
			checked.push(item.task);
		}
		let empties = self.list_empties(span, &spans);
		for &(owner, _) in &empties {
			nodes[owner].push(empty_paragraph());
		}
		if !empties.is_empty()
			&& let Some(anchors) = &mut self.anchors
		{
			// Each item's empty paragraphs follow its other textblocks.
			let tail = anchors.split_off(list_start);
			let mut at = list_start;
			for (i, &end) in ends.iter().enumerate() {
				anchors.extend_from_slice(&tail[at - list_start..end - list_start]);
				at = end;
				for &(_, le) in empties.iter().filter(|(o, _)| *o == i) {
					anchors.push(Anchor::Empty(le));
				}
			}
		}
		let marker = first_marker.map_or("-", |m| &self.src[m]);
		let attrs = match start {
			Some(n) => Attrs::OrderedList {
				start: u32::try_from(n).unwrap_or(u32::MAX),
				delim: if marker.ends_with(')') { b')' } else { b'.' },
				tight,
			},
			None => Attrs::BulletList { bullet: marker.bytes().next().unwrap_or(b'-'), tight },
		};
		let kind = if start.is_some() {
			NodeType::OrderedList
		} else {
			NodeType::BulletList
		};
		let items: Vec<Node> = nodes
			.into_iter()
			.zip(checked)
			.map(|(kids, checked)| {
				NodeType::ListItem.create(
					Some(Attrs::ListItem { checked }),
					Fragment::from_vec(kids),
					MarkSet::none(),
				)
			})
			.collect();
		kind.create(Some(attrs), Fragment::from_vec(items), MarkSet::none())
	}

	/// The lines from the one holding `from` through the one holding `to`:
	/// (start, end, holds nothing but prefixes and is touched by no span of
	/// `kids`).
	fn lines(&self, from: usize, to: usize, kids: &[Range<usize>]) -> Vec<(usize, usize, bool)> {
		let src = self.src;
		let mut out = Vec::new();
		let mut ls = line_start(src, from);
		loop {
			let le = line_end(src, ls);
			let touched = kids.iter().any(|s| s.start <= le && s.end >= ls);
			let blank = src[ls..le]
				.trim_matches(|c: char| c == '>' || c.is_whitespace())
				.is_empty();
			out.push((ls, le, !touched && blank));
			let next = next_line(src, ls);
			if le >= to || next >= src.len() {
				break;
			}
			ls = next;
		}
		out
	}

	/// The kids of a quote, callout or list item over `span` with its empty
	/// paragraphs (the old editor's `ops::empty_lines`): empty lines between
	/// empty lines or the container's edges.
	///
	/// `lead`: a list item's empty first paragraph, at the end of its marker
	/// line. The kids' anchors were recorded from `start` on.
	fn with_empties(
		&mut self,
		span: &Range<usize>,
		kids: Vec<(Node, Range<usize>, usize)>,
		start: usize,
		lead: Option<usize>,
	) -> Vec<Node> {
		let mut stops = Vec::new();
		if !kids.is_empty() {
			let spans: Vec<Range<usize>> = kids.iter().map(|(_, s, _)| s.clone()).collect();
			let lines = self.lines(span.start, span.end, &spans);
			for (k, &(ls, le, empty)) in lines.iter().enumerate() {
				let prev = k == 0 || lines[k - 1].2;
				let next = k + 1 == lines.len() || lines[k + 1].2;
				if empty && prev && next {
					stops.push((ls, le));
				}
			}
		}
		let tail = self.anchors.as_mut().map(|a| a.split_off(start));
		let mut tail = tail.into_iter().flatten();
		let mut out = Vec::with_capacity(kids.len() + stops.len() + 1);
		if let Some(le) = lead {
			out.push(empty_paragraph());
			self.anchor(Anchor::Empty(le));
		}
		let mut stops = stops.into_iter().peekable();
		for (node, s, count) in kids {
			while let Some((_, le)) = stops.next_if(|&(ls, _)| ls < s.start) {
				out.push(empty_paragraph());
				self.anchor(Anchor::Empty(le));
			}
			out.push(node);
			for a in tail.by_ref().take(count) {
				self.anchor(a);
			}
		}
		for (_, le) in stops {
			out.push(empty_paragraph());
			self.anchor(Anchor::Empty(le));
		}
		out
	}

	/// The nodes of `blocks`, their spans and how many anchors each
	/// recorded.
	fn kids(
		&mut self,
		blocks: &[Block<'s>],
		stack: &mut Vec<Prefix>,
	) -> Vec<(Node, Range<usize>, usize)> {
		blocks
			.iter()
			.map(|b| {
				let before = self.anchored();
				let (node, span) = self.block(b, stack);
				(node, span, self.anchored() - before)
			})
			.collect()
	}

	/// The empty paragraphs ending a list's items (each item's span and its
	/// first block's column): empty lines between the items, between empty
	/// lines, indented to the content of the item above: (item, line end).
	fn list_empties(
		&self,
		span: &Range<usize>,
		items: &[(Range<usize>, Option<usize>)],
	) -> Vec<(usize, usize)> {
		let spans: Vec<Range<usize>> = items.iter().map(|(s, _)| s.clone()).collect();
		let lines = self.lines(span.start, span.end, &spans);
		let mut out = Vec::new();
		for (k, &(ls, le, empty)) in lines.iter().enumerate() {
			let prev = k == 0 || lines[k - 1].2;
			let next = k + 1 == lines.len() || lines[k + 1].2;
			if !(empty && prev && next) {
				continue;
			}
			let Some(owner) = items.iter().rposition(|(s, _)| s.end < ls) else {
				continue;
			};
			if items[owner].1.is_some_and(|col| le - ls >= col) {
				out.push((owner, le));
			}
		}
		out
	}
}

/// Whether a paragraph's `source` is an empty display math block: a `$$`
/// line and a `$$` line (the parser wants a body between them; the editor
/// inserts empty math blocks and writes them so).
fn empty_math(source: &str) -> bool {
	let mut lines = source.lines();
	match (lines.next(), lines.next(), lines.next()) {
		(Some(open), Some(close), None) => {
			crate::math::Fence::open(open) == Some(crate::math::Fence::Dollars)
				&& crate::math::Fence::Dollars.closes(close)
		},
		_ => false,
	}
}

/// A table row of `cells`.
fn row(cells: Vec<Node>) -> Node {
	NodeType::TableRow.create(None, Fragment::from_vec(cells), MarkSet::none())
}

/// The cells of a table row as written: outer pipes removed, split at
/// unescaped pipes outside math spans (as the parser's `row_cells`, but
/// keeping each cell's text verbatim), trimmed.
fn row_cells(row: &str) -> Vec<&str> {
	let t = row.trim_matches([' ', '\t']);
	let t = t.strip_prefix('|').unwrap_or(t);
	let b = t.as_bytes();
	let mut end = t.len();
	if t.ends_with('|') {
		let slashes = b[..end - 1]
			.iter()
			.rev()
			.take_while(|&&c| c == b'\\')
			.count();
		if slashes.is_multiple_of(2) {
			end -= 1;
		}
	}
	let mut cells = Vec::new();
	let mut start = 0;
	let mut i = 0;
	while i < end {
		match b[i] {
			b'$' | b'\\' if let Some(span) = OPTIONS.math.span(&t[..end], i) => i = span.end,
			b'\\' => i += 2,
			b'|' => {
				cells.push(t[start..i].trim_matches([' ', '\t']));
				start = i + 1;
				i += 1;
			},
			_ => i += 1,
		}
	}
	cells.push(t[start..end.min(t.len())].trim_matches([' ', '\t']));
	cells
}

/// An HTML block of `html` (its trailing line endings dropped).
fn html_block(html: &str) -> Node {
	let html = html.trim_end_matches(['\n', '\r']);
	let content = if html.is_empty() {
		Fragment::empty()
	} else {
		Fragment::from_node(Node::text_node(html, MarkSet::none()))
	};
	NodeType::HtmlBlock.create(None, content, MarkSet::none())
}

/// Whether a paragraph of `content` written as `source` is README HTML the
/// editor keeps the HTML block it is written as (its view draws it): an
/// HTML block of `<img>` tags (which the parser reads as a paragraph of
/// their images), or a line starting with a tag whose inline HTML all reads
/// ([`markup::folds`]) and shows an image (a row of linked badges).
fn html_paragraph(content: &[Inline<'_>], source: &str) -> bool {
	let first = source
		.lines()
		.next()
		.unwrap_or_default()
		.trim_start_matches([' ', '\t']);
	let images = HtmlBlock::start(first).is_some()
		&& content.iter().all(|node| match node {
			Inline::Image { tag: Some(_), .. } | Inline::SoftBreak | Inline::Break => true,
			Inline::Text(text) => text.trim_ascii().is_empty(),
			_ => false,
		});
	images
		|| (first.starts_with('<')
			&& markup::folds(content)
			&& markup::fold(content).is_some_and(|folded| folded.iter().any(shows_image)))
}

/// Whether `node` is or holds an image.
fn shows_image(node: &Inline<'_>) -> bool {
	match node {
		Inline::Image { .. } => true,
		Inline::Link { content, .. }
		| Inline::Note { content, .. }
		| Inline::Strong(content)
		| Inline::Em(content)
		| Inline::Del(content) => content.iter().any(shows_image),
		_ => false,
	}
}

/// A textblock of `kind` holding `content`.
fn textblock(kind: NodeType, attrs: Attrs, content: &[Inline<'_>]) -> Node {
	let mut nodes = Vec::new();
	inlines(content, &MarkSet::none(), &mut nodes);
	kind.create(Some(attrs), Fragment::from_vec(nodes), MarkSet::none())
}

/// Appends the inline nodes of `content`, marked with `marks`.
fn inlines(content: &[Inline<'_>], marks: &MarkSet, out: &mut Vec<Node>) {
	let leaf =
		|kind: NodeType, attrs: Attrs| kind.create(Some(attrs), Fragment::empty(), marks.clone());
	for inline in content {
		match inline {
			Inline::Text(t) if !t.is_empty() => out.push(Node::text_node(&**t, marks.clone())),
			Inline::Text(_) => {},
			Inline::SoftBreak => out.push(Node::text_node("\n", marks.clone())),
			Inline::Break => {
				out.push(NodeType::HardBreak.create(None, Fragment::empty(), marks.clone()));
			},
			Inline::Code { text, .. } => {
				if !text.is_empty() {
					let marks = Mark::new(MarkType::Code).add_to_set(marks);
					out.push(Node::text_node(&**text, marks));
				}
			},
			Inline::Swatch { text, .. } => out.push(Node::text_node(*text, marks.clone())),
			// The tag as written: the editor shows its source.
			Inline::Pill { text, .. } => out.push(Node::text_node(&**text, marks.clone())),
			Inline::Note { tag, content, closed, .. } => {
				out.push(Node::text_node(&**tag, marks.clone()));
				inlines(content, marks, out);
				if *closed {
					out.push(Node::text_node("]", marks.clone()));
				}
			},
			Inline::Link { content, href, title, .. } => {
				let marks = Mark::link(href, title.as_deref()).add_to_set(marks);
				inlines(content, &marks, out);
			},
			Inline::Html(html) => {
				let marks = Mark::new(MarkType::Html).add_to_set(marks);
				out.push(Node::text_node(&**html, marks));
			},
			// An `<img>` tag's image keeps the tag, written back as is.
			Inline::Image { alt, src, title, tag, .. } => out.push(leaf(
				NodeType::Image,
				Attrs::Image(Arc::new(Image {
					src:   src.to_string(),
					alt:   alt.to_string(),
					title: title.as_ref().map(ToString::to_string),
					tag:   tag.as_ref().map(ToString::to_string),
				})),
			)),
			Inline::Strong(content) => {
				inlines(content, &Mark::new(MarkType::Strong).add_to_set(marks), out);
			},
			Inline::Em(content) => inlines(content, &Mark::new(MarkType::Em).add_to_set(marks), out),
			Inline::Del(content) => {
				inlines(content, &Mark::new(MarkType::Strike).add_to_set(marks), out);
			},
			Inline::Math { tex, .. } => {
				out.push(leaf(NodeType::InlineMath, Attrs::Tex(Arc::from(&**tex))));
			},
		}
	}
}
