//! File paths written in text: the grammar that finds a path and the
//! position written with it, in a terminal row ([`at`]), a code span
//! ([`whole`]) or prose ([`files`]).
//!
//! The grammar works on characters. A path is a run of characters up to
//! whitespace, quotes, the brackets paths seldom hold (`()`, `{}`, `<>`),
//! the separators tool output puts around paths (`|`, `,`, `;`, `=`), box
//! drawing and icon glyphs. Trailing sentence punctuation and unbalanced
//! `[`/`]` are not part of it. A position may follow: `:line`,
//! `:line:col` (the first such group, so grep's `path:line:text` works),
//! a range `:start-end`, a GitHub-style fragment `#Lline`, `#LlineCcol`,
//! `#Lstart-Lend` or `#Lstart-end`, `(line)` / `(line,col)` (`MSBuild`,
//! `tsc`) or Python's `", line N"`. Numbers (`12:30:45`), flags (`-v`) and
//! URLs are not paths.
//! Quotes and code spans can enclose paths with spaces. Prose also accepts
//! shell-escaped spaces in POSIX paths; only a terminal tries to extend a
//! path across unescaped, unquoted spaces.
//!
//! What a path names is the caller's to check: a terminal asks the disk;
//! text drawn without asking it ([`files`], [`whole`] with [`names_file`])
//! keeps to paths that look like files, with at least two of a separator,
//! a position and an extension. There a mention's `@` (`@src/a.rs`, as
//! prompts name files to an agent) is not part of the path.

use std::{borrow::Cow, ops::Range};

use stencil_term::Screen;

/// The maximum rows read from a single wrapped terminal line for path
/// detection.
pub const MAX_ROWS: u16 = 8;

/// A terminal line's text and its mapping back to cells, across soft wraps.
#[derive(Default)]
pub struct Row {
	/// The characters of the joined line.
	pub chars: Vec<char>,
	/// The first cell of each character, then the end of the last one.
	pub cells: Vec<u32>,
}

impl Row {
	/// Reads `rows` visible rows from `first`, joining their text.
	pub fn read(&mut self, screen: &Screen, first: u16, rows: u16) {
		let offset = i64::try_from(screen.display_offset()).unwrap_or(i64::MAX);
		self.read_at_range(screen, i64::from(first) - offset, rows);
	}

	pub(crate) fn read_at_range(&mut self, screen: &Screen, first: i64, rows: u16) {
		self.chars.clear();
		self.cells.clear();
		let mut next = 0u32;
		for r in 0..rows {
			// A row's unreported tail (the blank a wide character left when it
			// wrapped) is not text: the next row's text follows on directly.
			let base = u32::from(r) * u32::from(screen.cols());
			next = next.max(base);
			for run in screen.runs_at_range(first + i64::from(r)) {
				let col = base + u32::from(run.col);
				// Cells no run reports (a wide block's others) read as blanks.
				while next < col {
					self.chars.push(' ');
					self.cells.push(next);
					next += 1;
				}
				next = col + u32::from(run.cols);
				if run.multicell.is_some() {
					self.chars.push(' ');
					self.cells.push(col);
					continue;
				}
				let count = run.text.chars().count();
				let mut wide = usize::from(run.cols).saturating_sub(count);
				let mut at = col;
				for c in run.text.chars() {
					self.chars.push(c);
					self.cells.push(at);
					at += if zero_width(c) {
						0
					} else if wide > 0 && !c.is_ascii() {
						wide -= 1;
						2
					} else {
						1
					};
				}
			}
		}
		self.cells.push(next);
	}

	/// The character at `cell`, relative to the beginning of the line.
	pub fn index(&self, cell: u32) -> Option<usize> {
		let starts = &self.cells[..self.chars.len()];
		let i = starts.partition_point(|&c| c <= cell).checked_sub(1)?;
		(cell < self.cells[i + 1].max(starts[i] + 1)).then_some(i)
	}

	/// A single token under `i`. Plain clicks require an explicit or quoted
	/// path.
	pub fn token(&self, i: usize, plain: bool) -> Option<Found> {
		let found = at(&self.chars, i)?;
		if plain && !explicit(&self.chars, &found) {
			let open = found.span.start.checked_sub(1)?;
			let quote = self.chars[open];
			if !matches!(quote, '"' | '\'')
				|| self.chars.get(found.span.end) != Some(&quote)
				|| (open > 0 && !breaks(self.chars[open - 1]))
			{
				return None;
			}
		}
		Some(found)
	}
}

/// Whether a path reads as one without quotes: it has a separator or a
/// position.
pub fn explicit(chars: &[char], found: &Found) -> bool {
	let path = &chars[found.path.clone()];
	(found.line.is_some() || path.iter().any(|&c| matches!(c, '/' | '\\')))
		&& !path.iter().all(|&c| matches!(c, '/' | '\\' | '.' | '~'))
}

/// Whether `c` takes no column of its own.
const fn zero_width(c: char) -> bool {
	matches!(c, '\u{0300}'..='\u{036F}' | '\u{200B}'..='\u{200F}' | '\u{20D0}'..='\u{20FF}' | '\u{FE00}'..='\u{FE0F}' | '\u{FE20}'..='\u{FE2F}')
}

/// A path found in text: character ranges into it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
	/// What the link covers: the path and a position written with it.
	pub span: Range<usize>,
	/// The path itself.
	pub path: Range<usize>,
	/// The line it names (1-based); a range's first.
	pub line: Option<u32>,
	/// The column on that line (1-based).
	pub col:  Option<u32>,
	/// A range's last line (1-based, not before [`Found::line`]).
	pub end:  Option<u32>,
}

impl Found {
	/// The target of an auto-linked path, without POSIX shell escapes for
	/// spaces. Use [`Self::span`] for the original text.
	pub fn path_chars<'a>(&self, text: &'a [char]) -> impl Iterator<Item = char> + 'a {
		let path = &text[self.path.clone()];
		let escaped = path.contains(&'\\') && shell_spaces(path.iter().copied());
		path.iter().copied().filter(move |&c| !escaped || c != '\\')
	}
}

/// Where a position written after a path puts the path's end and the
/// link's, and what it names.
#[derive(Clone, Copy, Debug, Default)]
struct Written {
	/// Where the path ends.
	path_end: usize,
	/// Where the link ends.
	span_end: usize,
	/// The line.
	line:     Option<u32>,
	/// The column.
	col:      Option<u32>,
	/// A range's last line.
	end:      Option<u32>,
}

/// Longest path considered, in characters.
const MAX_PATH: usize = 4096;
/// How far left of the pointer a `(line,col)` suffix is looked through.
const SUFFIX_REACH: usize = 16;
/// Longest file extension [`names_file`] takes (`.webmanifest`).
const MAX_EXT: usize = 12;

/// Whether `c` ends an unquoted path token.
pub fn breaks(c: char) -> bool {
	c.is_whitespace()
		|| c.is_control()
		|| matches!(c, '"' | '\'' | '`' | '(' | ')' | '{' | '}' | '<' | '>' | '|' | ',' | ';' | '=')
		// Box drawing and block elements (tables, tree views, gutters).
		|| ('\u{2500}'..='\u{259F}').contains(&c)
		// Private use: icon font glyphs (`eza --icons`, prompts).
		|| ('\u{E000}'..='\u{F8FF}').contains(&c)
}

/// The single token under `i`, a fallback when an [`expanded`] candidate
/// does not exist on disk.
pub fn at(text: &[char], i: usize) -> Option<Found> {
	let &c = text.get(i)?;
	if !breaks(c)
		&& let Some(found) = link(text, token(text, i))
		&& found.span.contains(&i)
	{
		return Some(found);
	}
	// On a `(line,col)` suffix: the path before its `(`.
	let floor = i.saturating_sub(SUFFIX_REACH);
	let mut p = i;
	while p > floor && text[p] != '(' && matches!(text[p], '0'..='9' | ',' | ' ' | ')') {
		p -= 1;
	}
	if text[p] != '(' || p == 0 || breaks(text[p - 1]) {
		return None;
	}
	link(text, token(text, p - 1)).filter(|found| found.span.contains(&i))
}

/// Quoted alternatives to [`at`], in row order. Pair delimiters from the
/// left so an apostrophe inside double quotes cannot start another path.
fn quoted(text: &[char]) -> impl Iterator<Item = Found> + '_ {
	let mut next = 0;
	std::iter::from_fn(move || {
		while next < text.len() {
			let open = next;
			let quote = text[open];
			next += 1;
			if !matches!(quote, '"' | '\'') || (open > 0 && !breaks(text[open - 1])) {
				continue;
			}
			let start = next;
			let limit = text.len().min(start + MAX_PATH + 1);
			let Some(len) = text[start..limit].iter().position(|&c| c == quote) else {
				continue;
			};
			let end = start + len;
			next = end + 1;
			let path = &text[start..end];
			// A plain token already has exactly the same interpretation.
			if path.is_empty()
				|| text[start].is_whitespace()
				|| text[end - 1].is_whitespace()
				|| path.iter().any(|c| c.is_control())
				|| (!path.iter().any(|&c| breaks(c)) && trim(text, start, end) == Some((start, end)))
			{
				continue;
			}
			if let Some(found) = literal(text, start, end) {
				return Some(found);
			}
		}
		None
	})
}

/// Wider alternatives to [`at`] in row order, for callers that check
/// existence before offering a terminal link.
pub fn expanded(text: &[char]) -> impl Iterator<Item = Found> + '_ {
	scan(text, Context::Terminal)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
	Terminal,
	Prose,
}

fn scan(text: &[char], context: Context) -> impl Iterator<Item = Found> + '_ {
	let mut quotes = quoted(text).peekable();
	let mut i = 0;
	std::iter::from_fn(move || {
		while i < text.len() {
			if let Some(q) = quotes.next_if(|q| q.span.start <= i)
				&& q.span.start == i
				&& (context == Context::Terminal
					|| (names_file(text, &q) && bounded_path(&text[q.path.clone()])))
			{
				i = q.span.end;
				return Some(q);
			}
			if breaks(text[i]) {
				i += 1;
				continue;
			}
			let start = i;
			i = token_end(text, i);
			let range = if context == Context::Prose {
				i = escaped_end(text, start, i);
				mentioned(text, start..i)
			} else {
				start..i
			};
			let found = match context {
				Context::Terminal => spaced(text, range),
				Context::Prose => link(text, range).filter(|f| names_file(text, f)),
			};
			if let Some(found) = found {
				i = i.max(found.span.end);
				return Some(found);
			}
		}
		None
	})
}

/// Continues a prose token across escaped spaces only if it is a POSIX path.
fn escaped_end(text: &[char], start: usize, first: usize) -> usize {
	let limit = text.len().min(start + MAX_PATH + 1);
	let mut end = first;
	while end < limit && text[end - 1..=end] == ['\\', ' '] {
		end = token_end(&text[..limit], end + 1);
	}
	if end > first
		&& (end < limit || end == text.len())
		&& shell_spaces(text[start..end].iter().copied())
	{
		end
	} else {
		first
	}
}

/// Decodes a copied POSIX path with shell-escaped spaces. Leaves literal
/// paths, including Windows drive and share paths, as written.
pub fn unescape_path(path: &str) -> Cow<'_, str> {
	if path.contains(r"\ ") && shell_spaces(path.chars()) {
		Cow::Owned(path.replace(r"\ ", " "))
	} else {
		Cow::Borrowed(path)
	}
}

/// Recognizes one POSIX path word whose only escapes are for spaces.
/// A forward slash distinguishes it from a Windows relative path; drive
/// and UNC paths can themselves mix both kinds of separator. A leading
/// backslash is a line continuation or a Windows root, not an escaped name.
fn shell_spaces(mut chars: impl Iterator<Item = char> + Clone) -> bool {
	let mut prefix = chars.clone();
	match (prefix.next(), prefix.next(), prefix.next()) {
		(Some('/'), Some('/'), _) | (Some('\\'), ..) => return false,
		(Some(drive), Some(':'), _) | (Some('/'), Some(drive), Some(':'))
			if drive.is_ascii_alphabetic() =>
		{
			return false;
		},
		_ => {},
	}
	let mut slash = false;
	let mut escaped = false;
	while let Some(c) = chars.next() {
		match c {
			'/' => slash = true,
			'\\' if chars.next() == Some(' ') => escaped = true,
			'\\' | ' ' => return false,
			_ => {},
		}
	}
	slash && escaped
}

/// Extend an unfinished path prefix to the first complete file reference.
/// For terminals only: without a filesystem check, a folder, the words after
/// it and a later file (`In ~/project run src/main.rs`) read as one path.
fn spaced(text: &[char], first: Range<usize>) -> Option<Found> {
	if text.get(first.end) != Some(&' ') {
		return None;
	}
	let prefix = &text[first.clone()];
	if !prefix.iter().any(separator) {
		return None;
	}
	let f = link(text, first.clone())?;
	if f.line.is_some() || names_file(text, &f) {
		return None;
	}
	let start = f.path.start;
	let mut end = first.end;
	let limit = text.len().min(start + MAX_PATH + 1);
	if end >= limit {
		return None;
	}
	loop {
		let next = end + text[end..limit].iter().take_while(|&&c| c == ' ').count();
		if next == end || next == limit || breaks(text[next]) {
			break;
		}
		let stop = token_end(&text[..limit], next);
		if stop == limit && limit < text.len() && !breaks(text[limit]) {
			return None;
		}
		let piece = &text[next..stop];
		if explicit_start(piece) || piece[0] == '-' || piece.iter().any(shell_char) {
			break;
		}
		end = stop;
		if (piece.iter().any(|c| matches!(c, '.' | ':' | '#')) || text.get(end) == Some(&'('))
			&& let Some(found) = link(text, start..end)
			&& found.path.end > next
			&& (names_file(text, &found) || found.line.is_some())
		{
			return Some(found);
		}
	}
	// The terminal can verify an extensionless name without checking
	// every intervening word as a separate path.
	if end > first.end {
		link(text, start..end)
	} else {
		None
	}
}

/// The path `text` is as a whole (a code span), including spaces,
/// brackets and parentheses (`app/(auth)/My Page.tsx`).
pub fn whole(text: &[char]) -> Option<Found> {
	let t = mentioned(text, 0..text.len());
	let path = &text[t.clone()];
	if path.first().is_none_or(|c| c.is_whitespace())
		|| path.last().is_none_or(|c| c.is_whitespace())
		|| path
			.iter()
			.any(|c| c.is_control() || (c.is_whitespace() && *c != ' '))
	{
		return None;
	}
	link(text, t.clone()).filter(|found| found.span == t && bounded_path(&text[found.path.clone()]))
}

/// Whether delimited text is one path. With spaces, it must start like one,
/// or a command (`bun run src/main.rs`) would read as a path, and cannot
/// contain separate path references (a quoted diagnostic, a code-span list).
fn bounded_path(path: &[char]) -> bool {
	if !path.contains(&' ') || shell_spaces(path.iter().copied()) {
		return true;
	}
	if !explicit_start(path) {
		return false;
	}
	let mut file = false;
	for (i, part) in path
		.split(|&c| c == ' ')
		.filter(|p| !p.is_empty())
		.enumerate()
	{
		if (i > 0 && explicit_start(part)) || part[0] == '-' {
			return false;
		}
		if part.iter().any(separator) {
			if file {
				return false;
			}
			let end = part
				.iter()
				.rposition(|c| !matches!(c, ',' | ';'))
				.map_or_default(|i| i + 1);
			file = has_extension(&part[..end]);
		}
	}
	true
}

/// Whether a word starts an absolute, home-relative or explicitly relative
/// path.
fn explicit_start(part: &[char]) -> bool {
	match part {
		['/' | '\\', ..] | ['~' | '.', '/' | '\\', ..] | ['.', '.', '/' | '\\', ..] => true,
		[drive, ':', '/' | '\\', ..] => drive.is_ascii_alphabetic(),
		_ => false,
	}
}

fn separator(c: &char) -> bool {
	matches!(c, '/' | '\\')
}

fn shell_char(c: &char) -> bool {
	matches!(c, '*' | '?' | '$')
}

/// Path token `t` of `text` without a mention's leading `@` (`@src/a.rs`).
fn mentioned(text: &[char], t: Range<usize>) -> Range<usize> {
	if t.len() > 1 && text[t.start] == '@' {
		t.start + 1..t.end
	} else {
		t
	}
}

/// The paths in `text` (prose) that [`names_file`], in order.
pub fn files(text: &[char]) -> Vec<Found> {
	scan(text, Context::Prose).collect()
}

/// Whether `found` (in `text`) reads as a file without asking the disk.
///
/// It has at least two of a directory separator, a position, and a file
/// extension, and no glob or shell characters (`*`, `?`, `$`).
pub fn names_file(text: &[char], found: &Found) -> bool {
	let path = &text[found.path.clone()];
	if path.iter().any(shell_char) {
		return false;
	}
	let dir = path.iter().any(separator);
	let position = found.line.is_some_and(|line| line > 0);
	(dir && position) || ((dir || position) && has_extension(path))
}

fn has_extension(path: &[char]) -> bool {
	let name = &path[path.iter().rposition(separator).map_or_default(|i| i + 1)..];
	let Some(dot) = name.iter().rposition(|&c| c == '.') else {
		return false;
	};
	let (stem, ext) = (&name[..dot], &name[dot + 1..]);
	stem.iter().any(|&c| c != '.')
		&& (1..=MAX_EXT).contains(&ext.len())
		&& ext.iter().all(char::is_ascii_alphanumeric)
		&& ext.iter().any(char::is_ascii_alphabetic)
}

/// The run of path characters around `i`.
fn token(text: &[char], i: usize) -> Range<usize> {
	let start = text[..i]
		.iter()
		.rposition(|&c| breaks(c))
		.map_or_default(|b| b + 1);
	start..token_end(text, i)
}

fn token_end(text: &[char], i: usize) -> usize {
	text[i..]
		.iter()
		.position(|&c| breaks(c))
		.map_or(text.len(), |b| i + b)
}

/// The path token `t` of `text` holds, with its position.
fn link(text: &[char], t: Range<usize>) -> Option<Found> {
	let (s, e) = trim(text, t.start, t.end)?;
	literal(text, s, e)
}

/// Quoted boundaries are literal; only unquoted tokens need trimming.
fn literal(text: &[char], s: usize, e: usize) -> Option<Found> {
	let w = fragment(text, s, e)
		.or_else(|| colon_position(text, s, e))
		.unwrap_or_else(|| {
			after(text, e).unwrap_or_else(|| Written {
				path_end: e,
				span_end: e,
				..Written::default()
			})
		});
	let path = &text[s..w.path_end];
	let plausible = path.len() <= MAX_PATH
		&& path.first() != Some(&'-')
		&& path.iter().any(|c| c.is_alphanumeric())
		&& path
			.iter()
			.any(|c| !matches!(c, '0'..='9' | '.' | ':' | '-' | '+' | '%'))
		&& !path.array_windows().any(|&w| w == [':', '/', '/']);
	plausible.then_some(Found {
		span: s..w.span_end,
		path: s..w.path_end,
		line: w.line,
		col:  w.col,
		end:  w.end,
	})
}

/// `s..e` without trailing punctuation or unbalanced brackets; `None` when
/// nothing is left.
fn trim(text: &[char], mut s: usize, mut e: usize) -> Option<(usize, usize)> {
	// Punctuation and paired wrappers leave the balance unchanged.
	let mut balance = 0isize;
	for c in &text[s..e] {
		match c {
			'[' => balance += 1,
			']' => balance -= 1,
			_ => {},
		}
	}
	while s < e {
		match (text[s], text[e - 1]) {
			(_, '.' | ',' | ':' | ';' | '!' | '?') => e -= 1,
			// `[path:4]`: a note's brackets around the path.
			('[', ']') if e - s > 2 => {
				s += 1;
				e -= 1;
			},
			(_, ']') if balance < 0 => {
				e -= 1;
				balance += 1;
			},
			('[', _) if balance > 0 => {
				s += 1;
				balance -= 1;
			},
			_ => return Some((s, e)),
		}
	}
	None
}

/// A GitHub-style `#L…` fragment ending the token `s..e`: `#L12`,
/// `#L12C4`, `#L10-L20` or `#L10-20`.
fn fragment(text: &[char], s: usize, e: usize) -> Option<Written> {
	let hash = (s + 1..e).rev().find(|&j| text[j] == '#')?;
	if hash + 1 >= e || text[hash + 1] != 'L' {
		return None;
	}
	let from = hash + 2;
	let k = digits(text, from, e);
	let line = number(&text[from..k])?;
	let mut w = Written { path_end: hash, span_end: e, line: Some(line), ..Written::default() };
	match text.get(k) {
		_ if k == e => {},
		Some('C') => {
			let m = digits(text, k + 1, e);
			w.col = Some(number(&text[k + 1..m])?);
			if m != e {
				return None;
			}
		},
		Some('-') => {
			let from = k + 1 + usize::from(k + 1 < e && text[k + 1] == 'L');
			let m = digits(text, from, e);
			let end = number(&text[from..m])?;
			if m != e {
				return None;
			}
			w.end = (end >= line).then_some(end);
		},
		_ => return None,
	}
	Some(w)
}

/// The first `:line[:col]` or `:start-end` group in `s..e` that ends the
/// token or is followed by `:` (grep's `path:line:text`).
fn colon_position(text: &[char], s: usize, e: usize) -> Option<Written> {
	let ends = |k: usize| k == e || text[k] == ':';
	(s + 1..e).filter(|&j| text[j] == ':').find_map(|j| {
		let k = digits(text, j + 1, e);
		if k == j + 1 {
			return None;
		}
		let line = number(&text[j + 1..k])?;
		if k < e && matches!(text[k], '-' | '–') {
			let m = digits(text, k + 1, e);
			if m == k + 1 || !ends(m) {
				return None;
			}
			let end = number(&text[k + 1..m])?;
			return Some(Written {
				path_end: j,
				span_end: m,
				line:     Some(line),
				col:      None,
				end:      (end >= line).then_some(end),
			});
		}
		if !ends(k) {
			return None;
		}
		let m = if k < e { digits(text, k + 1, e) } else { k };
		let col = (m > k + 1 && ends(m))
			.then(|| number(&text[k + 1..m]))
			.flatten();
		Some(Written {
			path_end: j,
			span_end: if col.is_some() { m } else { k },
			line: Some(line),
			col,
			end: None,
		})
	})
}

/// A position written right after a path ending at `e`: `(line)`,
/// `(line,col)`, `(line, col)` or Python's `", line N"`.
fn after(text: &[char], e: usize) -> Option<Written> {
	let at = |line, col, span_end| Written { path_end: e, span_end, line, col, end: None };
	match text.get(e)? {
		'(' => {
			let k = digits(text, e + 1, text.len());
			let line = number(&text[e + 1..k])?;
			match text.get(k)? {
				')' => Some(at(Some(line), None, k + 1)),
				',' => {
					let from = k + 1 + usize::from(text.get(k + 1) == Some(&' '));
					let m = digits(text, from, text.len());
					let col = number(&text[from..m])?;
					(text.get(m) == Some(&')')).then(|| at(Some(line), Some(col), m + 1))
				},
				_ => None,
			}
		},
		'"' => {
			const LINE: &[char] = &[',', ' ', 'l', 'i', 'n', 'e', ' '];
			let from = e + 1 + LINE.len();
			if text.get(e + 1..from)? != LINE {
				return None;
			}
			let k = digits(text, from, text.len());
			Some(at(Some(number(&text[from..k])?), None, e))
		},
		_ => None,
	}
}

/// Where the ASCII digits from `from` (before `end`) stop.
fn digits(text: &[char], from: usize, end: usize) -> usize {
	text[from..end]
		.iter()
		.position(|c| !c.is_ascii_digit())
		.map_or(end, |n| from + n)
}

/// `digits` as a number; `None` when empty, zero-led beyond one digit
/// (`007`: not a line) or too big.
fn number(digits: &[char]) -> Option<u32> {
	if digits.is_empty() || (digits.len() > 1 && digits[0] == '0') {
		return None;
	}
	digits
		.iter()
		.try_fold(0u32, |n, c| n.checked_mul(10)?.checked_add(c.to_digit(10)?))
}

#[cfg(test)]
mod tests {
	use super::*;

	/// `found` in `text` as `span | path | line:col[-end]` (`-` for no
	/// position).
	fn show(text: &[char], found: Option<Found>) -> String {
		let Some(found) = found else {
			return String::from("none");
		};
		let s = |r: Range<usize>| text[r].iter().collect::<String>();
		let n = |v: Option<u32>| v.map_or_else(|| String::from("-"), |v| v.to_string());
		let end = found.end.map_or_default(|e| format!("-{e}"));
		format!("{} | {} | {}:{}{end}", s(found.span), s(found.path), n(found.line), n(found.col))
	}

	/// The link under the first character of `marker` in `line`.
	fn find(line: &str, marker: &str) -> String {
		let text: Vec<char> = line.chars().collect();
		let byte = line.find(marker).expect("the marker is in the line");
		let i = line[..byte].chars().count();
		show(
			&text,
			quoted(&text)
				.find(|f| f.span.contains(&i))
				.or_else(|| at(&text, i)),
		)
	}

	/// The code span `code` as a path.
	fn code(code: &str) -> String {
		let text: Vec<char> = code.chars().collect();
		show(&text, whole(&text))
	}

	/// The file links in prose `prose`, as written.
	fn prose(prose: &str) -> Vec<String> {
		let text: Vec<char> = prose.chars().collect();
		files(&text)
			.into_iter()
			.map(|f| show(&text, Some(f)))
			.collect()
	}

	#[test]
	fn compiler_and_grep_positions_are_parsed() {
		assert_eq!(find("  --> src/main.rs:10:5", "main"), "src/main.rs:10:5 | src/main.rs | 10:5");
		assert_eq!(
			find("src/lib.rs:42:7: error: nope", "lib"),
			"src/lib.rs:42:7 | src/lib.rs | 42:7"
		);
		// grep -n: the text after the line is not part of the link.
		assert_eq!(find("src/lib.rs:42:fn main() {", "42"), "src/lib.rs:42 | src/lib.rs | 42:-");
		assert_eq!(find("src/lib.rs:42:fn main() {", "fn"), "none");
		assert_eq!(find("see a.rs:3", "a.rs"), "a.rs:3 | a.rs | 3:-");
	}

	#[test]
	fn line_ranges_and_fragments_are_parsed() {
		assert_eq!(
			find("see crates/x/y.rs:10-20 now", "y.rs"),
			"crates/x/y.rs:10-20 | crates/x/y.rs | 10:--20"
		);
		assert_eq!(find("src/a.rs#L10", "a.rs"), "src/a.rs#L10 | src/a.rs | 10:-");
		assert_eq!(find("src/a.rs#L10-L20.", "a.rs"), "src/a.rs#L10-L20 | src/a.rs | 10:--20");
		assert_eq!(find("src/a.rs#L10-20", "a.rs"), "src/a.rs#L10-20 | src/a.rs | 10:--20");
		assert_eq!(find("src/a.rs#L7C3", "a.rs"), "src/a.rs#L7C3 | src/a.rs | 7:3");
		// A backwards range keeps its first line only.
		assert_eq!(find("a.rs:20-10", "a.rs"), "a.rs:20-10 | a.rs | 20:-");
		// Not a position: a fragment that is not `#L<line>`, a range with no end.
		assert_eq!(find("docs/a.md#usage", "a.md"), "docs/a.md#usage | docs/a.md#usage | -:-");
		assert_eq!(find("a.rs:10-", "a.rs"), "a.rs:10- | a.rs:10- | -:-");
	}

	#[test]
	fn parenthesised_and_python_positions_are_parsed() {
		assert_eq!(find("src/a.ts(12,5): error TS2322", "a.ts"), "src/a.ts(12,5) | src/a.ts | 12:5");
		// The pointer on the suffix still finds the path.
		assert_eq!(find("src/a.ts(12, 5): error", "5)"), "src/a.ts(12, 5) | src/a.ts | 12:5");
		assert_eq!(find("x/b.cs(7): warning", "b.cs"), "x/b.cs(7) | x/b.cs | 7:-");
		assert_eq!(
			find(r#"  File "/tmp/x.py", line 7, in <module>"#, "x.py"),
			"/tmp/x.py | /tmp/x.py | 7:-"
		);
		// Not a position: the path alone.
		assert_eq!(find("call(a.rs)", "a.rs"), "a.rs | a.rs | -:-");
	}

	#[test]
	fn quoted_paths_with_spaces_keep_their_position_across_the_whole_path() {
		let trace = r#"  File "D:\My Project\main.py", line 12, in run"#;
		for marker in ["D:", " Project", "main.py"] {
			assert_eq!(find(trace, marker), r"D:\My Project\main.py | D:\My Project\main.py | 12:-");
		}
		assert_eq!(
			find(r#""C:\Program Files\Git\etc\gitconfig""#, "Git"),
			r"C:\Program Files\Git\etc\gitconfig | C:\Program Files\Git\etc\gitconfig | -:-"
		);
		assert_eq!(
			find("cat '项目/a b.rs:3:9' 'next file.txt'", "b.rs"),
			"项目/a b.rs:3:9 | 项目/a b.rs | 3:9"
		);
		assert_eq!(find("cat 'a b.txt' 'c d.txt'", "c d"), "c d.txt | c d.txt | -:-");
		assert_eq!(
			find(r#""/tmp/O'Brien Docs/a.txt""#, "a.txt"),
			"/tmp/O'Brien Docs/a.txt | /tmp/O'Brien Docs/a.txt | -:-"
		);
	}

	#[test]
	fn unquoted_spaced_paths_in_a_terminal_keep_their_position_and_stop_before_prose() {
		for path in
			["/home/me/My Docs/notes.txt", r"C:\dev\My Docs\notes.txt", "./My  Docs/notes.txt"]
		{
			let line = format!("Open {path}:12:4 next, then ./a.rs.");
			let text: Vec<_> = line.chars().collect();
			let expected = format!("{path}:12:4 | {path} | 12:4");
			assert_eq!(show(&text, expanded(&text).next()), expected);
		}
		let diagnostic: Vec<_> = "see /tmp/My Docs/a.cs(7, 2): warning".chars().collect();
		assert_eq!(
			show(&diagnostic, expanded(&diagnostic).next()),
			"/tmp/My Docs/a.cs(7, 2) | /tmp/My Docs/a.cs | 7:2"
		);
	}

	#[test]
	fn prose_does_not_join_a_folder_and_a_later_file() {
		assert_eq!(prose("In ~/project run src/main.rs"), ["src/main.rs | src/main.rs | -:-"]);
		assert_eq!(prose("moved from /tmp/build to src/out/app.js"), [
			"src/out/app.js | src/out/app.js | -:-"
		]);
		assert!(prose("Look in /etc and edit nginx.conf").is_empty());
		assert_eq!(prose(r#"try "bun run src/main.rs""#), ["src/main.rs | src/main.rs | -:-"]);
		assert_eq!(code("bun run src/main.rs"), "none");
		assert_eq!(prose("see /tmp/a.rs /tmp/b.rs"), [
			"/tmp/a.rs | /tmp/a.rs | -:-",
			"/tmp/b.rs | /tmp/b.rs | -:-",
		]);
		assert_eq!(prose(r"cat src/a.rs \ src/b.rs"), [
			"src/a.rs | src/a.rs | -:-",
			"src/b.rs | src/b.rs | -:-",
		]);
	}

	#[test]
	fn delimited_spaced_paths_use_the_whole_name_not_just_the_tail() {
		assert_eq!(prose(r#"Open "C:\dev\My Docs\notes.txt#L12" first."#), [
			r"C:\dev\My Docs\notes.txt#L12 | C:\dev\My Docs\notes.txt | 12:-"
		]);
		assert_eq!(prose("Open './My Docs/notes.txt' first."), [
			"./My Docs/notes.txt | ./My Docs/notes.txt | -:-"
		]);
		assert_eq!(prose(r#"error: "cannot open ./src/main.rs""#), [
			"./src/main.rs | ./src/main.rs | -:-"
		]);
		assert_eq!(
			code("/home/me/My Docs/notes.txt"),
			"/home/me/My Docs/notes.txt | /home/me/My Docs/notes.txt | -:-"
		);
		assert_eq!(
			code(r"C:\dev\My Docs\notes.txt:3:7"),
			r"C:\dev\My Docs\notes.txt:3:7 | C:\dev\My Docs\notes.txt | 3:7"
		);
	}

	#[test]
	fn spaces_outside_a_quoted_path_still_separate_tokens() {
		assert_eq!(find("cat 'a.txt' 'b.txt'", " 'b"), "none");
		assert_eq!(find("cat 'a b.txt", "b.txt"), "b.txt | b.txt | -:-");
		assert_eq!(find("see src/a.rs and b.rs", "src"), "src/a.rs | src/a.rs | -:-");
	}

	#[test]
	fn quoted_candidates_keep_literal_names_at_every_character() {
		for name in ["/tmp/Mary 's Project/main.py", "/tmp/My Project/notes!", "notes!", "[a b]"] {
			let text: Vec<_> = format!("File \"{name}\", line 12").chars().collect();
			let range = 6..6 + name.chars().count();
			for i in range.clone() {
				let found = quoted(&text).find(|f| f.span.contains(&i)).unwrap();
				assert_eq!(found.path, range);
				assert_eq!(found.line, Some(12));
			}
		}
		assert_eq!(find(r#"cat "my notes""#, "notes"), "my notes | my notes | -:-");
	}

	#[test]
	fn quoted_diagnostics_keep_an_independent_token() {
		let text: Vec<_> = r#"error: "cannot open ./src/main.rs""#.chars().collect();
		let i = text.len() - 3;
		assert_eq!(show(&text, at(&text, i)), "./src/main.rs | ./src/main.rs | -:-");
		assert_eq!(
			show(&text, quoted(&text).next()),
			"cannot open ./src/main.rs | cannot open ./src/main.rs | -:-"
		);
	}

	#[test]
	fn boundaries_and_trailing_punctuation_are_not_the_path() {
		assert_eq!(find("see ./docs/a.md.", "docs"), "./docs/a.md | ./docs/a.md | -:-");
		assert_eq!(find("at f (../x/y.js:3:9)", "y.js"), "../x/y.js:3:9 | ../x/y.js | 3:9");
		assert_eq!(find(r#"open "~/notes.txt","#, "notes"), "~/notes.txt | ~/notes.txt | -:-");
		assert_eq!(find("│src/x.rs│", "src"), "src/x.rs | src/x.rs | -:-");
		assert_eq!(find("wrote src/x.rs: 3 lines", "x.rs"), "src/x.rs | src/x.rs | -:-");
		assert_eq!(find("[src/x.rs:4]", "x.rs"), "src/x.rs:4 | src/x.rs | 4:-");
		// Brackets inside a path stay (route folders).
		assert_eq!(
			find("app/[slug]/page.tsx", "page"),
			"app/[slug]/page.tsx | app/[slug]/page.tsx | -:-"
		);
		assert_eq!(find("--path=conf/a.toml", "conf"), "conf/a.toml | conf/a.toml | -:-");
		assert_eq!(find("a b", " "), "none");
	}

	#[test]
	fn hover_excludes_nested_wrappers_but_keeps_balanced_route_names() {
		let line = "[[app/[slug]/page.tsx:12:3...]]?!";
		assert_eq!(find(line, "12"), "app/[slug]/page.tsx:12:3 | app/[slug]/page.tsx | 12:3");
		assert_eq!(find(line, "..."), "none");
		assert_eq!(find("app/[slug]]].]...", "slug"), "app/[slug] | app/[slug] | -:-");
		assert_eq!(find("[[[id]/page.tsx...", "id"), "[id]/page.tsx | [id]/page.tsx | -:-");
	}

	#[test]
	fn numbers_flags_and_urls_are_not_paths() {
		assert_eq!(find("at 12:30:45 done", "12"), "none");
		assert_eq!(find("v 1.2.3", "1.2"), "none");
		assert_eq!(find("ls -la", "-la"), "none");
		assert_eq!(find("see https://example.com/a.rs", "example"), "none");
		// A zero-led or oversized number is no line: the path takes it.
		assert_eq!(find("a.rs:007", "a.rs"), "a.rs:007 | a.rs:007 | -:-");
		assert_eq!(find("a.rs:99999999999", "a.rs"), "a.rs:99999999999 | a.rs:99999999999 | -:-");
	}

	#[test]
	fn a_mentions_at_sign_is_no_part_of_its_path() {
		assert_eq!(code("@crates/edit/a.lark"), "crates/edit/a.lark | crates/edit/a.lark | -:-");
		assert_eq!(prose("read @src/a.rs:3 first"), ["src/a.rs:3 | src/a.rs | 3:-"]);
		// Inside a path it stays.
		assert_eq!(
			code("node_modules/@scope/x/a.js"),
			"node_modules/@scope/x/a.js | node_modules/@scope/x/a.js | -:-"
		);
	}

	#[test]
	fn a_code_span_is_a_path_only_as_a_whole() {
		assert_eq!(code("crates/x/y.rs:10-20"), "crates/x/y.rs:10-20 | crates/x/y.rs | 10:--20");
		assert_eq!(code("src/a.rs#L3"), "src/a.rs#L3 | src/a.rs | 3:-");
		// Parentheses and brackets in a path (route groups) stay.
		assert_eq!(
			code("app/(auth)/[id]/page.tsx:4"),
			"app/(auth)/[id]/page.tsx:4 | app/(auth)/[id]/page.tsx | 4:-"
		);
		// More than a path, or none.
		for not in
			["cargo test -p x", "src/a.rs, src/b.rs", "[a.rs]", "a.rs.", "", "https://x.io/a.rs"]
		{
			assert_eq!(code(not), "none", "{not:?}");
		}
	}

	#[test]
	fn prose_links_only_what_reads_as_a_file() {
		assert_eq!(prose("See crates/x/y.rs:10-20, then (src/a.ts#L4) and ./b.md."), [
			"crates/x/y.rs:10-20 | crates/x/y.rs | 10:--20",
			"src/a.ts#L4 | src/a.ts | 4:-",
			"./b.md | ./b.md | -:-",
		]);
		assert_eq!(prose("keys.rs:12 is the place"), ["keys.rs:12 | keys.rs | 12:-"]);
		// No separator and no position, no extension, globs, versions, words
		// with slashes, member access and URLs: not files.
		for not in [
			"edit keys.rs now",
			"crates/app is a dir",
			"styles/*.css all",
			"and/or TCP/IP",
			"v1.2/3.4",
			"call ui.now or .on",
			"https://example.com/a.html",
			"$HOME/x.rs",
		] {
			assert_eq!(prose(not), Vec::<String>::new(), "{not:?}");
		}
	}
}
