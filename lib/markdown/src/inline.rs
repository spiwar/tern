//! The inline machine: a left-to-right scanner over a leaf's text that emits
//! finished nodes (code spans, autolinks, raw HTML, math, entities, escapes,
//! swatches, breaks) and pending delimiters (`*` `_` `~~` runs, `[` / `![`
//! brackets), resolving links when their `]` arrives and emphasis with the
//! CommonMark "process emphasis" algorithm over a linked delimiter stack. The
//! flat entry list is then folded into the node tree. A `[NAME]` of a pill
//! tag ([`Pill`]) is an atom before it could open a bracket; the `[NAME:` of
//! a `[NAME: note]` is a bracket that opens the note.
//!
//! A mapped parse ([`parse_mapped`]) also records, per entry, its range of
//! the leaf text and how it renders ([`Hint`]); folding then emits the
//! leaf's runs in text coordinates, with the marks of the elements open
//! around each piece. Bytes no entry covers (trimmed spaces, indentation,
//! dropped tags) are hidden syntax.

use std::{borrow::Cow, cell::OnceCell, ops::Range};

use stencil_color::Rgba8;

use crate::{
	ImageSize, Inline, MAX_DEPTH, Math, Options, Pill,
	content::{Content, TextRuns},
	entity, is_artifact_path,
	link::{self, Refs, Target},
	location,
	map::{AtomKind, Marks, RunKind},
	tag,
};

/// Parses a leaf's inline content as `opts` say (trailing spaces, line
/// breaks and math; `skip_title` is the block parser's).
pub fn parse<'a>(content: &Content<'a>, refs: &Refs<'a, '_>, opts: Options) -> Vec<Inline<'a>> {
	let mut scanner = Scanner::new(content, refs, false, opts);
	scanner.scan();
	scanner.process_emphasis(0);
	scanner.build(None)
}

/// [`parse`], appending the content's runs (in text coordinates, sorted) to
/// `runs`.
pub fn parse_mapped<'a>(
	content: &Content<'a>,
	refs: &Refs<'a, '_>,
	opts: Options,
	runs: &mut TextRuns,
) -> Vec<Inline<'a>> {
	let mut scanner = Scanner::new(content, refs, true, opts);
	scanner.scan();
	scanner.process_emphasis(0);
	scanner.build(Some(runs))
}

/// The plain text of `nodes` (text, code, math, pill labels and link
/// content; raw HTML dropped; breaks as spaces).
pub fn plain<'a>(nodes: &[Inline<'a>]) -> Cow<'a, str> {
	match nodes {
		[Inline::Text(text)] => return text.clone(),
		[Inline::Pill { pill, .. }] => return Cow::Borrowed(pill.label()),
		_ => {},
	}
	let mut out = String::new();
	push_plain(&mut out, nodes);
	Cow::Owned(out)
}

/// Appends the plain text of `nodes` to `out`.
fn push_plain(out: &mut String, nodes: &[Inline<'_>]) {
	each_plain(nodes, &mut |s| out.push_str(s));
}

/// The characters of the plain text of `nodes` ([`plain`]), counted
/// without building it.
pub fn plain_len(nodes: &[Inline<'_>]) -> usize {
	let mut len = 0;
	each_plain(nodes, &mut |s| len += s.chars().count());
	len
}

/// Calls `f` with each piece of the plain text of `nodes` ([`plain`]), in
/// order.
fn each_plain(nodes: &[Inline<'_>], f: &mut impl FnMut(&str)) {
	for node in nodes {
		match node {
			Inline::Text(text) | Inline::Code { text, .. } => f(text),
			Inline::Math { tex, .. } => f(tex),
			Inline::Swatch { text, .. } => f(text),
			Inline::Pill { pill, .. } => f(pill.label()),
			Inline::Note { pill, content, .. } => {
				f(pill.label());
				each_plain(content, f);
			},
			Inline::Image { alt, .. } => f(alt),
			Inline::SoftBreak | Inline::Break => f(" "),
			Inline::Link { content, .. }
			| Inline::Strong(content)
			| Inline::Em(content)
			| Inline::Del(content) => each_plain(content, f),
			Inline::Html(_) => {},
		}
	}
}

/// The schemes whose links are always kept ([`allowed`]).
const KEPT: [&str; 4] = ["http", "https", "mailto", "file"];

/// Whether a link to `href` is kept: `http:`, `https:`, `mailto:`, `file:`
/// or no scheme at all.
pub fn allowed(href: &str) -> bool {
	scheme(href).is_none_or(kept)
}

/// Whether links of `scheme` are always kept ([`KEPT`]).
fn kept(scheme: &str) -> bool {
	KEPT.iter().any(|s| scheme.eq_ignore_ascii_case(s))
}

/// The URI scheme `href` starts with (before its `:`), `None` when it has
/// none.
fn scheme(href: &str) -> Option<&str> {
	let scheme = &href[..href.find(':')?];
	is_scheme(scheme).then_some(scheme)
}

/// Whether `name` is a URI scheme: a letter, then letters, digits, `+`, `.`
/// or `-`.
fn is_scheme(name: &str) -> bool {
	name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
		&& name
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
}

/// Link schemes a reader claims beyond the ones always kept ([`allowed`]).
///
/// Links to them are kept too, for the reader to act on itself (a surface
/// `md` node's `links`). Holds at most [`Self::MAX`] schemes of at most
/// [`Self::LEN`] bytes, matched case-insensitively.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Schemes([[u8; Self::LEN]; Self::MAX]);

impl Schemes {
	/// Longest scheme held, in bytes.
	pub const LEN: usize = 32;
	/// Most schemes held.
	pub const MAX: usize = 4;
	/// No scheme.
	pub const NONE: Self = Self([[0; Self::LEN]; Self::MAX]);

	/// The schemes among `names`, lowercased: the first [`Self::MAX`] that
	/// are schemes of 2 to [`Self::LEN`] bytes (one letter is a Windows
	/// drive) whose links are not kept anyway ([`allowed`]: a node claims
	/// no web or file links), repeats dropped.
	pub fn new<'n>(names: impl IntoIterator<Item = &'n str>) -> Self {
		let mut out = Self::NONE;
		let mut held = 0;
		for name in names {
			if held == Self::MAX {
				break;
			}
			if !(2..=Self::LEN).contains(&name.len())
				|| !is_scheme(name)
				|| kept(name)
				|| out.has(name)
			{
				continue;
			}
			for (to, b) in out.0[held].iter_mut().zip(name.bytes()) {
				*to = b.to_ascii_lowercase();
			}
			held += 1;
		}
		out
	}

	/// Whether no scheme is held.
	pub const fn is_empty(&self) -> bool {
		self.0[0][0] == 0
	}

	/// Whether `scheme` is one of these.
	fn has(&self, scheme: &str) -> bool {
		self.0.iter().any(|held| {
			let len = held.iter().position(|&b| b == 0).unwrap_or(Self::LEN);
			len > 0 && held[..len].eq_ignore_ascii_case(scheme.as_bytes())
		})
	}

	/// Whether `href` is a link of one of these schemes.
	pub fn claims(&self, href: &str) -> bool {
		!self.is_empty() && scheme(href).is_some_and(|s| self.has(s))
	}

	/// Whether a link to `href` is kept: one [`allowed`] always, or of one
	/// of these schemes.
	pub fn keeps(&self, href: &str) -> bool {
		allowed(href) || self.claims(href)
	}
}

/// Unicode whitespace in the CommonMark sense: the `Zs` category plus tab,
/// line feed, form feed and carriage return.
const fn is_space(c: char) -> bool {
	matches!(
		c,
		'\t' | '\n' | '\u{C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
			..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
	)
}

/// Unicode punctuation in the CommonMark sense (categories `P` and `S`):
/// ASCII punctuation and the punctuation and symbol blocks prose uses.
const fn is_punct(c: char) -> bool {
	if c.is_ascii() {
		return c.is_ascii_punctuation();
	}
	matches!(
		c,
		'\u{A1}'..='\u{A9}' |
			'\u{AB}'..='\u{AC}' |
			'\u{AE}'..='\u{B1}' |
			'\u{B4}' | '\u{B6}'..='\u{B8}' |
			'\u{BB}' | '\u{BF}' |
			'\u{D7}' | '\u{F7}' |
			'\u{2010}'..='\u{2027}' |
			'\u{2030}'..='\u{205E}' |
			'\u{20A0}'..='\u{20C0}' |
			'\u{2190}'..='\u{23FF}' |
			'\u{2500}'..='\u{27BF}' |
			'\u{2900}'..='\u{2BFF}' |
			'\u{2E00}'..='\u{2E7F}' |
			'\u{3001}'..='\u{3003}' |
			'\u{3008}'..='\u{3011}' |
			'\u{3014}'..='\u{301F}' |
			'\u{FE10}'..='\u{FE19}' |
			'\u{FE30}'..='\u{FE6B}' |
			'\u{FF01}'..='\u{FF0F}' |
			'\u{FF1A}'..='\u{FF20}' |
			'\u{FF3B}'..='\u{FF40}' |
			'\u{FF5B}'..='\u{FF65}' |
			'\u{1F300}'..='\u{1FAFF}'
	)
}

/// Inline formatting delimiter managed by [`InlineMarks`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineMark {
	/// `<u>…</u>`.
	Underline,
	/// `~~…~~`.
	Strike,
	/// `**…**`, falling back to `<strong>…</strong>` when CommonMark
	/// flanking fails.
	Bold,
	/// `*…*`, falling back to `<em>…</em>` when CommonMark flanking fails.
	Italic,
}

/// Output syntax for an [`InlineMark`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Syntax {
	Markdown,
	Html,
}

impl InlineMark {
	/// Opening and closing delimiters for `self` in `syntax`.
	const fn delims(self, syntax: Syntax) -> (&'static str, &'static str) {
		match (self, syntax) {
			(Self::Underline, _) => ("<u>", "</u>"),
			(Self::Strike, _) => ("~~", "~~"),
			(Self::Bold, Syntax::Markdown) => ("**", "**"),
			(Self::Bold, Syntax::Html) => ("<strong>", "</strong>"),
			(Self::Italic, Syntax::Markdown) => ("*", "*"),
			(Self::Italic, Syntax::Html) => ("<em>", "</em>"),
		}
	}

	const fn is_star_emphasis(self) -> bool {
		matches!(self, Self::Bold | Self::Italic)
	}
}

/// An open delimiter pushed into the output buffer.
#[derive(Clone, Copy, Debug)]
struct OpenMark {
	kind:     InlineMark,
	open_pos: usize,
	open_len: usize,
}

/// A completed `*`/`**` span awaiting the character after its closer so
/// CommonMark flanking can be checked against the text actually written.
#[derive(Clone, Copy, Debug)]
struct ClosedSpan {
	kind:      InlineMark,
	open_pos:  usize,
	open_len:  usize,
	close_pos: usize,
	close_len: usize,
}

/// Tracks open inline formatting delimiters while emitting Markdown and
/// rewrites `*`/`**` spans to `<em>`/`<strong>` when the surrounding text
/// actually written to `out` violates CommonMark flanking rules.
#[derive(Debug, Default)]
pub struct InlineMarks {
	open:    Vec<OpenMark>,
	pending: Vec<ClosedSpan>,
}

impl InlineMarks {
	/// Returns `true` when no formatting marks are currently open.
	pub const fn is_empty(&self) -> bool {
		self.open.is_empty()
	}

	/// Closes open marks from the top of the stack until every remaining open
	/// mark is present in `needed`.
	pub fn close_unneeded(&mut self, out: &mut String, needed: &[InlineMark]) {
		let keep = self
			.open
			.iter()
			.take_while(|mark| needed.contains(&mark.kind))
			.count();
		while self.open.len() > keep {
			self.pop_one(out);
		}
	}

	/// Opens every mark in `needed` that is not already open.
	pub fn open_needed(&mut self, out: &mut String, needed: &[InlineMark]) {
		for &kind in needed {
			if !self.open.iter().any(|mark| mark.kind == kind) {
				let open_pos = out.len();
				let (open_delim, _) = kind.delims(Syntax::Markdown);
				out.push_str(open_delim);
				self
					.open
					.push(OpenMark { kind, open_pos, open_len: open_delim.len() });
			}
		}
	}

	/// Closes every currently open mark. Call [`Self::settle`] once whatever
	/// follows the closed marks (or end-of-line) has been written to `out`.
	pub fn close_all(&mut self, out: &mut String) {
		while !self.open.is_empty() {
			self.pop_one(out);
		}
	}

	/// Checks every closed `*`/`**` span against the text now present in `out`
	/// and rewrites spans that fail CommonMark flanking to `<em>`/`<strong>`.
	pub fn settle(&mut self, out: &mut String) {
		if self.pending.is_empty() {
			return;
		}
		let mut i = 0;
		while i < self.pending.len() {
			let span = self.pending[i];
			i += 1;
			let open_end = span.open_pos + span.open_len;
			let close_end = span.close_pos + span.close_len;
			if open_end >= span.close_pos || close_end > out.len() {
				continue;
			}
			let before = before_star_run(out, span.open_pos);
			let Some(first_inner) = after_star_run(&out[..span.close_pos], open_end) else {
				continue;
			};
			let Some(last_inner) = before_star_run(&out[open_end..], span.close_pos - open_end) else {
				continue;
			};
			let after = after_star_run(out, close_end);
			if is_star_flanking_pair(before, first_inner, last_inner, after) {
				continue;
			}
			let (html_open, html_close) = span.kind.delims(Syntax::Html);
			// Replace the closer first so `span.open_pos` stays unchanged.
			out.replace_range(span.close_pos..close_end, html_close);
			let close_delta = html_close.len() - span.close_len;
			self.shift_after(i, span.close_pos, close_delta);
			out.replace_range(span.open_pos..open_end, html_open);
			let open_delta = html_open.len() - span.open_len;
			self.shift_after(i, span.open_pos, open_delta);
		}
		self.pending.clear();
	}

	fn pop_one(&mut self, out: &mut String) {
		let Some(mark) = self.open.pop() else {
			return;
		};
		let close_pos = out.len();
		let (_, close_delim) = mark.kind.delims(Syntax::Markdown);
		out.push_str(close_delim);
		if mark.kind.is_star_emphasis() {
			self.pending.push(ClosedSpan {
				kind: mark.kind,
				open_pos: mark.open_pos,
				open_len: mark.open_len,
				close_pos,
				close_len: close_delim.len(),
			});
		}
	}

	fn shift_after(&mut self, next_pending: usize, edit_pos: usize, delta: usize) {
		if delta == 0 {
			return;
		}
		for mark in &mut self.open {
			if mark.open_pos > edit_pos {
				mark.open_pos += delta;
			}
		}
		for span in &mut self.pending[next_pending..] {
			if span.open_pos > edit_pos {
				span.open_pos += delta;
			}
			if span.close_pos > edit_pos {
				span.close_pos += delta;
			}
		}
	}
}

/// Returns the character immediately before any contiguous unescaped `*`
/// delimiters ending at `pos` (stopping before an escaped `\*`).
fn before_star_run(s: &str, mut pos: usize) -> Option<char> {
	let bytes = s.as_bytes();
	while pos > 0 && bytes[pos - 1] == b'*' {
		let mut slashes = 0usize;
		let mut k = pos - 1;
		while k > 0 && bytes[k - 1] == b'\\' {
			slashes += 1;
			k -= 1;
		}
		if slashes % 2 == 1 {
			break;
		}
		pos -= 1;
	}
	s[..pos].chars().next_back()
}

/// Returns the character immediately after any contiguous `*` delimiters
/// starting at `pos`.
fn after_star_run(s: &str, mut pos: usize) -> Option<char> {
	let bytes = s.as_bytes();
	while pos < bytes.len() && bytes[pos] == b'*' {
		pos += 1;
	}
	s[pos..].chars().next()
}

/// CommonMark left- and right-flanking check for a `*`/`**` delimiter pair
/// (mirroring `Parser::delim_run`).
const fn is_star_flanking_pair(
	before: Option<char>,
	first_inner: char,
	last_inner: char,
	after: Option<char>,
) -> bool {
	let before_space = match before {
		Some(c) => is_space(c),
		None => true,
	};
	let before_punct = match before {
		Some(c) => is_punct(c),
		None => false,
	};
	let first_space = is_space(first_inner);
	let first_punct = is_punct(first_inner);
	let last_space = is_space(last_inner);
	let last_punct = is_punct(last_inner);
	let after_space = match after {
		Some(c) => is_space(c),
		None => true,
	};
	let after_punct = match after {
		Some(c) => is_punct(c),
		None => false,
	};
	let left_ok = !first_space && (!first_punct || before_space || before_punct);
	let right_ok = !last_space && (!last_punct || after_space || after_punct);
	left_ok && right_ok
}
/// A hex color written as 3, 6 or 8 hex digits (no `#`; the 4-digit CSS form
/// is not a swatch).
fn hex_color(hex: &str) -> Option<Rgba8> {
	if hex.len() == 4 || hex.starts_with('#') {
		return None;
	}
	Rgba8::parse_hex(hex)
}

/// The color when `code` (trimmed) is exactly `#` + 3, 6 or 8 hex digits.
fn code_swatch(code: &str) -> Option<Rgba8> {
	hex_color(code.trim().strip_prefix('#')?)
}

/// Whether `b[at..]` starts a UUID (`8-4-4-4-12` hex digits).
fn uuid_at(b: &[u8], at: usize) -> bool {
	let mut i = at;
	for (k, len) in [8, 4, 4, 4, 12].into_iter().enumerate() {
		if k > 0 {
			if b.get(i) != Some(&b'-') {
				return false;
			}
			i += 1;
		}
		if b.len() < i + len || !b[i..i + len].iter().all(u8::is_ascii_hexdigit) {
			return false;
		}
		i += len;
	}
	true
}

/// Whether `b` starts with `prefix`, ASCII case-insensitively.
fn starts_with_ci(b: &[u8], prefix: &str) -> bool {
	b.len() >= prefix.len() && b[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// Whether `b` may appear in the local part of a bare email address.
const fn is_email_local(b: u8) -> bool {
	b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-')
}

/// Whether `b` may appear in a bare email's domain label.
const fn is_email_domain(b: u8) -> bool {
	b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// Emphasis flavor of a matched delimiter pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Emph {
	/// `*` / `_`.
	Em,
	/// `**` / `__`.
	Strong,
	/// `~~`.
	Del,
}

/// A delimiter run in the entry list.
#[derive(Debug)]
struct Run {
	/// Source offset.
	start:      usize,
	/// Run length.
	len:        usize,
	/// Characters consumed from the left by closings.
	from_left:  usize,
	/// Characters consumed from the right by openings.
	from_right: usize,
	/// Closings, innermost first.
	closes:     Vec<Emph>,
	/// Openings, innermost first.
	opens:      Vec<Emph>,
}

/// A `[`, `![` or `[NAME:` in the entry list.
#[derive(Debug)]
struct Open<'a> {
	/// The opener's range.
	src:  Range<usize>,
	/// What it opens, once its end is found.
	role: Role<'a>,
}

/// What a bracket opens.
#[derive(Debug)]
enum Role<'a> {
	/// Nothing: it is text.
	Text,
	/// A link.
	Link(Target<'a>),
	/// An image.
	Image(Target<'a>),
	/// A pill tag's note.
	Note {
		/// The tag.
		pill:   Pill,
		/// Its `]` came.
		closed: bool,
	},
}

/// One scanned piece of inline content.
#[derive(Debug)]
enum Entry<'a> {
	/// A finished node.
	Node(Inline<'a>),
	/// A bare autolink or file location (a plain text inside another link).
	Bare {
		/// Link text as written.
		text:     Cow<'a, str>,
		/// Target.
		href:     Cow<'a, str>,
		/// A file location: an in-app link.
		internal: bool,
	},
	/// An emphasis delimiter run.
	Run(Run),
	/// A link, image or note opener.
	Open(Open<'a>),
	/// The `]…` that closed the innermost resolved opener.
	Close,
}

/// How an entry renders, for a mapped parse.
#[derive(Clone, Debug)]
enum Hint {
	/// Text drawn as written.
	Text,
	/// A backslash escape.
	Escape,
	/// A character reference.
	Entity,
	/// A soft line break.
	Soft,
	/// A hard break over this range (the entry's range may run on over the
	/// next line's indentation).
	Hard(Range<usize>),
	/// One atom.
	Atom(AtomKind),
	/// A code span or `<code>` element: markers around `body`, whose escapes
	/// and references are decoded when `decode`.
	Code {
		/// The code text's range.
		body:   Range<usize>,
		/// `<code>`: escapes and references decode.
		decode: bool,
	},
	/// An angle autolink: markers around `body`, drawn as a link when `link`.
	Auto {
		/// The address's range.
		body: Range<usize>,
		/// The scheme is allowed (a link).
		link: bool,
	},
	/// Delimiters, brackets and bare links: mapped from the entry itself.
	Syntax,
}

/// A delimiter-stack entry (a run that can open or close).
#[derive(Debug)]
struct Delim {
	/// Index of the run in the entry list.
	entry:     usize,
	/// `*`, `_` or `~`.
	ch:        u8,
	/// Characters not yet matched.
	len:       usize,
	/// Original run length.
	orig:      usize,
	/// Can open emphasis.
	can_open:  bool,
	/// Can close emphasis.
	can_close: bool,
	/// Previous delimiter still on the stack.
	prev:      Option<usize>,
	/// Next delimiter still on the stack.
	next:      Option<usize>,
}

/// A bracket-stack entry.
#[derive(Debug)]
struct Bracket {
	/// Index of the opener in the entry list.
	entry:  usize,
	/// `![`.
	image:  bool,
	/// Still allowed to form a link (links may not contain links).
	active: bool,
	/// Delimiter count when the bracket was pushed: delimiters from here on
	/// are inside the link text.
	bottom: usize,
	/// Offset of the link text.
	text:   usize,
	/// The pill tag whose note it opens, unless a link takes it.
	note:   Option<Pill>,
}

/// Backtick runs seen, so unmatched code-span openers do not rescan.
#[derive(Debug, Default)]
struct Ticks {
	/// A scan reached the end of the text.
	exhausted: bool,
	/// Last offset seen for a run of each length.
	last:      Vec<usize>,
}

/// The inline scanner.
struct Scanner<'s, 'a> {
	/// The leaf's content.
	content:  &'s Content<'a>,
	/// Its text.
	s:        &'s str,
	/// Link reference definitions.
	refs:     &'s Refs<'a, 's>,
	/// Scanned entries.
	entries:  Vec<Entry<'a>>,
	/// Per entry, its text range and rendering (mapped parses only).
	hints:    Option<Vec<(Range<usize>, Hint)>>,
	/// Delimiters (index = id, in source order).
	delims:   Vec<Delim>,
	/// Top of the delimiter stack.
	top:      Option<usize>,
	/// Open brackets.
	brackets: Vec<Bracket>,
	/// One of them opens a note.
	noted:    bool,
	/// Start of the text not yet emitted.
	pending:  usize,
	/// Backtick cache.
	ticks:    Ticks,
	/// Terminator cache.
	last:     Last,
	/// Trailing spaces, line breaks and math ([`Options`]).
	opts:     Options,
}

/// Offset of the last occurrence of each far-reaching terminator, found on
/// first use, so an opener with none after it fails without scanning.
#[derive(Debug, Default)]
struct Last {
	/// `>`.
	gt:        OnceCell<Option<usize>>,
	/// `-->`.
	comment:   OnceCell<Option<usize>>,
	/// `</`.
	close_tag: OnceCell<Option<usize>>,
	/// `\)`.
	paren:     OnceCell<Option<usize>>,
	/// `\]`.
	bracket:   OnceCell<Option<usize>>,
	/// `$$`.
	dollars:   OnceCell<Option<usize>>,
}

/// Whether `needle` (cached in `cell`) occurs in `s` at or after `from`.
fn occurs_from(cell: &OnceCell<Option<usize>>, s: &str, needle: &str, from: usize) -> bool {
	cell
		.get_or_init(|| s.rfind(needle))
		.is_some_and(|at| at >= from)
}

impl<'s, 'a> Scanner<'s, 'a> {
	/// A scanner over `content` parsing as `opts` say, recording hints when
	/// `mapped`.
	fn new(content: &'s Content<'a>, refs: &'s Refs<'a, 's>, mapped: bool, opts: Options) -> Self {
		Self {
			content,
			s: content.as_str(),
			refs,
			entries: Vec::new(),
			hints: mapped.then(Vec::new),
			delims: Vec::new(),
			top: None,
			brackets: Vec::new(),
			noted: false,
			pending: 0,
			ticks: Ticks::default(),
			last: Last::default(),
			opts,
		}
	}

	/// Appends an entry covering `range` of the text.
	fn push(&mut self, entry: Entry<'a>, range: Range<usize>, hint: Hint) {
		self.entries.push(entry);
		if let Some(hints) = &mut self.hints {
			hints.push((range, hint));
		}
	}

	/// Scans the whole text into entries.
	fn scan(&mut self) {
		let b = self.s.as_bytes();
		let mut pos = 0;
		while pos < b.len() {
			pos = match b[pos] {
				b'\n' => self.newline(pos),
				b'\\' => self.backslash(pos),
				b'`' => self.code_span(pos),
				b'_' | b'~' if let Some(end) = self.bare_location(pos) => end,
				b'*' | b'_' | b'~' => self.delim_run(pos),
				b'[' => self
					.pill(pos)
					.unwrap_or_else(|| self.open_bracket(pos..pos + 1, None)),
				b'!' if b.get(pos + 1) == Some(&b'[') => self.open_bracket(pos..pos + 2, None),
				b']' => self.close_bracket(pos),
				b'<' => self.angle(pos),
				b'&' => self.entity(pos),
				b'$' => self.dollar(pos),
				b'#' => self.swatch(pos),
				c => self.word(pos, c),
			};
		}
		// A note still open runs to the end, so a streamed one is a pill from
		// its first word on.
		let open = self
			.brackets
			.iter()
			.find_map(|bracket| Some((bracket.note?, bracket.entry, bracket.bottom)));
		match open {
			Some((pill, entry, bottom)) => self.end_note(pill, entry, bottom, b.len()..b.len()),
			None => self.flush(b.len(), false),
		}
	}

	/// Emits the pending text up to `end`, trimming trailing spaces and tabs
	/// when `end` is a line ending.
	fn flush(&mut self, end: usize, trim: bool) {
		let b = self.s.as_bytes();
		let mut end = end;
		if trim {
			while end > self.pending && matches!(b[end - 1], b' ' | b'\t') {
				end -= 1;
			}
		}
		if end > self.pending {
			let text = self.content.cow(self.pending..end);
			self.push(Entry::Node(Inline::Text(text)), self.pending..end, Hint::Text);
		}
	}

	/// Emits the pending text before `start`, then `entry` (rendering as
	/// `hint`); the text resumes at `end`.
	fn emit(&mut self, start: usize, end: usize, entry: Entry<'a>, hint: Hint) -> usize {
		self.flush(start, false);
		self.push(entry, start..end, hint);
		self.pending = end;
		end
	}

	/// Offset past the spaces and tabs at `at`.
	fn skip_indent(&self, at: usize) -> usize {
		at + self.s.as_bytes()[at..]
			.iter()
			.take_while(|&&c| c == b' ' || c == b'\t')
			.count()
	}

	/// A line ending: soft break, or hard break after two spaces (any with
	/// `breaks`).
	fn newline(&mut self, pos: usize) -> usize {
		let b = self.s.as_bytes();
		let hard = self.opts.breaks || (pos >= 2 && b[pos - 1] == b' ' && b[pos - 2] == b' ');
		self.flush(pos, hard || !self.opts.trailing_spaces);
		if hard {
			let mut spaces = pos;
			while spaces > self.pending && matches!(b[spaces - 1], b' ' | b'\t') {
				spaces -= 1;
			}
			self.push(Entry::Node(Inline::Break), pos..pos + 1, Hint::Hard(spaces..pos + 1));
		} else {
			self.push(Entry::Node(Inline::SoftBreak), pos..pos + 1, Hint::Soft);
		}
		self.pending = self.skip_indent(pos + 1);
		self.pending
	}

	/// `\`: `\(` / `\[` math, hard break, escaped punctuation, or a literal
	/// backslash.
	fn backslash(&mut self, pos: usize) -> usize {
		let next = self.s.as_bytes().get(pos + 1).copied();
		if matches!(next, Some(b'(' | b'['))
			&& let Some(end) = self.math(pos)
		{
			return end;
		}
		match next {
			Some(b'\n') => {
				let end = self.skip_indent(pos + 2);
				self.emit(pos, end, Entry::Node(Inline::Break), Hint::Hard(pos..pos + 2))
			},
			Some(c) if c.is_ascii_punctuation() => {
				let text = self.content.cow(pos + 1..pos + 2);
				self.emit(pos, pos + 2, Entry::Node(Inline::Text(text)), Hint::Escape)
			},
			_ => pos + 1,
		}
	}

	/// A math span at `pos`, emitted; `None` when there is none or the
	/// options read no math.
	fn math(&mut self, pos: usize) -> Option<usize> {
		if self.opts.math == Math::Off {
			return None;
		}
		let far_closer = match self.s.as_bytes().get(pos..pos + 2) {
			Some(b"\\(") => Some((&self.last.paren, "\\)")),
			Some(b"\\[") => Some((&self.last.bracket, "\\]")),
			Some(b"$$") => Some((&self.last.dollars, "$$")),
			_ => None,
		};
		if let Some((cell, closer)) = far_closer
			&& !occurs_from(cell, self.s, closer, pos + 2)
		{
			return None;
		}
		let span = self.opts.math.span(self.s, pos)?;
		let tex = self.content.cow(span.body);
		let node = Entry::Node(Inline::Math { tex, display: span.display });
		Some(self.emit(pos, span.end, node, Hint::Atom(AtomKind::Math)))
	}

	/// The pill tag at `pos` ([`Pill::tag`]): a `[NAME]` emitted as a pill, a
	/// `[NAME:` as the bracket that opens its note. `None` when there is
	/// none, a link takes the `[NAME]` (`(` or `[` follows it, or a reference
	/// definition names it), or the `[NAME:` is inside a note.
	fn pill(&mut self, pos: usize) -> Option<usize> {
		let b = self.s.as_bytes();
		let (pill, len) = Pill::tag(&self.s[pos..])?;
		let end = pos + len;
		if b[end - 1] == b':' {
			return (!self.noted).then(|| self.open_bracket(pos..end, Some(pill)));
		}
		if matches!(b.get(end), Some(b'(' | b'['))
			|| self.refs.get(&self.s[pos + 1..end - 1]).is_some()
		{
			return None;
		}
		let text = self.content.cow(pos..end);
		Some(self.emit(
			pos,
			end,
			Entry::Node(Inline::Pill { pill, text }),
			Hint::Atom(AtomKind::Pill),
		))
	}

	/// `$`: a math span, or a literal dollar.
	fn dollar(&mut self, pos: usize) -> usize {
		self.math(pos).unwrap_or(pos + 1)
	}

	/// Offset of the next backtick run of exactly `len` at or after `from`.
	fn closing_ticks(&mut self, from: usize, len: usize) -> Option<usize> {
		if self.ticks.exhausted && self.ticks.last.get(len).is_none_or(|&at| at < from) {
			return None;
		}
		let b = self.s.as_bytes();
		let mut i = from;
		while let Some(off) = b[i..].iter().position(|&c| c == b'`') {
			let start = i + off;
			let run = b[start..].iter().take_while(|&&c| c == b'`').count();
			if self.ticks.last.len() <= run {
				self.ticks.last.resize(run + 1, 0);
			}
			self.ticks.last[run] = start;
			if run == len {
				return Some(start);
			}
			i = start + run;
		}
		self.ticks.exhausted = true;
		None
	}

	/// A code span, or a literal backtick run.
	fn code_span(&mut self, pos: usize) -> usize {
		let b = self.s.as_bytes();
		let len = b[pos..].iter().take_while(|&&c| c == b'`').count();
		let Some(close) = self.closing_ticks(pos + len, len) else {
			return pos + len;
		};
		let mut body = pos + len..close;
		let spacey = |c: u8| c == b' ' || c == b'\n';
		if body.len() >= 2
			&& spacey(b[body.start])
			&& spacey(b[body.end - 1])
			&& !b[body.clone()].iter().all(|&c| spacey(c))
		{
			body = body.start + 1..body.end - 1;
		}
		let raw = &self.s[body.clone()];
		let text = if raw.contains('\n') {
			Cow::Owned(raw.replace('\n', " "))
		} else {
			self.content.cow(body.clone())
		};
		self.emit(pos, close + len, Entry::Node(code(text)), Hint::Code { body, decode: false })
	}

	/// A `*`, `_` or `~` run: a delimiter when it can open or close,
	/// otherwise literal text.
	fn delim_run(&mut self, pos: usize) -> usize {
		let b = self.s.as_bytes();
		let ch = b[pos];
		let len = b[pos..].iter().take_while(|&&c| c == ch).count();
		let end = pos + len;
		let before = self.s[..pos].chars().next_back();
		let after = self.s[end..].chars().next();
		let (can_open, can_close) = if ch == b'~' {
			if len != 2 {
				return end;
			}
			(after.is_some_and(|c| !c.is_whitespace()), before.is_some_and(|c| !c.is_whitespace()))
		} else {
			let space_before = before.is_none_or(is_space);
			let space_after = after.is_none_or(is_space);
			let punct_before = before.is_some_and(is_punct);
			let punct_after = after.is_some_and(is_punct);
			let left = !space_after && (!punct_after || space_before || punct_before);
			let right = !space_before && (!punct_before || space_after || punct_after);
			if ch == b'*' {
				(left, right)
			} else {
				(left && (!right || punct_before), right && (!left || punct_after))
			}
		};
		if !can_open && !can_close {
			return end;
		}
		let run = Run {
			start: pos,
			len,
			from_left: 0,
			from_right: 0,
			closes: Vec::new(),
			opens: Vec::new(),
		};
		self.emit(pos, end, Entry::Run(run), Hint::Syntax);
		let id = self.delims.len();
		if let Some(top) = self.top {
			self.delims[top].next = Some(id);
		}
		self.delims.push(Delim {
			entry: self.entries.len() - 1,
			ch,
			len,
			orig: len,
			can_open,
			can_close,
			prev: self.top,
			next: None,
		});
		self.top = Some(id);
		end
	}

	/// The opener `src`: `[`, `![`, or the `[NAME:` of the pill tag `note`.
	fn open_bracket(&mut self, src: Range<usize>, note: Option<Pill>) -> usize {
		let Range { start, end } = src;
		let image = self.s.as_bytes()[start] == b'!';
		let open = Entry::Open(Open { src, role: Role::Text });
		self.emit(start, end, open, Hint::Syntax);
		self.noted |= note.is_some();
		self.brackets.push(Bracket {
			entry: self.entries.len() - 1,
			image,
			active: true,
			bottom: self.delims.len(),
			text: start + if image { 2 } else { 1 },
			note,
		});
		end
	}

	/// `]`: closes the innermost bracket as a link or image when an inline
	/// target or a matching reference follows, else as the note it opens;
	/// otherwise literal.
	fn close_bracket(&mut self, pos: usize) -> usize {
		let Some(bracket) = self.brackets.pop() else {
			return pos + 1;
		};
		if bracket.note.is_some() {
			self.noted = false;
		}
		let resolved = if bracket.active {
			self
				.inline_target(pos + 1)
				.or_else(|| self.reference_target(bracket.text, pos))
		} else {
			None
		};
		let Some((target, end)) = resolved else {
			if let Some(pill) = bracket.note {
				self.end_note(pill, bracket.entry, bracket.bottom, pos..pos + 1);
			}
			return pos + 1;
		};
		self.flush(pos, false);
		self.process_emphasis(bracket.bottom);
		if let Entry::Open(open) = &mut self.entries[bracket.entry] {
			open.role = if bracket.image {
				Role::Image(target)
			} else {
				Role::Link(target)
			};
		}
		self.push(Entry::Close, pos..end, Hint::Syntax);
		self.pending = end;
		if !bracket.image {
			for b in &mut self.brackets {
				if !b.image {
					b.active = false;
				}
			}
		}
		end
	}

	/// Ends the note of `pill` that the opener at `entry` opens, with the
	/// delimiters from `bottom` on inside it, at its `]` (`close`, empty at
	/// the end of the text when none came).
	fn end_note(&mut self, pill: Pill, entry: usize, bottom: usize, close: Range<usize>) {
		self.flush(close.start, false);
		self.process_emphasis(bottom);
		if let Entry::Open(open) = &mut self.entries[entry] {
			open.role = Role::Note { pill, closed: !close.is_empty() };
		}
		self.pending = close.end;
		self.push(Entry::Close, close, Hint::Text);
	}

	/// An inline target `(dest "title")` at `at`.
	fn inline_target(&self, at: usize) -> Option<(Target<'a>, usize)> {
		let (s, b) = (self.s, self.s.as_bytes());
		if b.get(at) != Some(&b'(') {
			return None;
		}
		let (i, _) = link::skip_space(s, at + 1);
		if b.get(i) == Some(&b')') {
			return Some((Target { href: Cow::Borrowed(""), title: None }, i + 1));
		}
		let (dest, after) = link::destination(s, i)?;
		let (mut k, spaced) = link::skip_space(s, after);
		let mut title = None;
		if spaced && let Some((range, end)) = link::title(s, k) {
			title = Some(link::unescape(self.content, range));
			k = link::skip_space(s, end).0;
		}
		if b.get(k) != Some(&b')') {
			return None;
		}
		Some((Target { href: link::unescape(self.content, dest), title }, k + 1))
	}

	/// A reference target after the `]` at `close`: full `[label]`,
	/// collapsed `[]`, or shortcut (the link text itself).
	fn reference_target(&self, text: usize, close: usize) -> Option<(Target<'a>, usize)> {
		let at = close + 1;
		if let Some((label, end)) = link::label(self.s, at) {
			return self.refs.get(&self.s[label]).map(|t| (t, end));
		}
		let end = if self.s[at..].starts_with("[]") {
			at + 2
		} else {
			at
		};
		self.refs.get(&self.s[text..close]).map(|t| (t, end))
	}

	/// `<`: autolink, raw HTML (with omp's `<br>` / `<code>` / `<span>`
	/// normalizations, and `<img>` tags as images), or a literal `<`.
	fn angle(&mut self, pos: usize) -> usize {
		if let Some(end) = self.autolink(pos) {
			return end;
		}
		let rest = &self.s[pos..];
		if rest.starts_with("<!--")
			&& occurs_from(&self.last.comment, self.s, "-->", pos + 4)
			&& let Some(len) = tag::comment_len(rest)
		{
			let raw = self.content.cow(pos..pos + len);
			let node = Entry::Node(Inline::Html(raw));
			return self.emit(pos, pos + len, node, Hint::Atom(AtomKind::Html));
		}
		if !occurs_from(&self.last.gt, self.s, ">", pos) {
			return pos + 1;
		}
		let Some(len) = tag::tag_len(rest) else {
			return pos + 1;
		};
		let raw = &rest[..len];
		let name = tag::tag_name(raw);
		let end = pos + len;
		if name.eq_ignore_ascii_case("br") {
			return self.emit(pos, end, Entry::Node(Inline::Break), Hint::Hard(pos..end));
		}
		if name.eq_ignore_ascii_case("span") || name.eq_ignore_ascii_case("text") {
			self.flush(pos, false);
			self.pending = end;
			return end;
		}
		if name.eq_ignore_ascii_case("code") {
			let close = (!tag::is_closing(raw) && !tag::is_self_closing(raw))
				.then(|| self.closing_code(end))
				.flatten();
			let Some((close, after)) = close else {
				self.flush(pos, false);
				self.pending = end;
				return end;
			};
			let text = link::unescape(self.content, end..close);
			let text = if text.contains('\n') {
				Cow::Owned(text.replace('\n', " "))
			} else {
				text
			};
			let hint = Hint::Code { body: end..close, decode: true };
			return self.emit(pos, after, Entry::Node(code(text)), hint);
		}
		let raw = self.content.cow(pos..end);
		if name.eq_ignore_ascii_case("img")
			&& let Some(img) = tag_img(&raw)
		{
			let tag::Img { src, alt, title, size } = img;
			let node = Inline::Image { alt, src, title, size, tag: Some(raw) };
			return self.emit(pos, end, Entry::Node(node), Hint::Atom(AtomKind::Image));
		}
		self.emit(pos, end, Entry::Node(Inline::Html(raw)), Hint::Atom(AtomKind::Html))
	}

	/// The first `</code>` at or after `from`: its offset and the offset past
	/// it.
	fn closing_code(&self, from: usize) -> Option<(usize, usize)> {
		if !occurs_from(&self.last.close_tag, self.s, "</", from) {
			return None;
		}
		self.s[from..].match_indices("</").find_map(|(i, _)| {
			let at = from + i;
			let len = tag::tag_len(&self.s[at..])?;
			tag::tag_name(&self.s[at..at + len])
				.eq_ignore_ascii_case("code")
				.then_some((at, at + len))
		})
	}

	/// An angle autolink `<scheme:…>` or `<local@domain>`, emitted.
	fn autolink(&mut self, pos: usize) -> Option<usize> {
		let b = self.s.as_bytes();
		let start = pos + 1;
		let scheme = b[start..]
			.iter()
			.enumerate()
			.take_while(|&(i, c)| {
				c.is_ascii_alphabetic()
					|| (i > 0 && (c.is_ascii_digit() || matches!(c, b'+' | b'.' | b'-')))
			})
			.count();
		// A drive path in URL form, as emitted by Windows tools, starts
		// with `/C:/` rather than a URI scheme. Keep the slash for the host.
		let drive = matches!(&b[start..], [b'/', letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic());
		if drive || ((2..=32).contains(&scheme) && b.get(start + scheme) == Some(&b':')) {
			let len = b[start + scheme + 1..]
				.iter()
				.take_while(|&&c| c > b' ' && c != b'<' && c != b'>' && c != 0x7f)
				.count();
			let close = start + scheme + 1 + len;
			if b.get(close) == Some(&b'>') {
				let text = self.content.cow(start..close);
				let link = self.opts.schemes.keeps(&text);
				let entry = if link {
					Inline::Link {
						content:  vec![Inline::Text(text.clone())],
						href:     text,
						title:    None,
						internal: false,
					}
				} else {
					Inline::Text(text)
				};
				let hint = Hint::Auto { body: start..close, link };
				return Some(self.emit(pos, close + 1, Entry::Node(entry), hint));
			}
		}
		let close = start + self.email_len(start)?;
		if b.get(close) != Some(&b'>') {
			return None;
		}
		let text = self.content.cow(start..close);
		let href = Cow::Owned(format!("mailto:{text}"));
		let entry =
			Inline::Link { content: vec![Inline::Text(text)], href, title: None, internal: false };
		let hint = Hint::Auto { body: start..close, link: true };
		Some(self.emit(pos, close + 1, Entry::Node(entry), hint))
	}

	/// Length of the CommonMark autolink email address at `at`.
	fn email_len(&self, at: usize) -> Option<usize> {
		let b = self.s.as_bytes();
		let local = b[at..]
			.iter()
			.take_while(|&&c| c.is_ascii_alphanumeric() || b".!#$%&'*+/=?^_`{|}~-".contains(&c))
			.count();
		if local == 0 || b.get(at + local) != Some(&b'@') {
			return None;
		}
		let mut i = at + local + 1;
		loop {
			let label = b[i..]
				.iter()
				.take(63)
				.take_while(|&&c| c.is_ascii_alphanumeric() || c == b'-')
				.count();
			if label == 0 || b[i] == b'-' || b[i + label - 1] == b'-' {
				return None;
			}
			i += label;
			if b.get(i) == Some(&b'.') && b.get(i + 1).is_some_and(u8::is_ascii_alphanumeric) {
				i += 1;
			} else {
				return Some(i - at);
			}
		}
	}

	/// `&`: a character reference, or a literal ampersand.
	fn entity(&mut self, pos: usize) -> usize {
		match entity::decode(&self.s[pos..]) {
			Some((text, len)) => {
				self.emit(pos, pos + len, Entry::Node(Inline::Text(text)), Hint::Entity)
			},
			None => pos + 1,
		}
	}

	/// `#`: a hex color swatch (`#RGB` with a hex letter, `#RRGGBB`,
	/// `#RRGGBBAA`) not glued to a word, `#`, `&` or a UUID; otherwise a
	/// literal `#`.
	fn swatch(&mut self, pos: usize) -> usize {
		let b = self.s.as_bytes();
		let glued = self.s[..pos]
			.chars()
			.next_back()
			.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '#' | '&'));
		if glued || uuid_at(b, pos + 1) {
			return pos + 1;
		}
		let digits = b[pos + 1..]
			.iter()
			.take_while(|c| c.is_ascii_hexdigit())
			.count();
		let end = pos + 1 + digits;
		let hex = &self.s[pos + 1..end];
		let word_after = b
			.get(end)
			.is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_');
		let needs_letter = digits == 3 && hex.bytes().all(|c| c.is_ascii_digit());
		if word_after || needs_letter {
			return pos + 1;
		}
		match (hex_color(hex), self.content.slice(pos..end)) {
			(Some(color), Some(text)) => {
				let node = Entry::Node(Inline::Swatch { color, text });
				self.emit(pos, end, node, Hint::Atom(AtomKind::Swatch))
			},
			_ => pos + 1,
		}
	}

	/// Any other byte: a bare URL or email may start here.
	fn word(&mut self, pos: usize, c: u8) -> usize {
		if matches!(c, b'h' | b'H' | b'f' | b'F' | b'w' | b'W')
			&& let Some(end) = self.bare_url(pos)
		{
			return end;
		}
		if (c.is_ascii_alphanumeric() || matches!(c, b'/' | b'.' | b'@' | b'+' | b'-'))
			&& let Some(end) = self.bare_location(pos)
		{
			return end;
		}
		let word_start = pos
			.checked_sub(1)
			.is_none_or(|p| !is_email_local(self.s.as_bytes()[p]) || self.s.as_bytes()[p] == b'_');
		if c.is_ascii_alphanumeric()
			&& word_start
			&& let Some(end) = self.bare_email(pos)
		{
			return end;
		}
		pos + 1
	}

	/// A bare file location (`src/foo.ts:42`, [`location`]) at `pos`, between
	/// its boundaries: an in-app link to it (text inside another link).
	fn bare_location(&mut self, pos: usize) -> Option<usize> {
		if self.opts.skip_bare_locations {
			return None;
		}
		let (loc, end) = location::bare(self.s, pos)?;
		let text = self.content.cow(pos..end);
		let href = Cow::Owned(loc.href(self.s));
		Some(self.emit(pos, end, Entry::Bare { text, href, internal: true }, Hint::Syntax))
	}

	/// A GFM bare URL (`http://`, `https://`, `ftp://`, `www.`), or a bare
	/// `file://` URL as omp writes local pages, at a left
	/// boundary (start, whitespace, `*`, `_`, `~`, `(`), trimmed of trailing
	/// punctuation and quotes, unbalanced `)` and an entity-like `&name;`.
	/// Inside link text it ends before `]`, so the enclosing link still closes.
	///
	/// Unlike GFM, it also ends before an unbalanced `)` that non-ASCII text
	/// follows: Korean attaches particles to it (`PR(https://x/1)은`).
	fn bare_url(&mut self, pos: usize) -> Option<usize> {
		let b = &self.s.as_bytes()[pos..];
		let www = starts_with_ci(b, "www.");
		let scheme = if www {
			4
		} else {
			["http://", "https://", "ftp://", "file://"]
				.into_iter()
				.find(|p| starts_with_ci(b, p))?
				.len()
		};
		let bounded = self.s[..pos]
			.chars()
			.next_back()
			.is_none_or(|c| c.is_whitespace() || matches!(c, '*' | '_' | '~' | '('));
		if !bounded {
			return None;
		}
		let rest = &self.s[pos..];
		let in_brackets = !self.brackets.is_empty();
		// One pass, so unspaced text with many URLs stays linear. The trim
		// below drops the unbalanced `)` it stops after.
		let mut depth = 0usize;
		let mut unbalanced = false;
		let mut end = rest
			.find(|c: char| {
				if c.is_whitespace()
					|| c == '<'
					|| (in_brackets && c == ']')
					|| (unbalanced && !c.is_ascii())
				{
					return true;
				}
				unbalanced = c == ')' && depth == 0;
				match c {
					'(' => depth += 1,
					')' => depth = depth.saturating_sub(1),
					_ => {},
				}
				false
			})
			.unwrap_or(rest.len());
		let opens = xutf::UnitSet::new(b"(").count::<xutf::Utf8>(&rest.as_bytes()[..end]);
		let mut closes = xutf::UnitSet::new(b")").count::<xutf::Utf8>(&rest.as_bytes()[..end]);
		while end > scheme {
			match rest.as_bytes()[end - 1] {
				b';' => {
					let name = rest.as_bytes()[..end - 1]
						.iter()
						.rev()
						.take_while(|c| c.is_ascii_alphanumeric())
						.count();
					let amp = end - 1 - name;
					end = if name > 0 && amp > 0 && rest.as_bytes()[amp - 1] == b'&' {
						amp - 1
					} else {
						end - 1
					};
				},
				b'.' | b',' | b':' | b'!' | b'?' | b'*' | b'_' | b'~' | b'\'' | b'"' => end -= 1,
				b')' if closes > opens => {
					closes -= 1;
					end -= 1;
				},
				_ => break,
			}
		}
		if end <= scheme {
			return None;
		}
		let text = self.content.cow(pos..pos + end);
		let href = if www {
			Cow::Owned(format!("http://{text}"))
		} else {
			text.clone()
		};
		let (entry, hint) = if allowed(&href) {
			(Entry::Bare { text, href, internal: false }, Hint::Syntax)
		} else {
			(Entry::Node(Inline::Text(text)), Hint::Text)
		};
		Some(self.emit(pos, pos + end, entry, hint))
	}

	/// A GFM bare email address `local@domain.tld` starting a word.
	fn bare_email(&mut self, pos: usize) -> Option<usize> {
		let b = self.s.as_bytes();
		let local = b[pos..].iter().take_while(|&&c| is_email_local(c)).count();
		if b.get(pos + local) != Some(&b'@') {
			return None;
		}
		let label = |at: usize| b[at..].iter().take_while(|&&c| is_email_domain(c)).count();
		let mut end = pos + local + 1;
		let first = label(end);
		if first == 0 {
			return None;
		}
		end += first;
		let mut dots = 0;
		while b.get(end) == Some(&b'.') && label(end + 1) > 0 {
			end += 1 + label(end + 1);
			dots += 1;
		}
		if dots == 0 || matches!(b[end - 1], b'-' | b'_') {
			return None;
		}
		let text = self.content.cow(pos..end);
		let href = Cow::Owned(format!("mailto:{text}"));
		Some(self.emit(pos, end, Entry::Bare { text, href, internal: false }, Hint::Syntax))
	}

	/// Removes delimiter `id` from the stack.
	fn unlink(&mut self, id: usize) {
		let (prev, next) = (self.delims[id].prev, self.delims[id].next);
		if let Some(p) = prev {
			self.delims[p].next = next;
		}
		match next {
			Some(n) => self.delims[n].prev = prev,
			None => self.top = prev,
		}
	}

	/// The CommonMark "process emphasis" procedure over the delimiters with
	/// id `bottom` and above; they are all removed afterwards.
	fn process_emphasis(&mut self, bottom: usize) {
		let mut floors = [[[bottom; 2]; 3]; 3];
		let mut first = None;
		let mut cur = self.top;
		while let Some(c) = cur.filter(|&c| c >= bottom) {
			first = Some(c);
			cur = self.delims[c].prev;
		}
		let mut closer = first;
		while let Some(c) = closer {
			let d = &self.delims[c];
			if !d.can_close {
				closer = d.next;
				continue;
			}
			let class = match d.ch {
				b'*' => 0,
				b'_' => 1,
				_ => 2,
			};
			let slot = (class, d.orig % 3, usize::from(d.can_open));
			let floor = floors[slot.0][slot.1][slot.2];
			let mut opener = d.prev;
			let mut found = None;
			while let Some(o) = opener.filter(|&o| o >= floor) {
				let od = &self.delims[o];
				let odd_ok = !(d.can_open || od.can_close)
					|| d.orig.is_multiple_of(3)
					|| !(od.orig + d.orig).is_multiple_of(3);
				if od.ch == d.ch && od.can_open && (d.ch == b'~' || odd_ok) {
					found = Some(o);
					break;
				}
				opener = od.prev;
			}
			let Some(o) = found else {
				floors[slot.0][slot.1][slot.2] = c;
				let next = self.delims[c].next;
				if !self.delims[c].can_open {
					self.unlink(c);
				}
				closer = next;
				continue;
			};
			let ch = self.delims[c].ch;
			let n = if ch == b'~' || (self.delims[o].len >= 2 && self.delims[c].len >= 2) {
				2
			} else {
				1
			};
			let emph = match (ch, n) {
				(b'~', _) => Emph::Del,
				(_, 2) => Emph::Strong,
				_ => Emph::Em,
			};
			self.delims[o].len -= n;
			self.delims[c].len -= n;
			if let Entry::Run(run) = &mut self.entries[self.delims[o].entry] {
				run.opens.push(emph);
				run.from_right += n;
			}
			if let Entry::Run(run) = &mut self.entries[self.delims[c].entry] {
				run.closes.push(emph);
				run.from_left += n;
			}
			let mut between = self.delims[o].next;
			while let Some(x) = between.filter(|&x| x != c) {
				between = self.delims[x].next;
				self.unlink(x);
			}
			if self.delims[o].len == 0 {
				self.unlink(o);
			}
			closer = if self.delims[c].len == 0 {
				let next = self.delims[c].next;
				self.unlink(c);
				next
			} else {
				Some(c)
			};
		}
		while let Some(t) = self.top.filter(|&t| t >= bottom) {
			self.unlink(t);
		}
	}

	/// Folds the entries into the node tree, emitting the runs into `runs`
	/// for a mapped parse.
	fn build(self, runs: Option<&mut TextRuns>) -> Vec<Inline<'a>> {
		let content = self.content;
		let s = self.s;
		let schemes = self.opts.schemes;
		let mut tree = Tree { schemes, ..Tree::default() };
		let mut emit = runs.map(|out| Emit { out, frames: Vec::new(), image: None, schemes });
		let mut hints = self.hints.unwrap_or_default().into_iter();
		for entry in self.entries {
			let hint = hints.next();
			if let (Some(emit), Some((range, hint))) = (&mut emit, hint) {
				emit.entry(s, &entry, range, hint, tree.links);
			}
			match entry {
				Entry::Node(node) => tree.push(node),
				Entry::Bare { text, href, internal } if tree.links == 0 => {
					tree.push(Inline::Link {
						content: vec![Inline::Text(text)],
						href,
						title: None,
						internal,
					});
				},
				Entry::Bare { text, .. } => tree.push(Inline::Text(text)),
				Entry::Run(run) => {
					for _ in &run.closes {
						tree.close();
					}
					let text = run.start + run.from_left..run.start + run.len - run.from_right;
					if !text.is_empty() {
						tree.push(Inline::Text(content.cow(text)));
					}
					for &emph in run.opens.iter().rev() {
						tree.open(Frame::Emph(emph));
					}
				},
				Entry::Open(Open { src, role }) => match role {
					Role::Text => tree.push(Inline::Text(content.cow(src))),
					Role::Link(target) => {
						tree.open(Frame::Link(target));
						// A tag the link took is text in it.
						let tag = src.start + 1..src.end;
						if !tag.is_empty() {
							tree.push(Inline::Text(content.cow(tag)));
						}
					},
					Role::Image(target) => tree.open(Frame::Image(target)),
					Role::Note { pill, closed } => {
						tree.open(Frame::Note { pill, tag: content.cow(src), closed });
					},
				},
				Entry::Close => tree.close(),
			}
		}
		while !tree.stack.is_empty() {
			tree.close();
		}
		tree.root
	}
}

impl Emph {
	/// The construct's mark.
	const fn mark(self) -> Marks {
		match self {
			Self::Em => Marks::EM,
			Self::Strong => Marks::STRONG,
			Self::Del => Marks::DEL,
		}
	}

	/// Delimiter characters one side of the construct takes.
	const fn width(self) -> usize {
		match self {
			Self::Em => 1,
			Self::Strong | Self::Del => 2,
		}
	}
}

/// Emits a mapped parse's runs while the entries fold, tracking the
/// elements open around each piece (mirroring [`Tree`]'s stack).
struct Emit<'r> {
	/// The leaf's runs.
	out:     &'r mut TextRuns,
	/// Per open element: the marks inside it, and its opening delimiter's
	/// run with its mark when it forms a pair.
	frames:  Vec<(Marks, Option<(usize, Marks)>)>,
	/// The outermost open image: its frame depth and text start (an image
	/// is one atom, so nothing inside it is emitted).
	image:   Option<(usize, usize)>,
	/// The link schemes kept beyond the usual ones.
	schemes: Schemes,
}

impl Emit<'_> {
	/// The marks at the current position.
	fn marks(&self) -> Marks {
		self.frames.last().map_or(Marks::NONE, |f| f.0)
	}

	/// Appends a run (none inside an image or when empty); returns its index.
	fn put(&mut self, range: Range<usize>, kind: RunKind) -> Option<usize> {
		(self.image.is_none() && !range.is_empty()).then(|| self.out.push(range, kind))
	}

	/// Records a pair of delimiter runs.
	fn pair(&mut self, open: Option<usize>, close: Option<usize>, mark: Marks) {
		if let (Some(open), Some(close)) = (open, close) {
			self.out.pairs.push((open, close, mark));
		}
	}

	/// Opens an element whose content carries `mark` (added to the marks
	/// around it); `marker` is its opening delimiter run when it pairs.
	fn open(&mut self, mark: Marks, marker: Option<usize>, pairs: bool) {
		let inner = self.marks() | mark;
		let own = marker.filter(|_| pairs).map(|m| (m, mark));
		self.frames.push((inner, own));
	}

	/// Closes the innermost element; `closer` is its closing delimiter run.
	fn close(&mut self, closer: Option<usize>) {
		if let Some((_, Some((open, mark)))) = self.frames.pop() {
			self.pair(Some(open), closer, mark);
		}
	}

	/// Code text runs over `body`: text, line endings as soft breaks, and
	/// for `<code>` (`decode`) escapes and references as their own runs
	/// (mirroring [`link::unescape`]).
	fn code(&mut self, s: &str, body: Range<usize>, marks: Marks, decode: bool) {
		let b = s.as_bytes();
		let mut i = body.start;
		let mut plain = i;
		while i < body.end {
			let special = match b[i] {
				b'\n' => Some((1, RunKind::SoftBreak)),
				b'\\' if decode && i + 1 < body.end && b[i + 1].is_ascii_punctuation() => {
					Some((2, RunKind::Escape))
				},
				b'&' if decode => {
					entity::decode(&s[i..body.end]).map(|(_, len)| (len, RunKind::Entity))
				},
				_ => None,
			};
			match special {
				Some((len, kind)) => {
					self.put(plain..i, RunKind::Text(marks));
					self.put(i..i + len, kind);
					i += len;
					plain = i;
				},
				None => i += 1,
			}
		}
		self.put(plain..body.end, RunKind::Text(marks));
	}

	/// Emits the runs of one entry covering `range` and rendering as `hint`;
	/// `links` is the number of links open around it.
	fn entry(&mut self, s: &str, entry: &Entry<'_>, range: Range<usize>, hint: Hint, links: usize) {
		let marks = self.marks();
		match (entry, hint) {
			(_, Hint::Text) => {
				self.put(range, RunKind::Text(marks));
			},
			(_, Hint::Escape) => {
				self.put(range, RunKind::Escape);
			},
			(_, Hint::Entity) => {
				self.put(range, RunKind::Entity);
			},
			(_, Hint::Soft) => {
				self.put(range, RunKind::SoftBreak);
			},
			(_, Hint::Hard(range)) => {
				self.put(range, RunKind::Break);
			},
			(_, Hint::Atom(kind)) => {
				self.put(range, RunKind::Atom(kind));
			},
			(_, Hint::Code { body, decode }) => {
				let open = self.put(range.start..body.start, RunKind::Marker);
				self.code(s, body.clone(), marks | Marks::CODE, decode);
				let close = self.put(body.end..range.end, RunKind::Marker);
				self.pair(open, close, Marks::CODE);
			},
			(_, Hint::Auto { body, link }) => {
				let open = self.put(range.start..body.start, RunKind::Marker);
				let inner = if link { marks | Marks::LINK } else { marks };
				self.put(body.clone(), RunKind::Text(inner));
				let close = self.put(body.end..range.end, RunKind::Marker);
				if link {
					self.pair(open, close, Marks::LINK);
				}
			},
			(Entry::Bare { .. }, Hint::Syntax) => {
				let inner = if links == 0 {
					marks | Marks::LINK
				} else {
					marks
				};
				self.put(range, RunKind::Text(inner));
			},
			(Entry::Run(run), Hint::Syntax) => {
				let mut at = run.start;
				for &emph in &run.closes {
					let close = self.put(at..at + emph.width(), RunKind::Marker);
					self.close(close);
					at += emph.width();
				}
				let end = run.start + run.len - run.from_right;
				self.put(at..end, RunKind::Text(self.marks()));
				at = end;
				for &emph in run.opens.iter().rev() {
					let open = self.put(at..at + emph.width(), RunKind::Marker);
					self.open(emph.mark(), open, true);
					at += emph.width();
				}
			},
			(Entry::Open(Open { role: Role::Image(_), src }), Hint::Syntax) => {
				if self.image.is_none() {
					self.image = Some((self.frames.len(), src.start));
				}
				self.open(Marks::NONE, None, false);
			},
			(Entry::Open(Open { role: Role::Link(target), .. }), Hint::Syntax) => {
				let text = range.start + 1;
				let open = self.put(range.start..text, RunKind::Marker);
				let link = self.schemes.keeps(&target.href);
				let mark = if link { Marks::LINK } else { Marks::NONE };
				self.open(mark, open, link);
				self.put(text..range.end, RunKind::Text(self.marks()));
			},
			// A mapped view shows a note's source, its closing `]` a text hint.
			(Entry::Open(Open { role: Role::Text | Role::Note { .. }, .. }), Hint::Syntax) => {
				self.put(range, RunKind::Text(marks));
			},
			(Entry::Close, Hint::Syntax) => match self.image {
				Some((depth, start)) if depth + 1 == self.frames.len() => {
					self.frames.pop();
					self.image = None;
					self.put(start..range.end, RunKind::Atom(AtomKind::Image));
				},
				_ => {
					let close = self.put(range, RunKind::Marker);
					self.close(close);
				},
			},
			(Entry::Node(_), Hint::Syntax) => unreachable!("nodes carry their own hint"),
		}
	}
}

/// What the `<img>` tag `raw` shows ([`tag::img`]).
fn tag_img<'a>(raw: &Cow<'a, str>) -> Option<tag::Img<'a>> {
	match raw {
		Cow::Borrowed(s) => tag::img(s),
		Cow::Owned(s) => tag::img(s).map(tag::Img::into_owned),
	}
}

/// A code span node for `text`.
fn code(text: Cow<'_, str>) -> Inline<'_> {
	let path = is_artifact_path(&text) || location::location(&text).is_some();
	let swatch = code_swatch(&text);
	Inline::Code { text, path, swatch }
}

/// An open element while folding entries.
enum Frame<'a> {
	/// Emphasis.
	Emph(Emph),
	/// Link.
	Link(Target<'a>),
	/// Image.
	Image(Target<'a>),
	/// Pill tag with a note.
	Note {
		/// The tag.
		pill:   Pill,
		/// The tag as written.
		tag:    Cow<'a, str>,
		/// The note's `]` came.
		closed: bool,
	},
}

/// The tree under construction.
#[derive(Default)]
struct Tree<'a> {
	/// Top-level nodes.
	root:    Vec<Inline<'a>>,
	/// Open elements with their children.
	stack:   Vec<(Frame<'a>, Vec<Inline<'a>>)>,
	/// Open links.
	links:   usize,
	/// The link schemes kept beyond the usual ones.
	schemes: Schemes,
}

impl<'a> Tree<'a> {
	/// Children of the innermost open element.
	fn top(&mut self) -> &mut Vec<Inline<'a>> {
		match self.stack.last_mut() {
			Some((_, children)) => children,
			None => &mut self.root,
		}
	}

	/// Appends a node to the innermost open element.
	fn push(&mut self, node: Inline<'a>) {
		self.top().push(node);
	}

	/// Opens an element.
	fn open(&mut self, frame: Frame<'a>) {
		if matches!(frame, Frame::Link(_)) {
			self.links += 1;
		}
		self.stack.push((frame, Vec::new()));
	}

	/// Closes the innermost element into its parent. A link whose scheme is
	/// not allowed leaves its content in place, as does emphasis past
	/// [`MAX_DEPTH`] open elements (so the tree nests no deeper).
	fn close(&mut self) {
		let Some((frame, children)) = self.stack.pop() else {
			return;
		};
		let node = match frame {
			Frame::Emph(_) if self.stack.len() >= MAX_DEPTH => {
				self.top().extend(children);
				return;
			},
			Frame::Emph(Emph::Em) => Inline::Em(children),
			Frame::Emph(Emph::Strong) => Inline::Strong(children),
			Frame::Emph(Emph::Del) => Inline::Del(children),
			Frame::Image(Target { href, title }) => Inline::Image {
				alt: plain(&children),
				src: href,
				title,
				size: ImageSize::default(),
				tag: None,
			},
			Frame::Link(Target { href, title }) => {
				self.links -= 1;
				if !self.schemes.keeps(&href) {
					self.top().extend(children);
					return;
				}
				let internal = is_artifact_path(&href);
				Inline::Link { content: children, href, title, internal }
			},
			Frame::Note { pill, tag, closed } => Inline::Note { pill, tag, content: children, closed },
		};
		self.push(node);
	}
}
