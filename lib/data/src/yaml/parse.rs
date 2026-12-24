//! The YAML reader: a recursive descent over lines and indentation that
//! records where every key, value and comment is, and how each is written
//! ([`Meta`], which the editor reads back).

use std::ops::Range;

use super::scalar::{self, flow_ind, ws};
/// How deep collections may nest, block and flow alike (a stream's root
/// list counts one): no node sits deeper in the tree. A collection past it
/// is skipped with an error, so the descent stays off the stack's end.
pub(super) use crate::binary::MAX_DEPTH;
use crate::{Comment, Comments, Format, Key, Node, NodeId, SyntaxError, Tree, Value};

/// The error a collection past [`MAX_DEPTH`] gets.
const TOO_DEEP: &str = "collections nest too deep";

/// How a value is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Style {
	/// Nothing at all: an empty value.
	#[default]
	Empty,
	/// A plain scalar.
	Plain,
	/// A single-quoted scalar.
	Single,
	/// A double-quoted scalar.
	Double,
	/// A `|` block scalar.
	Literal,
	/// A `>` block scalar.
	Folded,
	/// An alias (`*name`).
	Alias,
	/// A flow collection (`[…]`, `{…}`).
	Flow,
	/// A block collection (indented lines).
	Block,
}

/// What the tree does not say about a node and edits need.
#[derive(Clone, Debug, Default)]
pub(super) struct Meta {
	/// How its value is written.
	pub style:     Style,
	/// How its key is written.
	pub key_style: Style,
	/// Where its entry starts: a member's key (or `?`), a block item's `-`,
	/// a flow entry's first byte, a document's `---`.
	pub lead:      usize,
	/// Just past the indicator its value follows (`:`, `-`, `---`); the
	/// value's start when there is none.
	pub head:      usize,
	/// The column of its lead (block entries).
	pub col:       usize,
	/// Its anchor (`&name`).
	pub anchor:    Option<Range<usize>>,
	/// Its tag (`!!str`, `!Ref`).
	pub tag:       Option<Range<usize>>,
	/// It sits in a flow collection.
	pub flow:      bool,
	/// A document that starts with `---`.
	pub marker:    bool,
}

/// A tree and the [`Meta`] of each node, by index.
pub(super) struct Parsed {
	/// The tree.
	pub tree: Tree,
	/// Each node's meta, by [`NodeId::index`].
	pub meta: Vec<Meta>,
}

/// What a value follows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
	/// The document start.
	Doc,
	/// A member's `:`.
	Value,
	/// A block item's `-`.
	Item,
}

/// Parses `text`.
pub(super) fn parse(text: &str) -> Parsed {
	let mut p = P {
		s:       text,
		b:       text.as_bytes(),
		pos:     0,
		tree:    Tree::new(Format::Yaml, Node::new(Value::Null, 0..0)),
		meta:    vec![Meta::default()],
		pending: Vec::new(),
		stopped: false,
		flow:    0,
		depth:   0,
	};
	p.documents(count_docs(text) > 1);
	Parsed { tree: p.tree, meta: p.meta }
}

/// How many documents `text` holds (document markers only ever sit at
/// column 0, so lines tell).
fn count_docs(text: &str) -> usize {
	let mut docs = 0;
	let mut open = false;
	for line in text.split('\n') {
		let line = line.strip_suffix('\r').unwrap_or(line);
		let marker = |m: &str| {
			line
				.strip_prefix(m)
				.is_some_and(|r| r.is_empty() || r.starts_with([' ', '\t']))
		};
		if marker("---") {
			docs += 1;
			open = true;
		} else if marker("...") {
			open = false;
		} else if !open {
			let t = line.trim_start();
			if !(t.is_empty() || t.starts_with('#') || line.starts_with('%')) {
				docs += 1;
				open = true;
			}
		}
	}
	docs
}

/// The parser's state.
struct P<'a> {
	s:       &'a str,
	b:       &'a [u8],
	pos:     usize,
	tree:    Tree,
	meta:    Vec<Meta>,
	/// Whole-line comments since the last content, for the next entry.
	pending: Vec<Comment>,
	/// A scalar or flow collection gave up at a later line's start: the line
	/// it began on is already finished.
	stopped: bool,
	/// Flow collection depth.
	flow:    usize,
	/// Collections open around the value being read, block and flow (a
	/// stream's root list counts one); at most [`MAX_DEPTH`].
	depth:   usize,
}

/// What a line skipped in a block collection leaves open for the lines
/// after it.
#[derive(Clone, Copy)]
enum Open {
	/// Nothing: the next line starts afresh.
	None,
	/// A plain scalar, of the block at that column, that deeper lines
	/// continue.
	Plain(isize),
	/// A key or item, of the block at that column, whose value is still to
	/// come.
	Value(isize),
}

impl<'a> P<'a> {
	fn at(&self, i: usize) -> u8 {
		self.b.get(i).copied().unwrap_or(0)
	}

	const fn eol(&self, i: usize) -> bool {
		i >= self.b.len() || matches!(self.b[i], b'\n' | b'\r')
	}

	fn line_start(&self, i: usize) -> usize {
		self.b[..i]
			.iter()
			.rposition(|&c| c == b'\n' || c == b'\r')
			.map_or(0, |p| p + 1)
	}

	fn col(&self, i: usize) -> usize {
		i - self.line_start(i)
	}

	fn only_ws_before(&self, i: usize) -> bool {
		self.b[self.line_start(i)..i].iter().all(|&c| ws(c))
	}

	const fn line_end(&self, mut i: usize) -> usize {
		while !self.eol(i) {
			i += 1;
		}
		i
	}

	/// Past the line break at `i`, if one is there.
	fn past_break(&self, i: usize) -> usize {
		match self.at(i) {
			b'\r' if self.at(i + 1) == b'\n' => i + 2,
			b'\r' | b'\n' => i + 1,
			_ => i,
		}
	}

	fn skip_space(&mut self) {
		while ws(self.at(self.pos)) {
			self.pos += 1;
		}
	}

	/// Moves to the next line.
	fn skip_line(&mut self) {
		self.pos = self.past_break(self.line_end(self.pos));
	}

	fn doc_marker(&self, i: usize) -> Option<u8> {
		let marker = self.b.get(i..i + 3)?;
		(self.col(i) == 0
			&& (marker == b"---" || marker == b"...")
			&& (self.eol(i + 3) || ws(self.at(i + 3))))
		.then_some(marker[0])
	}

	fn is_dash(&self, i: usize) -> bool {
		self.at(i) == b'-' && (self.eol(i + 1) || ws(self.at(i + 1)))
	}

	fn err(&mut self, span: Range<usize>, message: impl Into<String>) {
		self
			.tree
			.errors
			.push(SyntaxError { span, message: message.into() });
	}

	/// The comment at `i` (a `#`) to its line's end.
	fn comment(&self, i: usize) -> Comment {
		let mut end = self.line_end(i);
		while end > i + 1 && ws(self.b[end - 1]) {
			end -= 1;
		}
		let text = &self.s[i + 1..end];
		Comment { text: text.strip_prefix(' ').unwrap_or(text).to_owned(), span: i..end }
	}

	fn add(&mut self, parent: NodeId, node: Node, meta: Meta) -> NodeId {
		let id = self.tree.add(parent, node);
		self.meta.push(meta);
		id
	}

	fn meta(&mut self, id: NodeId) -> &mut Meta {
		&mut self.meta[id.index()]
	}

	fn set(&mut self, id: NodeId, value: Value, span: Range<usize>, style: Style) {
		let node = self.tree.node_mut(id);
		node.value = value;
		node.span = span;
		self.meta[id.index()].style = style;
	}

	/// Moves past blank and comment lines to the next content: whole-line
	/// comments gather in `pending`, a blank line drops them. Answers the
	/// content's column.
	fn skip_to_content(&mut self) -> Option<usize> {
		loop {
			let from = self.pos;
			let fresh = self.only_ws_before(from);
			self.skip_space();
			if self.eol(self.pos) {
				if self.pos >= self.b.len() {
					return None;
				}
				if fresh {
					self.pending.clear();
				}
				self.pos = self.past_break(self.pos);
				continue;
			}
			if self.at(self.pos) == b'#' {
				let c = self.comment(self.pos);
				if fresh && self.only_ws_before(self.pos) {
					self.pending.push(c);
				} else {
					self.pending.clear();
				}
				self.skip_line();
				continue;
			}
			if fresh && let Some(tab) = self.b[from..self.pos].iter().position(|&c| c == b'\t') {
				let tab = from + tab;
				self.err(tab..tab + 1, "tabs are not allowed in indentation");
			}
			return Some(self.col(self.pos));
		}
	}

	/// Reads the documents: into the root, or as the root's items when
	/// `stream`.
	fn documents(&mut self, stream: bool) {
		if stream {
			self.tree.stream = true;
			self.tree.node_mut(NodeId::ROOT).value = Value::List;
			self.meta[0].style = Style::Block;
			self.depth = 1;
		}
		let mut open = false;
		let mut read = false;
		while self.skip_to_content().is_some() {
			let start = self.pos;
			let marker = self.doc_marker(start);
			if marker == Some(b'.') {
				self.pending.clear();
				open = false;
				self.pos += 3;
				self.finish_bare();
				continue;
			}
			if self.col(start) == 0 && self.at(start) == b'%' && !open {
				self.pending.clear();
				self.skip_line();
				continue;
			}
			let marker = marker.is_some();
			if (open && !marker) || (read && !stream) {
				self.err(start..self.line_end(start), "expected the end of the document");
				self.skip_line();
				continue;
			}
			let id = if stream {
				let before = std::mem::take(&mut self.pending);
				let node = Node {
					comments: Comments { before, after: None },
					..Node::new(Value::Null, start..start)
				};
				self.add(NodeId::ROOT, node, Meta::default())
			} else {
				if marker {
					self.pending.clear();
				}
				NodeId::ROOT
			};
			let head = if marker { start + 3 } else { start };
			*self.meta(id) = Meta { lead: start, head, marker, ..Meta::default() };
			self.pos = head;
			if marker {
				self.node(id, -1, Ctx::Doc);
			} else {
				self.content(id, -1, Ctx::Doc, true);
			}
			self.close_entry(id, start);
			open = true;
			read = true;
		}
		if stream {
			let docs = &self.tree.root().children;
			if let (Some(&first), Some(&last)) = (docs.first(), docs.last()) {
				let span = self.tree.node(first).entry.start..self.tree.node(last).entry.end;
				let root = self.tree.node_mut(NodeId::ROOT);
				root.entry = span.clone();
				root.span = span;
			}
		}
	}

	/// Finishes a line that holds nothing more than a comment.
	fn finish_bare(&mut self) {
		self.skip_space();
		if !self.eol(self.pos) && self.at(self.pos) != b'#' {
			let end = self.line_end(self.pos);
			self.err(self.pos..end, "unexpected text after the document marker");
		}
		self.skip_line();
	}

	/// Sets `id`'s entry from `lead` to its value's (or trailing comment's)
	/// end.
	fn close_entry(&mut self, id: NodeId, lead: usize) {
		let node = self.tree.node_mut(id);
		let end = node
			.comments
			.after
			.as_ref()
			.map_or(node.span.end, |c| c.span.end.max(node.span.end));
		node.entry = lead.min(node.span.start)..end;
	}

	/// Reads the value of `id` from `self.pos`, just past what it follows:
	/// properties, then the value on this line or on the lines below.
	/// `n` is the enclosing block's column.
	fn node(&mut self, id: NodeId, n: isize, ctx: Ctx) {
		self.skip_space();
		self.props(id);
		let after_props = self.pos;
		if !(self.eol(self.pos) || self.at(self.pos) == b'#') {
			self.content(id, n, ctx, false);
			return;
		}
		if self.at(self.pos) == b'#' {
			let c = self.comment(self.pos);
			self.tree.node_mut(id).comments.after = Some(c);
		}
		self.skip_line();
		if let Some(c) = self.skip_to_content()
			&& self.doc_marker(self.pos).is_none()
		{
			let c = c as isize;
			if c > n || (c == n && ctx == Ctx::Value && self.is_dash(self.pos)) {
				self.content(id, n, ctx, true);
				return;
			}
		}
		let props_end = self.end_of_props(id).unwrap_or(after_props);
		self.set(id, Value::Null, props_end..props_end, Style::Empty);
	}

	fn end_of_props(&self, id: NodeId) -> Option<usize> {
		let m = &self.meta[id.index()];
		m.anchor.iter().chain(&m.tag).map(|r| r.end).max()
	}

	/// Reads anchors and tags at `self.pos` into `id`'s meta.
	fn props(&mut self, id: NodeId) {
		loop {
			let start = self.pos;
			match self.at(start) {
				b'&' => {
					self.pos = self.prop_end(start);
					self.meta(id).anchor = Some(start..self.pos);
				},
				b'!' => {
					self.pos = self.prop_end(start);
					self.meta(id).tag = Some(start..self.pos);
				},
				_ => return,
			}
			self.skip_space();
		}
	}

	/// Past the anchor or tag at `i`.
	fn prop_end(&self, i: usize) -> usize {
		if self.at(i) != b'!' || self.at(i + 1) != b'<' {
			return self.token_end(i);
		}
		let mut j = i + 2;
		while !self.eol(j) && self.b[j] != b'>' {
			j += 1;
		}
		if self.at(j) == b'>' { j + 1 } else { j }
	}

	const fn token_end(&self, mut i: usize) -> usize {
		while !self.eol(i) && !ws(self.b[i]) && (self.flow == 0 || !flow_ind(self.b[i])) {
			i += 1;
		}
		i
	}

	/// Reads the value at `self.pos`: a block collection when the line
	/// starts one (`fresh`: the value starts its line; an item may hold one
	/// compactly), else a scalar or flow collection.
	fn content(&mut self, id: NodeId, n: isize, ctx: Ctx, fresh: bool) {
		let c = self.col(self.pos);
		if fresh || ctx == Ctx::Item {
			let seq = self.is_dash(self.pos);
			if seq || self.key_ahead(self.pos) {
				if self.depth >= MAX_DEPTH {
					self.block_too_deep(id, c);
					return;
				}
				self.depth += 1;
				if seq {
					self.block_seq(id, c);
				} else {
					self.block_map(id, c);
				}
				self.depth -= 1;
				return;
			}
		}
		self.pending.clear();
		self.inline(id, n);
	}

	/// Skips the block collection at `self.pos`, column `c`, that nests too
	/// deep to read, over the lines [`Self::block_map`] or
	/// [`Self::block_seq`] would take: those indented past `c`, a mapping's
	/// keys or a sequence's items at `c`, comment lines at any indentation,
	/// and the lines its flow collections and scalars run over. `id` becomes
	/// a null over them; the blank and comment lines after them stay for
	/// what follows.
	fn block_too_deep(&mut self, id: NodeId, c: usize) {
		let start = self.pos;
		self.err(start..self.line_end(start), TOO_DEEP);
		self.pending.clear();
		let map = !self.is_dash(start);
		let c = c as isize;
		let (mut end, mut open) = self.skip_block_node(start, c, false);
		let mut resume = self.pos;
		while self.pos < self.b.len() {
			let ls = self.pos;
			let mut j = ls;
			while ws(self.at(j)) {
				j += 1;
			}
			if self.eol(j) {
				self.pos = self.past_break(j);
				continue;
			}
			if self.doc_marker(ls).is_some() {
				break;
			}
			if self.at(j) == b'#' {
				if matches!(open, Open::Plain(_)) {
					open = Open::None;
				}
				self.pos = self.past_break(self.line_end(j));
				continue;
			}
			let col = (j - ls) as isize;
			(end, open) = match open {
				Open::Plain(n) if col > n => self.skip_plain_line(j, n),
				Open::Value(n) if col > n || (col == n && self.is_dash(j)) => {
					self.skip_block_node(j, n, true)
				},
				_ if col > c || (col == c && (map || self.is_dash(j))) => {
					self.skip_block_node(j, c, false)
				},
				_ => break,
			};
			resume = self.pos;
		}
		self.pos = resume;
		while end > start && ws(self.b[end - 1]) {
			end -= 1;
		}
		self.set(id, Value::Null, start..end, Style::Empty);
	}

	/// Skips the block node at `i`, of the block at column `n`, through the
	/// line it ends on, and moves `self.pos` to the next line: a key's or
	/// item's when `value`, else only a key or an item (another line is not
	/// read). Answers where it ends and what it leaves open.
	fn skip_block_node(&mut self, mut i: usize, mut n: isize, mut value: bool) -> (usize, Open) {
		let ls = self.line_start(i);
		// A node starting its line has its column at its properties, as
		// [`Self::block_map`] reads it; past a `- ` or `? ` on the line,
		// [`Self::node`] reads them before the column.
		let mut leads = self.only_ws_before(i);
		loop {
			let node = i;
			while matches!(self.at(i), b'&' | b'!') {
				i = self.prop_end(i);
				while ws(self.at(i)) {
					i += 1;
				}
			}
			let c = self.at(i);
			if self.eol(i) || c == b'#' {
				let end = self.line_end(i);
				self.pos = self.past_break(end);
				return (end, if value { Open::Value(n) } else { Open::None });
			}
			let col = (if leads { node } else { i } - ls) as isize;
			if self.is_dash(i) || (c == b'?' && (self.eol(i + 1) || ws(self.at(i + 1)))) {
				n = col;
				i += 1;
			} else if let Some(colon) = self.key_colon(i) {
				n = col;
				i = colon + 1;
			} else {
				break;
			}
			leads = false;
			value = true;
			while ws(self.at(i)) {
				i += 1;
			}
		}
		let le = self.line_end(i);
		let c = self.at(i);
		let raw = !value
			|| matches!(c, b'*' | b']' | b'}' | b',' | b'%' | b'@' | b'`')
			|| (c == b':' && (self.eol(i + 1) || ws(self.at(i + 1))));
		if raw {
			self.pos = self.past_break(le);
			return (le, Open::None);
		}
		match c {
			b'|' | b'>' => {
				let (_, explicit, _) = self.block_header(i);
				let body = self.past_break(le);
				let indent = self.block_indent(body, n, explicit);
				let (next, last) = self.block_body(body, indent, |_| {});
				self.pos = next;
				(last.unwrap_or(le), Open::None)
			},
			b'[' | b'{' => {
				self.pos = i;
				self.flow += 1;
				let end = self.skip_flow(n, false);
				self.flow -= 1;
				if std::mem::take(&mut self.stopped) {
					return (end, Open::None);
				}
				let le = self.line_end(self.pos);
				self.pos = self.past_break(le);
				(le, Open::None)
			},
			b'"' | b'\'' => match self.quoted_skip(i, n) {
				Ok(end) => {
					let le = self.line_end(end);
					self.pos = self.past_break(le);
					(le, Open::None)
				},
				Err(end) => {
					self.pos = self.past_break(end);
					(end, Open::None)
				},
			},
			_ => self.skip_plain_line(i, n),
		}
	}

	/// Skips the line of a plain scalar, of the block at column `n`, from
	/// `i`, and moves `self.pos` to the next line. Answers where the line
	/// ends and whether deeper lines may continue the scalar.
	fn skip_plain_line(&mut self, mut i: usize, n: isize) -> (usize, Open) {
		let le = self.line_end(i);
		while i < le {
			let c = self.b[i];
			if (c == b':' && (self.eol(i + 1) || ws(self.at(i + 1))))
				|| (c == b'#' && i > 0 && ws(self.b[i - 1]))
			{
				break;
			}
			i += 1;
		}
		while ws(self.at(i)) {
			i += 1;
		}
		self.pos = self.past_break(le);
		(
			le,
			if self.eol(i) {
				Open::Plain(n)
			} else {
				Open::None
			},
		)
	}

	/// Whether a `key:` (or `? key`) starts at `i`.
	fn key_ahead(&self, mut i: usize) -> bool {
		while matches!(self.at(i), b'&' | b'!') {
			i = self.token_end(i);
			while ws(self.at(i)) {
				i += 1;
			}
		}
		if self.at(i) == b'?' {
			return self.eol(i + 1) || ws(self.at(i + 1));
		}
		self.key_colon(i).is_some()
	}

	/// The `:` ending the implicit key at `i`, if one starts there.
	fn key_colon(&self, mut i: usize) -> Option<usize> {
		let colon = |i: usize| self.at(i) == b':' && (self.eol(i + 1) || ws(self.at(i + 1)));
		match self.at(i) {
			b'"' | b'\'' => {
				let mut e = self.quoted_end(i)?;
				while ws(self.at(e)) {
					e += 1;
				}
				colon(e).then_some(e)
			},
			b'?' | b'[' | b'{' | b'#' | b'|' | b'>' | b'*' | b'%' | b'@' | b'`' | b',' | b']'
			| b'}' => None,
			b'-' if self.eol(i + 1) || ws(self.at(i + 1)) => None,
			_ => {
				while !self.eol(i) {
					if colon(i) {
						return Some(i);
					}
					if self.b[i] == b'#' && i > 0 && ws(self.b[i - 1]) {
						return None;
					}
					i += 1;
				}
				None
			},
		}
	}

	/// Past the closing quote of the quoted scalar at `i`, if it closes on
	/// that line.
	fn quoted_end(&self, i: usize) -> Option<usize> {
		let q = self.b[i];
		let mut j = i + 1;
		while !self.eol(j) {
			match self.b[j] {
				b'\\' if q == b'"' => j += 2,
				b'\'' if q == b'\'' && self.at(j + 1) == b'\'' => j += 2,
				c if c == q => return Some(j + 1),
				_ => j += 1,
			}
		}
		None
	}

	/// A block mapping whose first key is at `self.pos`, column `c`.
	fn block_map(&mut self, id: NodeId, c: usize) {
		let start = self.pos;
		self.set(id, Value::Map, start..start, Style::Block);
		let mut first = true;
		loop {
			if !first {
				let Some(nc) = self.skip_to_content() else {
					break;
				};
				if self.doc_marker(self.pos).is_some() || nc < c {
					break;
				}
				if nc > c {
					let end = self.line_end(self.pos);
					self.err(self.pos..end, "inconsistent indentation");
				}
				if !self.key_ahead(self.pos) {
					let end = self.line_end(self.pos);
					self.err(self.pos..end, "expected `key: value`");
					self.skip_line();
					continue;
				}
			}
			first = false;
			let col = self.col(self.pos);
			self.member(id, col);
		}
		self.close_block(id, start);
		self.check_dups(id);
	}

	/// Ends block collection `id` at its last child's entry.
	fn close_block(&mut self, id: NodeId, start: usize) {
		let end = self
			.tree
			.node(id)
			.children
			.last()
			.map_or(start, |&c| self.tree.node(c).entry.end);
		self.tree.node_mut(id).span = start..end;
	}

	/// A block mapping member at `self.pos`, column `c`.
	fn member(&mut self, map: NodeId, c: usize) {
		let lead = self.pos;
		let before = std::mem::take(&mut self.pending);
		let explicit = self.at(lead) == b'?';
		if explicit {
			self.pos += 1;
			self.skip_space();
		}
		while matches!(self.at(self.pos), b'&' | b'!') {
			self.pos = self.token_end(self.pos);
			self.skip_space();
		}
		let (span, name, key_style) = self.key_scalar(c as isize);
		let node = Node {
			key: Some(Key { name, span: span.clone() }),
			comments: Comments { before, after: None },
			..Node::new(Value::Null, span.end..span.end)
		};
		let id = self.add(map, node, Meta { lead, col: c, key_style, ..Meta::default() });
		self.skip_space();
		if explicit {
			if self.at(self.pos) == b'#' {
				let comment = self.comment(self.pos);
				self.tree.node_mut(id).comments.after = Some(comment);
			} else if !self.eol(self.pos) {
				let end = self.line_end(self.pos);
				self.err(self.pos..end, "complex keys are not supported");
			}
			self.skip_line();
			let value = self.skip_to_content() == Some(c)
				&& self.at(self.pos) == b':'
				&& (self.eol(self.pos + 1) || ws(self.at(self.pos + 1)));
			if !value {
				self.meta(id).head = span.end;
				self.close_entry(id, lead);
				return;
			}
		}
		if self.at(self.pos) == b':' {
			self.pos += 1;
		}
		self.meta(id).head = self.pos;
		self.node(id, c as isize, Ctx::Value);
		self.close_entry(id, lead);
	}

	/// A key's scalar at `self.pos`: its span, text and style.
	fn key_scalar(&mut self, n: isize) -> (Range<usize>, String, Style) {
		let start = self.pos;
		match self.at(start) {
			b'"' | b'\'' => {
				let (span, text, style) = self.quoted(n);
				(span, text, style)
			},
			_ => {
				let flow = self.flow > 0;
				let mut i = start;
				let mut last = start;
				while !self.eol(i) {
					let c = self.b[i];
					if c == b':'
						&& (self.eol(i + 1) || ws(self.at(i + 1)) || (flow && flow_ind(self.at(i + 1))))
					{
						break;
					}
					if (c == b'#' && i > start && ws(self.b[i - 1])) || (flow && flow_ind(c)) {
						break;
					}
					i += 1;
					if !ws(c) {
						last = i;
					}
				}
				self.pos = last;
				(start..last, self.s[start..last].to_owned(), Style::Plain)
			},
		}
	}

	/// A block sequence whose first `-` is at `self.pos`, column `c`.
	fn block_seq(&mut self, id: NodeId, c: usize) {
		let start = self.pos;
		self.set(id, Value::List, start..start, Style::Block);
		let mut first = true;
		loop {
			if !first {
				let Some(nc) = self.skip_to_content() else {
					break;
				};
				if self.doc_marker(self.pos).is_some() || nc < c {
					break;
				}
				let dash = self.is_dash(self.pos);
				if nc > c {
					let end = self.line_end(self.pos);
					self.err(self.pos..end, "inconsistent indentation");
					if !dash {
						self.skip_line();
						continue;
					}
				} else if !dash {
					break;
				}
			}
			first = false;
			let lead = self.pos;
			let col = self.col(lead);
			let before = std::mem::take(&mut self.pending);
			let node = Node {
				comments: Comments { before, after: None },
				..Node::new(Value::Null, lead..lead)
			};
			let item = self.add(id, node, Meta { lead, col, head: lead + 1, ..Meta::default() });
			self.pos = lead + 1;
			self.node(item, col as isize, Ctx::Item);
			let span = &self.tree.node(item).span;
			let start = self.meta[item.index()]
				.anchor
				.as_ref()
				.map_or(span.start, |a| a.start.min(span.start));
			self.close_entry(item, start);
		}
		self.close_block(id, start);
	}

	/// A scalar or flow collection at `self.pos`, then the rest of its last
	/// line (a trailing comment).
	fn inline(&mut self, id: NodeId, n: isize) {
		let start = self.pos;
		match self.at(start) {
			b'|' | b'>' => {
				self.block_scalar(id, n);
				return;
			},
			b'[' | b'{' => self.flow_coll(id, n),
			b'"' | b'\'' => self.quoted_node(id, n),
			b'*' => self.alias(id),
			c if matches!(c, b']' | b'}' | b',' | b'%' | b'@' | b'`')
				|| (matches!(c, b'-' | b'?' | b':')
					&& (self.eol(start + 1) || ws(self.at(start + 1)))) =>
			{
				let end = self.line_end(start);
				self.err(start..end, format!("a value cannot start with `{}`", char::from(c)));
				self.set(id, Value::Null, start..start, Style::Empty);
				self.pos = end;
			},
			_ => self.plain_node(id, n),
		}
		self.finish_line(id);
	}

	/// After a value: a trailing comment, then the line break.
	fn finish_line(&mut self, id: NodeId) {
		if std::mem::take(&mut self.stopped) {
			return;
		}
		self.skip_space();
		if self.at(self.pos) == b'#' {
			let c = self.comment(self.pos);
			self.tree.node_mut(id).comments.after = Some(c);
		} else if !self.eol(self.pos) {
			let end = self.line_end(self.pos);
			let message = if self.at(self.pos) == b':' {
				"a mapping value is not allowed here"
			} else {
				"unexpected text after the value"
			};
			self.err(self.pos..end, message);
		}
		self.skip_line();
	}

	/// Applies `id`'s tag to scalar `text` read at `span` (widened to the
	/// tag when it comes first).
	fn scalar(&mut self, id: NodeId, span: Range<usize>, text: String, style: Style) {
		let tag = self.meta[id.index()].tag.clone();
		let value =
			scalar::tagged(tag.as_ref().map(|t| &self.s[t.clone()]), text, style == Style::Plain);
		let start = tag.map_or(span.start, |t| t.start.min(span.start));
		self.set(id, value, start..span.end, style);
	}

	fn alias(&mut self, id: NodeId) {
		let start = self.pos;
		self.pos = self.token_end(start + 1);
		let name = self.s[start + 1..self.pos].to_owned();
		self.set(id, Value::Other { tag: "alias".into(), text: name }, start..self.pos, Style::Alias);
	}

	/// Where the line after the break at `i` continues a multi-line scalar
	/// whose block is at column `n`: its content position and the blank
	/// lines skipped.
	fn continuation(&self, i: usize, n: isize) -> Option<(usize, usize)> {
		let mut j = self.past_break(i);
		let mut blanks = 0;
		loop {
			let ls = j;
			while ws(self.at(j)) {
				j += 1;
			}
			if j >= self.b.len() {
				return None;
			}
			if self.eol(j) {
				blanks += 1;
				j = self.past_break(j);
				continue;
			}
			if self.doc_marker(ls).is_some() || (n >= 0 && (j - ls) as isize <= n) {
				return None;
			}
			return Some((j, blanks));
		}
	}

	fn fold(out: &mut String, blanks: usize) {
		if blanks == 0 {
			out.push(' ');
		}
		for _ in 0..blanks {
			out.push('\n');
		}
	}

	fn plain_node(&mut self, id: NodeId, n: isize) {
		let flow = self.flow > 0;
		let start = self.pos;
		let mut out = String::new();
		let mut end;
		loop {
			let mut i = self.pos;
			let mut last = i;
			while !self.eol(i) {
				let c = self.b[i];
				if c == b':'
					&& (self.eol(i + 1) || ws(self.at(i + 1)) || (flow && flow_ind(self.at(i + 1))))
				{
					break;
				}
				if (c == b'#' && i > 0 && ws(self.b[i - 1])) || (flow && flow_ind(c)) {
					break;
				}
				i += 1;
				if !ws(c) {
					last = i;
				}
			}
			out.push_str(&self.s[self.pos..last]);
			end = last;
			self.pos = last;
			let mut k = last;
			while ws(self.at(k)) {
				k += 1;
			}
			if !self.eol(k) {
				break;
			}
			let Some((j, blanks)) = self.continuation(k, n) else {
				break;
			};
			let c = self.b[j];
			if c == b'#' || (flow && (flow_ind(c) || c == b':')) {
				break;
			}
			Self::fold(&mut out, blanks);
			self.pos = j;
		}
		self.pos = end;
		self.scalar(id, start..end, out, Style::Plain);
	}

	fn quoted_node(&mut self, id: NodeId, n: isize) {
		let (span, text, style) = self.quoted(n);
		self.scalar(id, span, text, style);
	}

	/// A quoted scalar at `self.pos`, folded over lines; unclosed ones end
	/// at the first line that cannot continue them.
	fn quoted(&mut self, n: isize) -> (Range<usize>, String, Style) {
		let start = self.pos;
		let q = self.b[start];
		let style = if q == b'"' {
			Style::Double
		} else {
			Style::Single
		};
		let mut out = String::new();
		let mut hard = 0;
		let mut i = start + 1;
		let end;
		loop {
			if i >= self.b.len() {
				self.unclosed(start, q);
				self.pos = i;
				end = i;
				break;
			}
			match self.b[i] {
				b'\'' if q == b'\'' && self.at(i + 1) == b'\'' => {
					out.push('\'');
					hard = out.len();
					i += 2;
				},
				c if c == q => {
					i += 1;
					end = i;
					self.pos = i;
					break;
				},
				b'\\' if q == b'"' && self.eol(i + 1) && i + 1 < self.b.len() => {
					out.truncate(hard);
					let Some((j, _)) = self.continuation(i + 1, n) else {
						self.unclosed(start, q);
						end = i + 1;
						self.pos = self.past_break(i + 1);
						self.stopped = true;
						break;
					};
					i = j;
				},
				b'\\' if q == b'"' => {
					i = self.escape(i, &mut out);
					hard = out.len();
				},
				b'\n' | b'\r' => {
					out.truncate(hard);
					let Some((j, blanks)) = self.continuation(i, n) else {
						self.unclosed(start, q);
						self.pos = self.past_break(i);
						let mut e = i;
						while e > start + 1 && ws(self.b[e - 1]) {
							e -= 1;
						}
						end = e;
						self.stopped = true;
						break;
					};
					Self::fold(&mut out, blanks);
					hard = out.len();
					i = j;
				},
				c => {
					let len = utf8_len(c);
					out.push_str(&self.s[i..i + len]);
					if !ws(c) {
						hard = out.len();
					}
					i += len;
				},
			}
		}
		(start..end, out, style)
	}

	fn unclosed(&mut self, start: usize, q: u8) {
		let what = if q == b'"' { "double" } else { "single" };
		self.err(start..start + 1, format!("unclosed {what}-quoted string"));
	}

	/// Decodes the escape at `i` (a `\`) into `out`; answers the position
	/// after it.
	fn escape(&mut self, i: usize, out: &mut String) -> usize {
		let c = self.at(i + 1);
		let simple = match c {
			b'0' => Some('\0'),
			b'a' => Some('\u{7}'),
			b'b' => Some('\u{8}'),
			b't' | b'\t' => Some('\t'),
			b'n' => Some('\n'),
			b'v' => Some('\u{b}'),
			b'f' => Some('\u{c}'),
			b'r' => Some('\r'),
			b'e' => Some('\u{1b}'),
			b' ' => Some(' '),
			b'"' => Some('"'),
			b'/' => Some('/'),
			b'\\' => Some('\\'),
			b'N' => Some('\u{85}'),
			b'_' => Some('\u{a0}'),
			b'L' => Some('\u{2028}'),
			b'P' => Some('\u{2029}'),
			_ => None,
		};
		if let Some(ch) = simple {
			out.push(ch);
			return i + 2;
		}
		let digits = match c {
			b'x' => 2,
			b'u' => 4,
			b'U' => 8,
			_ => 0,
		};
		let hex = self.s.get(i + 2..i + 2 + digits).filter(|_| digits > 0);
		if let Some(ch) = hex
			.and_then(|h| u32::from_str_radix(h, 16).ok())
			.and_then(char::from_u32)
		{
			out.push(ch);
			return i + 2 + digits;
		}
		let len = if i + 1 < self.b.len() { utf8_len(c) } else { 0 };
		self.err(i..i + 1 + len, "unknown escape");
		out.push_str(&self.s[i..i + 1 + len]);
		i + 1 + len
	}

	/// A `|` or `>` block scalar at `self.pos`, through its last content
	/// line.
	fn block_scalar(&mut self, id: NodeId, n: isize) {
		let start = self.pos;
		let folded = self.b[start] == b'>';
		let (chomp, explicit, header_end) = self.block_header(start);
		self.pos = header_end;
		self.skip_space();
		if self.at(self.pos) == b'#' {
			let c = self.comment(self.pos);
			self.tree.node_mut(id).comments.after = Some(c);
		} else if !self.eol(self.pos) {
			let end = self.line_end(self.pos);
			self.err(self.pos..end, "unexpected text after a block scalar header");
		}
		self.skip_line();
		let indent = self.block_indent(self.pos, n, explicit);
		let mut lines: Vec<&str> = Vec::new();
		let (next, last) = self.block_body(self.pos, indent, |line| lines.push(line));
		self.pos = next;
		let end = last.unwrap_or(header_end);
		let body = lines
			.iter()
			.rposition(|l| !l.is_empty())
			.map_or(0, |p| p + 1);
		let trailing = lines.len() - body;
		let mut text = if folded {
			fold_block(&lines[..body])
		} else {
			lines[..body].join("\n")
		};
		match chomp {
			-1 => {},
			0 if body > 0 => text.push('\n'),
			1 => {
				for _ in 0..trailing + usize::from(body > 0) {
					text.push('\n');
				}
			},
			_ => {},
		}
		let style = if folded {
			Style::Folded
		} else {
			Style::Literal
		};
		self.scalar(id, start..end, text, style);
	}

	/// The block scalar header at `start` (a `|` or `>`): its chomping
	/// (-1 strip, 0 clip, 1 keep), explicit indentation (0 when none) and
	/// end.
	fn block_header(&self, start: usize) -> (i8, usize, usize) {
		let mut i = start + 1;
		let mut chomp = 0i8;
		let mut explicit = 0usize;
		for _ in 0..2 {
			match self.at(i) {
				b'-' => chomp = -1,
				b'+' => chomp = 1,
				c @ b'1'..=b'9' => explicit = usize::from(c - b'0'),
				_ => break,
			}
			i += 1;
		}
		(chomp, explicit, i)
	}

	/// The indentation of the block scalar body from line start `j`, its
	/// header's block at column `n`.
	fn block_indent(&self, mut j: usize, n: isize, explicit: usize) -> usize {
		if explicit > 0 {
			return if n >= 0 {
				n as usize + explicit
			} else {
				explicit
			};
		}
		let min = if n >= 0 { n as usize + 1 } else { 1 };
		let mut most = 0;
		loop {
			let ls = j;
			while self.at(j) == b' ' {
				j += 1;
			}
			most = most.max(j - ls);
			if j < self.b.len() && self.eol(j) {
				j = self.past_break(j);
				continue;
			}
			break;
		}
		most.max(min)
	}

	/// Reads the block scalar body from line start `j`, indented `indent`,
	/// handing `line` each line past the indentation (blank ones empty).
	/// Answers where the body ends and where its last non-blank line does.
	fn block_body(
		&self,
		mut j: usize,
		indent: usize,
		mut line: impl FnMut(&'a str),
	) -> (usize, Option<usize>) {
		let mut last = None;
		while j < self.b.len() && self.doc_marker(j).is_none() {
			let mut k = j;
			while self.at(k) == b' ' {
				k += 1;
			}
			let le = self.line_end(k);
			if k == le {
				line(if k - j > indent {
					&self.s[j + indent..k]
				} else {
					""
				});
			} else if k - j < indent {
				break;
			} else {
				line(&self.s[j + indent..le]);
				last = Some(le);
			}
			j = self.past_break(le);
			if le >= self.b.len() {
				break;
			}
		}
		(j, last)
	}

	/// Skips white space, line breaks and comments inside a flow collection;
	/// false when a line that cannot belong to it comes first (the
	/// collection is unclosed).
	fn flow_space(&mut self, n: isize) -> bool {
		if self.stopped {
			return false;
		}
		loop {
			let fresh = self.only_ws_before(self.pos);
			self.skip_space();
			if self.pos >= self.b.len() {
				return false;
			}
			if self.eol(self.pos) {
				if fresh {
					self.pending.clear();
				}
				self.pos = self.past_break(self.pos);
				let ls = self.pos;
				let mut j = ls;
				while ws(self.at(j)) {
					j += 1;
				}
				if self.doc_marker(ls).is_some() {
					return false;
				}
				let c = self.at(j);
				if !self.eol(j)
					&& n >= 0
					&& (j - ls) as isize <= n
					&& !matches!(c, b']' | b'}' | b',' | b'#')
				{
					return false;
				}
				continue;
			}
			if self.at(self.pos) == b'#' {
				let c = self.comment(self.pos);
				if self.only_ws_before(self.pos) {
					self.pending.push(c);
				} else {
					self.pending.clear();
				}
				self.pos = self.line_end(self.pos);
				continue;
			}
			return true;
		}
	}

	/// A flow collection at `self.pos`.
	fn flow_coll(&mut self, id: NodeId, n: isize) {
		if self.depth >= MAX_DEPTH {
			self.flow_too_deep(id, n, false);
			return;
		}
		let start = self.pos;
		let open = self.b[start];
		let close = if open == b'[' { b']' } else { b'}' };
		let value = if open == b'[' {
			Value::List
		} else {
			Value::Map
		};
		self.set(id, value, start..start + 1, Style::Flow);
		self.tree.node_mut(id).inline = true;
		self.flow += 1;
		self.depth += 1;
		self.pos += 1;
		let mut closed = false;
		loop {
			if !self.flow_space(n) {
				break;
			}
			let c = self.at(self.pos);
			if c == close {
				self.pos += 1;
				closed = true;
				break;
			}
			if matches!(c, b',' | b']' | b'}') {
				self.err(self.pos..self.pos + 1, format!("unexpected `{}`", char::from(c)));
				self.pos += 1;
				continue;
			}
			let before = self.pos;
			if open == b'{' {
				self.flow_member(id, n);
			} else {
				self.flow_item(id, n);
			}
			if !self.flow_space(n) {
				break;
			}
			match self.at(self.pos) {
				b',' => self.pos += 1,
				c if c == close => {},
				_ => {
					self.err(self.pos..self.pos + 1, format!("expected `,` or `{}`", char::from(close)));
					if self.pos == before {
						self.pos += utf8_len(self.b[self.pos]);
					}
				},
			}
		}
		self.flow -= 1;
		self.depth -= 1;
		self.pending.clear();
		let end = if closed {
			self.pos
		} else {
			self.err(start..start + 1, format!("unclosed `{}`", char::from(open)));
			self.stopped = self.pos < self.b.len();
			self
				.tree
				.node(id)
				.children
				.last()
				.map_or(start + 1, |&c| self.tree.node(c).entry.end)
		};
		self.tree.node_mut(id).span = start..end;
		self.check_dups(id);
	}

	/// Skips the flow collection (or, `entry`, the flow entry) at
	/// `self.pos` that nests too deep to read; `id` becomes a null over it.
	fn flow_too_deep(&mut self, id: NodeId, n: isize, entry: bool) {
		let start = self.pos;
		self.err(start..start + utf8_len(self.b[start]), TOO_DEEP);
		self.flow += 1;
		let mut end = self.skip_flow(n, entry);
		self.flow -= 1;
		while end > start && matches!(self.b[end - 1], b' ' | b'\t' | b'\n' | b'\r') {
			end -= 1;
		}
		self.pending.clear();
		self.set(id, Value::Null, start..end, Style::Empty);
	}

	/// Moves past flow text without reading it: the collection at
	/// `self.pos` through its close, or (`entry`) up to the `,` or close
	/// that ends the entry there. Like [`Self::flow_space`] and
	/// [`Self::quoted`], it stops (`stopped`) at a line that cannot belong
	/// to the enclosing collection or continue a quoted scalar, and at the
	/// end of the text. Answers where the skipped text ends, before any
	/// white space and comments that follow it.
	fn skip_flow(&mut self, n: isize, entry: bool) -> usize {
		let mut open = 0usize;
		// Whether a node may start here: a quote opens a quoted scalar, `&`
		// and `!` a property; anywhere else they are text.
		let mut node = true;
		// Whether a plain scalar runs up to here, so that a `#` is part of
		// it; anywhere else (past white space, a line break, an indicator or
		// a closed node) it starts a comment, as in [`Self::flow_space`].
		let mut plain = false;
		let mut last = self.pos;
		let mut i = self.pos;
		while i < self.b.len() {
			let c = self.b[i];
			match c {
				b'[' | b'{' => open += 1,
				b']' | b'}' | b',' if open == 0 => break,
				b']' | b'}' => {
					open -= 1;
					if open == 0 && !entry {
						i += 1;
						last = i;
						break;
					}
				},
				b'"' | b'\'' if node => {
					let end = match self.quoted_skip(i, n) {
						Ok(end) => end,
						Err(end) => {
							self.pos = self.past_break(end);
							self.stopped = end < self.b.len();
							return end;
						},
					};
					// A `:` after it ends a key, as in `{"a":1}`.
					i = end;
					while ws(self.at(i)) {
						i += 1;
					}
					node = self.at(i) == b':';
					if node {
						i += 1;
						last = i;
					} else {
						last = end;
					}
					plain = false;
					continue;
				},
				b'&' | b'!' if node => {
					i = self.prop_end(i);
					last = i;
					plain = false;
					continue;
				},
				b'#' if !plain => {
					i = self.line_end(i);
					continue;
				},
				b'\n' | b'\r' => {
					let ls = self.past_break(i);
					let mut j = ls;
					while ws(self.at(j)) {
						j += 1;
					}
					let outside = !self.eol(j)
						&& n >= 0
						&& (j - ls) as isize <= n
						&& !matches!(self.at(j), b']' | b'}' | b',' | b'#');
					if outside || self.doc_marker(ls).is_some() {
						self.pos = ls;
						self.stopped = true;
						return last;
					}
					i = ls;
					plain = false;
					continue;
				},
				_ => {},
			}
			if ws(c) {
				plain = false;
			} else {
				let next = self.at(i + 1);
				let gap = self.eol(i + 1) || ws(next);
				node = matches!(c, b'[' | b'{' | b',')
					|| (c == b':' && (gap || flow_ind(next)))
					|| (c == b'?' && node && gap);
				plain = !node && !flow_ind(c);
				last = i + 1;
			}
			i += 1;
		}
		self.pos = i;
		last
	}

	/// Past the closing quote of the quoted scalar at `i`, read over lines
	/// like [`Self::quoted`] (`n` is its block's column) but not kept; else
	/// `Err` with where it stops: the line break before a line that cannot
	/// continue it, or the text's end.
	fn quoted_skip(&self, i: usize, n: isize) -> Result<usize, usize> {
		let q = self.b[i];
		let mut j = i + 1;
		while j < self.b.len() {
			match self.b[j] {
				b'\'' if q == b'\'' && self.at(j + 1) == b'\'' => j += 2,
				c if c == q => return Ok(j + 1),
				b'\\' if q == b'"' && !self.eol(j + 1) => j += 2,
				b'\n' | b'\r' => match self.continuation(j, n) {
					Some((next, _)) => j = next,
					None => return Err(j),
				},
				_ => j += 1,
			}
		}
		Err(self.b.len())
	}

	/// Whether a `key: value` pair starts at `self.pos` in a flow sequence.
	fn flow_pair_ahead(&self) -> bool {
		let mut i = self.pos;
		let quoted = matches!(self.at(i), b'"' | b'\'');
		if quoted {
			let Some(e) = self.quoted_end(i) else {
				return false;
			};
			i = e;
		} else if self.at(i) == b'?' && ws(self.at(i + 1)) {
			return true;
		} else if matches!(self.at(i), b'[' | b'{') {
			return false;
		} else {
			while !self.eol(i) && !flow_ind(self.b[i]) {
				if self.b[i] == b':'
					&& (self.eol(i + 1) || ws(self.at(i + 1)) || flow_ind(self.at(i + 1)))
				{
					return true;
				}
				if self.b[i] == b'#' && i > 0 && ws(self.b[i - 1]) {
					return false;
				}
				i += 1;
			}
			return false;
		}
		while ws(self.at(i)) {
			i += 1;
		}
		self.at(i) == b':'
	}

	fn flow_item(&mut self, list: NodeId, n: isize) {
		let lead = self.pos;
		let before = std::mem::take(&mut self.pending);
		let node =
			Node { comments: Comments { before, after: None }, ..Node::new(Value::Null, lead..lead) };
		let item = self.add(list, node, Meta { lead, head: lead, flow: true, ..Meta::default() });
		let pair = self.flow_pair_ahead();
		if pair && self.depth >= MAX_DEPTH {
			self.flow_too_deep(item, n, true);
		} else if pair {
			self.set(item, Value::Map, lead..lead, Style::Flow);
			self.tree.node_mut(item).inline = true;
			self.depth += 1;
			self.flow_member(item, n);
			self.depth -= 1;
			let end = self
				.tree
				.node(item)
				.children
				.last()
				.map_or(lead, |&c| self.tree.node(c).entry.end);
			self.tree.node_mut(item).span = lead..end;
		} else {
			self.flow_node(item, n);
		}
		self.close_entry(item, lead);
	}

	fn flow_member(&mut self, map: NodeId, n: isize) {
		let lead = self.pos;
		let before = std::mem::take(&mut self.pending);
		if self.at(self.pos) == b'?' && ws(self.at(self.pos + 1)) {
			self.pos += 1;
			self.skip_space();
		}
		while matches!(self.at(self.pos), b'&' | b'!') {
			self.pos = self.token_end(self.pos);
			self.skip_space();
		}
		let (span, name, key_style) = self.key_scalar(n);
		let node = Node {
			key: Some(Key { name, span: span.clone() }),
			comments: Comments { before, after: None },
			..Node::new(Value::Null, span.end..span.end)
		};
		let meta = Meta { lead, head: span.end, flow: true, key_style, ..Meta::default() };
		let id = self.add(map, node, meta);
		self.skip_space();
		if self.at(self.pos) == b':' {
			self.pos += 1;
			self.meta(id).head = self.pos;
			if self.flow_space(n) && !matches!(self.at(self.pos), b',' | b']' | b'}') {
				self.flow_node(id, n);
			} else {
				let head = self.meta[id.index()].head;
				self.set(id, Value::Null, head..head, Style::Empty);
			}
		}
		self.close_entry(id, lead);
	}

	fn flow_node(&mut self, id: NodeId, n: isize) {
		self.props(id);
		let start = self.pos;
		match self.at(start) {
			b'[' | b'{' => self.flow_coll(id, n),
			b'"' | b'\'' => self.quoted_node(id, n),
			b'*' => self.alias(id),
			b',' | b']' | b'}' => {
				let at = self.end_of_props(id).unwrap_or(start);
				self.set(id, Value::Null, at..at, Style::Empty);
			},
			_ => self.plain_node(id, n),
		}
	}

	/// Reports repeated keys of map `id` (merge keys `<<` may repeat).
	fn check_dups(&mut self, id: NodeId) {
		let node = self.tree.node(id);
		if node.value != Value::Map || node.children.len() < 2 {
			return;
		}
		let mut seen = stencil_hash::HashSet::default();
		let mut dups = Vec::new();
		for &c in &node.children {
			let key = self
				.tree
				.node(c)
				.key
				.as_ref()
				.expect("map members have keys");
			if key.name != "<<" && !seen.insert(key.name.as_str()) {
				dups.push((key.span.clone(), format!("duplicate key `{}`", key.name)));
			}
		}
		for (span, message) in dups {
			self.err(span, message);
		}
	}
}

/// Folds `>` block scalar lines (body only: up to the last non-empty one).
fn fold_block(lines: &[&str]) -> String {
	let mut out = String::new();
	let mut breaks = 0;
	let mut prev_more = false;
	let mut first = true;
	for line in lines {
		if line.is_empty() {
			breaks += 1;
			continue;
		}
		let more = line.starts_with([' ', '\t']);
		if first {
			out.extend(std::iter::repeat_n('\n', breaks));
		} else if breaks == 0 && !more && !prev_more {
			out.push(' ');
		} else {
			let n = if more || prev_more {
				breaks + 1
			} else {
				breaks
			};
			out.extend(std::iter::repeat_n('\n', n));
		}
		out.push_str(line);
		breaks = 0;
		prev_more = more;
		first = false;
	}
	out
}

/// The length of the UTF-8 sequence led by `b`.
const fn utf8_len(b: u8) -> usize {
	match b {
		0xf0.. => 4,
		0xe0.. => 3,
		0xc0.. => 2,
		_ => 1,
	}
}
