//! Readers for shapes many commands share: whitespace-aligned tables, JSON
//! documents, box-drawn trees, `file:line:col` locations and human sizes.

use serde_json::Value;

use crate::build::{MAX_ROWS, Node, Span, TreeNode, span, tree};

/// Display columns `s` takes in a terminal.
#[must_use]
pub fn width(s: &str) -> usize {
	xutf::width_str(s)
}

/// Whitespace-aligned table with a header row (`docker ps`, `kubectl get`,
/// `ps aux`, `df`, `lsof`): column starts from the header, cells sliced by
/// them, the last column taking the rest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Columns {
	/// Header of each column (`CONTAINER ID`).
	pub head: Vec<String>,
	/// Cells of each row, one per column, trimmed.
	pub rows: Vec<Vec<String>>,
}

/// Reads `lines` (blank ones skipped, the first is the header) as a table.
///
/// Columns split only at display columns that are blank in every line, so a
/// right-aligned column (`PID`, `SIZE`) takes the gap before its header word
/// and multi-word headers (`CONTAINER ID`, `Mounted on`) stay whole. `None`
/// when fewer than two columns remain (what rows that don't line up with the
/// header produce) or when no two header columns are two blanks apart (prose).
#[must_use]
pub fn columns(lines: &[&str]) -> Option<Columns> {
	let laid: Vec<Laid> = lines
		.iter()
		.filter(|l| !l.trim().is_empty())
		.map(|l| Laid::new(l))
		.collect();
	let (header, rows) = laid.split_first()?;
	let width = laid.iter().map(|l| l.width).max()?;
	let mut blank = vec![true; width];
	for line in &laid {
		line.fill(&mut blank);
	}
	let mut groups: Vec<(usize, usize)> = Vec::new();
	for (start, end) in header.words(Quoting::Literal) {
		if let Some(last) = groups.last_mut() {
			let single = start - last.1 == 1;
			let joined = if rows.is_empty() {
				single
			} else {
				!(last.1..start).any(|x| blank[x])
					|| (single && rows.iter().all(|r| r.slice(start, end).trim().is_empty()))
			};
			if joined {
				last.1 = end;
				continue;
			}
		}
		groups.push((start, end));
	}
	if groups.len() < 2 || !groups.array_windows().any(|&[(_, e), (s, _)]| s - e >= 2) {
		return None;
	}
	let mut starts = vec![0];
	for &[(_, prev_end), (mut start, _)] in groups.array_windows() {
		while start > prev_end && !blank[start - 1] {
			start -= 1;
		}
		starts.push(start);
	}
	let cells = |line: &Laid| -> Vec<String> {
		(0..starts.len())
			.map(|j| {
				let end = starts.get(j + 1).copied().unwrap_or(usize::MAX);
				line.slice(starts[j], end).trim().to_owned()
			})
			.collect()
	};
	Some(Columns { head: cells(header), rows: rows.iter().map(cells).collect() })
}

/// Entries packed into aligned columns (git's `column.ui`), down each column
/// then across; without columns every line is one entry.
///
/// Columns start at the same display column on every row, and git pads each
/// cell by a single blank past the column's longest entry.
///
/// A column starts where a visible character follows a blank on the first row
/// (which fills every column) and on every other row that reaches it, so an
/// entry holding a space (`my file.txt`) stays whole unless every row breaks
/// at that column too.
#[must_use]
pub fn packed(lines: &[&str]) -> Vec<String> {
	packed_columns(lines, Quoting::Literal)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Quoting {
	Literal,
	Git,
}

pub(crate) fn packed_columns(lines: &[&str], quoting: Quoting) -> Vec<String> {
	let laid: Vec<Laid> = lines
		.iter()
		.filter(|l| !l.trim().is_empty())
		.map(|l| Laid::new(l.trim()))
		.collect();
	let words: Vec<Vec<(usize, usize)>> = laid.iter().map(|l| l.words(quoting)).collect();
	let Some(first) = words.first() else {
		return Vec::new();
	};
	let mut starts = vec![0];
	starts.extend(first.iter().skip(1).map(|w| w.0).filter(|&x| {
		laid[1..]
			.iter()
			.zip(&words[1..])
			.all(|(l, w)| l.width <= x || w.iter().any(|w| w.0 == x))
	}));
	let mut out = Vec::new();
	for (j, &from) in starts.iter().enumerate() {
		let to = starts.get(j + 1).copied().unwrap_or(usize::MAX);
		out.extend(
			laid
				.iter()
				.map(|l| l.slice(from, to).trim())
				.filter(|cell| !cell.is_empty())
				.map(str::to_owned),
		);
	}
	out
}

/// A line laid out in display columns (tabs expanded to 8-column stops).
struct Laid {
	/// The text, tabs expanded.
	text:     String,
	/// Each grapheme cluster: byte offset, display column, width.
	clusters: Vec<(usize, usize, usize)>,
	/// Display columns the line takes.
	width:    usize,
}

impl Laid {
	/// Lays out `line`.
	fn new(line: &str) -> Self {
		let mut text = String::with_capacity(line.len());
		let mut clusters = Vec::with_capacity(line.len());
		let mut col = 0;
		for cluster in xutf::graphemes_str(line) {
			if cluster == "\t" {
				for _ in 0..8 - col % 8 {
					clusters.push((text.len(), col, 1));
					text.push(' ');
					col += 1;
				}
				continue;
			}
			let w = xutf::width_str(cluster);
			let at = if w == 0 {
				clusters.last().map_or(col, |l| l.1)
			} else {
				col
			};
			clusters.push((text.len(), at, w));
			text.push_str(cluster);
			col += w;
		}
		Self { text, clusters, width: col }
	}

	/// Clears `blank` at every column a visible character covers.
	fn fill(&self, blank: &mut [bool]) {
		for &(byte, col, w) in &self.clusters {
			if !self.text[byte..].starts_with(char::is_whitespace) {
				blank[col..col + w].fill(false);
			}
		}
	}

	/// Display-column extents of the runs of non-blank characters.
	fn words(&self, quoting: Quoting) -> Vec<(usize, usize)> {
		let mut out: Vec<(usize, usize)> = Vec::new();
		let mut open = false;
		let mut quoted_until = 0;
		for &(byte, col, w) in &self.clusters {
			let tail = &self.text[byte..];
			if byte >= quoted_until && tail.starts_with(char::is_whitespace) {
				open = false;
			} else if open && let Some(last) = out.last_mut() {
				last.1 = col + w;
			} else {
				if quoting == Quoting::Git
					&& let Some(end) = stencil_diff::patch::quoted_end(tail.as_bytes())
				{
					quoted_until = byte + end + 1;
				}
				out.push((col, col + w));
				open = true;
			}
		}
		out
	}

	/// The clusters starting in display columns `from..to`.
	fn slice(&self, from: usize, to: usize) -> &str {
		let byte = |col: usize| {
			self
				.clusters
				.iter()
				.find(|c| c.1 >= col)
				.map_or(self.text.len(), |c| c.0)
		};
		let (a, b) = (byte(from), byte(to));
		&self.text[a..b.max(a)]
	}
}

/// A JSON document as a collapsible tree (objects/arrays open to depth 2),
/// or `None` when not JSON.
///
/// A stream of documents (`jq '.[]'`) shows one node per document; a stream
/// of scalars only isn't read as a tree. Keys are `info`, strings `success`,
/// numbers `num`, booleans and null `accent`; past [`MAX_ROWS`] nodes the
/// rest is summarized.
#[must_use]
pub fn json_tree(text: &str) -> Option<Node> {
	let docs: Vec<Value> = serde_json::Deserializer::from_str(text)
		.into_iter::<Value>()
		.collect::<Result<_, _>>()
		.map_err(|e| tracing::debug!(error = %e, "output is not valid json"))
		.ok()?;
	json_tree_from_docs(&docs)
}

/// Like [`json_tree`], but for already parsed documents.
pub(crate) fn json_tree_from_docs(docs: &[Value]) -> Option<Node> {
	if !docs.iter().any(|d| d.is_object() || d.is_array()) {
		return None;
	}
	let mut budget = MAX_ROWS;
	let nodes = match docs {
		[doc] => children(doc, 0, &mut budget),
		_ => entries(
			docs
				.iter()
				.enumerate()
				.map(|(i, d)| (span(i.to_string(), "muted"), d)),
			docs.len(),
			0,
			&mut budget,
		),
	};
	Some(tree(nodes))
}

/// Tree nodes of the members of object or array `value` at `depth`.
fn children(value: &Value, depth: usize, budget: &mut usize) -> Vec<TreeNode> {
	match value {
		Value::Object(o) => {
			entries(o.iter().map(|(k, v)| (span(k.clone(), "info"), v)), o.len(), depth, budget)
		},
		Value::Array(a) => entries(
			a.iter()
				.enumerate()
				.map(|(i, v)| (span(i.to_string(), "muted"), v)),
			a.len(),
			depth,
			budget,
		),
		_ => Vec::new(),
	}
}

/// Tree nodes of `total` labeled values, spending `budget`.
fn entries<'a>(
	items: impl Iterator<Item = (Span, &'a Value)>,
	total: usize,
	depth: usize,
	budget: &mut usize,
) -> Vec<TreeNode> {
	let mut out = Vec::new();
	for (i, (key, value)) in items.enumerate() {
		if *budget == 0 {
			let more = stencil_i18n::tr!("build.more_raw_shows_everything", hidden = total - i);
			out.push(TreeNode { label: vec![span(more, "muted")], ..TreeNode::default() });
			break;
		}
		*budget -= 1;
		let mut label = vec![key];
		match value {
			Value::Object(o) => label.push(span(
				format!(" {{…}} {}", stencil_i18n::tr!("counts.keys", count = o.len())),
				"muted",
			)),
			Value::Array(a) => label.push(span(
				format!(" […] {}", stencil_i18n::tr!("counts.items", count = a.len())),
				"muted",
			)),
			scalar => {
				label.push(span(": ", "muted"));
				label.push(scalar_span(scalar));
			},
		}
		out.push(TreeNode {
			label,
			icon: None,
			open: depth < 2,
			children: children(value, depth + 1, budget),
		});
	}
	out
}

/// A scalar JSON value as a typed span.
fn scalar_span(value: &Value) -> Span {
	match value {
		Value::String(_) => span(value.to_string(), "success"),
		Value::Number(n) => span(n.to_string(), "num"),
		_ => span(value.to_string(), "accent"),
	}
}

/// `file:line[:col]` at the start of a line.
#[must_use]
pub fn location(s: &str) -> Option<(&str, u32, Option<u32>)> {
	// A path ends before the first blank, and before what follows a scheme.
	let word = &s[..s.find(char::is_whitespace).unwrap_or(s.len())];
	let word = word.find("://").map_or(word, |scheme| &word[..scheme + 3]);
	for (at, _) in word.match_indices(':') {
		let path = &s[..at];
		if path.is_empty() {
			return None;
		}
		let rest = &s[at + 1..];
		let Some((line, after)) = number(rest) else {
			continue;
		};
		if path.bytes().all(|b| b.is_ascii_digit()) {
			return None;
		}
		let col = after.strip_prefix(':').and_then(number).map(|(c, _)| c);
		return Some((path, line, col));
	}
	None
}

/// A leading decimal number of `s` ended by `:`, whitespace or the end, and
/// what follows it.
fn number(s: &str) -> Option<(u32, &str)> {
	let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
	let rest = &s[end..];
	if end == 0
		|| !(rest.is_empty() || rest.starts_with(':') || rest.starts_with(char::is_whitespace))
	{
		return None;
	}
	Some((s[..end].parse().ok()?, rest))
}

/// Human sizes (`4.0K`, `1.2G`, `512B`) to bytes.
///
/// A bare unit letter (`K`, as `ls`, `du` and `df` print) and `Ki`/`KiB`
/// are powers of 1024; a unit with `B` (`kB`, `MB`, as `docker` and `pip`
/// print) is decimal.
#[must_use]
pub fn size(s: &str) -> Option<u64> {
	let s = s.trim();
	let end = s
		.find(|c: char| !(c.is_ascii_digit() || c == '.'))
		.unwrap_or(s.len());
	let value: f64 = s[..end].parse().ok()?;
	let unit = s[end..].trim().to_ascii_lowercase();
	let mut chars = unit.chars();
	let power = match chars.next() {
		None | Some('b') if unit.len() <= 1 || unit == "bytes" || unit == "byte" => {
			return Some(value.round() as u64);
		},
		Some('k') => 1,
		Some('m') => 2,
		Some('g') => 3,
		Some('t') => 4,
		Some('p') => 5,
		Some('e') => 6,
		_ => return None,
	};
	let base: f64 = match chars.as_str() {
		"" | "i" | "ib" => 1024.0,
		"b" => 1000.0,
		_ => return None,
	};
	Some((value * base.powi(power)).round() as u64)
}

/// A line of a box-drawn tree as `cargo tree`, `uv tree`, `npm ls`,
/// `pnpm ls`/`why`, `bun pm ls`/`why` and `yarn list` print it; [`branch`]
/// reads one, [`Forest`] nests them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Branch<'a> {
	/// Text at column 0 with no glyph: a tree's root (`stencil v0.1.0`,
	/// `demo@1.0.0 /path`).
	Root(&'a str),
	/// An entry whose branch glyph (`├`, `└`, `|-`, `` `- ``, `+-`) sits at
	/// display `column`, whatever the tool's indent width.
	Node {
		/// Display column of the glyph.
		column: usize,
		/// Text after the glyph.
		label:  &'a str,
	},
	/// A header over the entries after it whose glyphs sit at `column`, until
	/// a shallower entry or another header there: cargo's
	/// `[build-dependencies]` (drawn at that column) and pnpm's
	/// `dependencies:` (a project's top-level entries, wherever it's drawn).
	Group {
		/// Display column of the entries it heads.
		column: usize,
		/// Its text (`[dev-dependencies]`, `dependencies:`).
		label:  &'a str,
	},
}

impl<'a> Branch<'a> {
	/// Its text, glyphs and prefix left out.
	#[must_use]
	pub const fn label(&self) -> &'a str {
		match *self {
			Self::Root(label) | Self::Node { label, .. } | Self::Group { label, .. } => label,
		}
	}

	/// Nesting rank: an entry nests under the nearest earlier line of lower
	/// rank, so a group sits between its parent and the entries at its column.
	const fn rank(&self) -> usize {
		match *self {
			Self::Root(_) => 0,
			Self::Group { column, .. } => 2 * column + 1,
			Self::Node { column, .. } => 2 * column + 2,
		}
	}
}

/// Reads one line of a box-drawn tree.
///
/// Rails may be Unicode (`├── `, `│   `, `├─┬ `) or ASCII (`|-- `,
/// `` `-- ``, `|   `, `+-- `) at any indent width. `None` for blank lines
/// and text under a tree's rails that isn't an entry or a header (a line
/// starting with `│` is never a root).
#[must_use]
pub fn branch(line: &str) -> Option<Branch<'_>> {
	let mut rest = line.trim_end();
	let mut column = 0;
	loop {
		let mut chars = rest.chars();
		match (chars.next(), chars.next()) {
			(Some('├' | '└'), _) | (Some('|' | '`' | '+'), Some('-')) => {
				let label = rest
					.trim_start_matches(['├', '└', '─', '┬', '┐', '|', '`', '+', '-'])
					.trim_start();
				return (!label.is_empty()).then_some(Branch::Node { column, label });
			},
			(Some(c @ ('│' | '|' | ' ')), _) => {
				rest = &rest[c.len_utf8()..];
				column += 1;
			},
			(Some(_), _) => break,
			(None, _) => return None,
		}
	}
	if rest.starts_with('[') && rest.ends_with(']') {
		return Some(Branch::Group { column, label: rest });
	}
	let word = rest
		.strip_suffix(':')
		.is_some_and(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphabetic()));
	if word {
		return Some(Branch::Group { column: 0, label: rest });
	}
	(column == 0).then_some(Branch::Root(rest))
}

/// Nests [`Branch`]es in document order into a forest of [`TreeNode`]s.
///
/// An entry goes under the nearest earlier root, group or shallower entry,
/// so a group holds exactly the entries listed after it at its column (and
/// theirs).
#[derive(Debug, Default)]
pub struct Forest {
	/// Nodes still taking children, outermost first, with their ranks.
	open:  Vec<(usize, TreeNode)>,
	/// Finished top-level nodes.
	roots: Vec<TreeNode>,
}

impl Forest {
	/// Adds `branch` as the node `make` builds from its depth (0 for a node
	/// with no parent, 1 under one, …).
	pub fn push(&mut self, branch: &Branch<'_>, make: impl FnOnce(usize) -> TreeNode) {
		let rank = branch.rank();
		while self.open.last().is_some_and(|(r, _)| *r >= rank) {
			self.close();
		}
		let node = make(self.open.len());
		self.open.push((rank, node));
	}

	/// The node pushed last, for text that continues it (`npm explain`'s
	/// locations).
	pub fn last(&mut self) -> Option<&mut TreeNode> {
		self.open.last_mut().map(|(_, node)| node)
	}

	/// Whether nothing was pushed.
	#[must_use]
	pub const fn is_empty(&self) -> bool {
		self.open.is_empty() && self.roots.is_empty()
	}

	/// The top-level nodes, every child in place.
	#[must_use]
	pub fn finish(mut self) -> Vec<TreeNode> {
		while !self.open.is_empty() {
			self.close();
		}
		self.roots
	}

	/// Hands the innermost open node to its parent (or the roots).
	fn close(&mut self) {
		if let Some((_, node)) = self.open.pop() {
			match self.open.last_mut() {
				Some((_, parent)) => parent.children.push(node),
				None => self.roots.push(node),
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::testing::find;

	#[test]
	fn packed_treats_quotes_as_literal_cell_text() {
		assert_eq!(packed(&["\"foo  zoo\"", "bar   zip"]), ["\"foo", "bar", "zoo\"", "zip"]);
	}

	/// Labels of `nodes` and their descendants as `depth:label`, depth-first.
	fn outline(nodes: &[TreeNode], depth: usize, out: &mut Vec<String>) {
		for n in nodes {
			let text: String = n.label.iter().filter_map(|s| s["t"].as_str()).collect();
			out.push(format!("{depth}:{text}"));
			outline(&n.children, depth + 1, out);
		}
	}

	/// The forest `text` reads to, outlined.
	fn forest(text: &str) -> Vec<String> {
		let mut forest = Forest::default();
		for b in text.lines().filter_map(branch) {
			forest.push(&b, |_| TreeNode { label: vec![span(b.label(), "")], ..TreeNode::default() });
		}
		let mut out = Vec::new();
		outline(&forest.finish(), 0, &mut out);
		out
	}

	#[test]
	fn trees_nest_by_glyph_column_in_any_charset_and_width() {
		let deep = "a v1\n├── b v1\n│   └── c v1\n│       └── d v1\n└── e v1\n";
		let ascii = "a v1\n|-- b v1\n|   `-- c v1\n|       `-- d v1\n`-- e v1\n";
		let npm = "a@1\n├─┬ b@1\n│ └─┬ c@1\n│   └── d@1\n└── e@1\n";
		let want = ["0:a v1", "1:b v1", "2:c v1", "3:d v1", "1:e v1"];
		assert_eq!(forest(deep), want);
		assert_eq!(forest(ascii), want);
		assert_eq!(forest(npm), want.map(|w| w.replace(" v", "@")));
		assert_eq!(branch("│   │"), None);
		assert_eq!(branch("│   node_modules/x"), None, "text under rails is never a root");
	}

	#[test]
	fn headers_group_the_entries_after_them_at_their_column() {
		let cargo = "\
a v1
├── b v1
│   └── c v1
│   [build-dependencies]
│   ├── d v1
│   │   [build-dependencies]
│   │   └── e v1
│   └── f v1
│       └── g v1
├── h v1
│   [dev-dependencies]
└── i v1
[dev-dependencies]
└── j v1

k v1
└── l v1
";
		assert_eq!(forest(cargo), [
			"0:a v1",
			"1:b v1",
			"2:c v1",
			"2:[build-dependencies]",
			"3:d v1",
			"4:[build-dependencies]",
			"5:e v1",
			"3:f v1",
			"4:g v1",
			"1:h v1",
			"2:[dev-dependencies]",
			"1:i v1",
			"1:[dev-dependencies]",
			"2:j v1",
			"0:k v1",
			"1:l v1",
		]);
		let pnpm =
			"p@1 /x\n│\n│   dependencies:\n├─┬ a@1\n│ └── b@1\n│\n│   devDependencies:\n└── c@1\n";
		assert_eq!(forest(pnpm), [
			"0:p@1 /x",
			"1:dependencies:",
			"2:a@1",
			"3:b@1",
			"1:devDependencies:",
			"2:c@1",
		]);
	}

	#[test]
	fn docker_ps_keeps_multi_word_headers_and_empty_cells() {
		let out = "\
CONTAINER ID   IMAGE                               COMMAND                  CREATED       STATUS                    PORTS                                                    NAMES
348e8e895894   mysql:8.4                           \"docker-entrypoint.s…\"   7 days ago    Exited (255) 4 days ago   0.0.0.0:3306->3306/tcp, [::]:3306->3306/tcp, 33060/tcp   shop-mysql-1
f73148a475b2   clickhouse/clickhouse-server:24.8   \"/entrypoint.sh\"         12 days ago   Exited (0) 11 days ago                                                             shop-clickhouse-1
";
		let t = columns(&out.lines().collect::<Vec<_>>()).unwrap();
		assert_eq!(t.head, [
			"CONTAINER ID",
			"IMAGE",
			"COMMAND",
			"CREATED",
			"STATUS",
			"PORTS",
			"NAMES"
		]);
		assert_eq!(t.rows[0][2], "\"docker-entrypoint.s…\"");
		assert_eq!(t.rows[0][5], "0.0.0.0:3306->3306/tcp, [::]:3306->3306/tcp, 33060/tcp");
		assert_eq!(t.rows[1], [
			"f73148a475b2",
			"clickhouse/clickhouse-server:24.8",
			"\"/entrypoint.sh\"",
			"12 days ago",
			"Exited (0) 11 days ago",
			"",
			"shop-clickhouse-1",
		]);
	}

	#[test]
	fn ps_aux_right_aligned_numbers_take_the_gap_before_their_header() {
		let out = "\
USER   PID %CPU %MEM        VSZ     RSS TTY     STAT START TIME  COMMAND
can    459  0.0  0.1  488936624   69680 ?       Rsl  Sep27 00:04 \
		           /System/Library/CoreServices/loginwindow.app/Contents/MacOS/loginwindow console
can    678  0.0  0.0  488852688    8320 ?       Rl   Sep27 00:01 /usr/sbin/distnoted agent
root 12683 12.5  0.0  488887488   24144 ?       Rl   Sep27 00:00 /usr/libexec/UserEventAgent (Aqua)
";
		let t = columns(&out.lines().collect::<Vec<_>>()).unwrap();
		assert_eq!(t.head, [
			"USER", "PID", "%CPU", "%MEM", "VSZ", "RSS", "TTY", "STAT", "START", "TIME", "COMMAND"
		]);
		assert_eq!(t.rows[2][..6], ["root", "12683", "12.5", "0.0", "488887488", "24144"]);
		assert_eq!(t.rows[1][10], "/usr/sbin/distnoted agent");
		assert_eq!(t.rows[2][10], "/usr/libexec/UserEventAgent (Aqua)");
	}

	#[test]
	fn df_mount_points_stay_whole_even_when_short() {
		let out = "\
Filesystem            Size    Used   Avail Capacity iused ifree %iused  Mounted on
/dev/disk3s1s1       1.8Ti    13Gi   619Gi     3%    484k  4.3G    0%   /
devfs                370Ki   370Ki     0Bi   100%    1.3k     0  100%   /dev
/dev/disk3s6         1.8Ti    24Ki   619Gi     1%       0  6.5G    0%   /System/Volumes/VM
";
		let lines: Vec<&str> = out.lines().collect();
		let t = columns(&lines).unwrap();
		assert_eq!(t.head.len(), 9);
		assert_eq!(t.head[8], "Mounted on");
		assert_eq!(t.rows[1], [
			"devfs", "370Ki", "370Ki", "0Bi", "100%", "1.3k", "0", "100%", "/dev"
		]);
		let short = columns(&lines[..3]).unwrap();
		assert_eq!(short.head[8], "Mounted on", "an empty trailing word joins its header");
	}

	#[test]
	fn header_only_splits_on_wide_gaps_and_prose_declines() {
		let t = columns(&["CONTAINER ID   IMAGE     COMMAND   CREATED"]).unwrap();
		assert_eq!(t.head, ["CONTAINER ID", "IMAGE", "COMMAND", "CREATED"]);
		assert!(t.rows.is_empty());
		let prose = [
			"The quick brown fox jumps over the lazy dog",
			"and then it ran away into the forest, never to be seen",
			"again by anyone in the village at all",
		];
		assert_eq!(columns(&prose), None);
		assert_eq!(
			columns(&["NAME   AGE", "averyveryverylongname 5"]),
			None,
			"rows that cross the gutter"
		);
		assert_eq!(columns(&[]), None);
		assert_eq!(columns(&["single"]), None);
	}

	#[test]
	fn json_trees_type_their_values_and_open_two_levels() {
		let node =
			json_tree(r#"{"name":"tern","n":3,"ok":true,"none":null,"deps":{"a":{"b":[1,2]}}}"#)
				.unwrap();
		let nodes = node["p"]["nodes"].as_array().unwrap();
		assert_eq!(nodes.len(), 5);
		let by_key = |k: &str| nodes.iter().find(|n| n["label"][0]["t"] == k).unwrap();
		let style = |k: &str| by_key(k)["label"][2]["s"].as_str().unwrap().to_owned();
		assert_eq!([style("name"), style("n"), style("ok"), style("none")], [
			"success", "num", "accent", "accent"
		]);
		assert_eq!(by_key("name")["label"][2]["t"], "\"tern\"");
		assert_eq!(by_key("name")["label"][0]["s"], "info");
		let deps = by_key("deps");
		assert_eq!(deps["label"][1]["t"], " {…} 1 key");
		assert_eq!(deps["open"], true);
		assert_eq!(deps["children"][0]["open"], true);
		assert_eq!(deps["children"][0]["children"][0]["open"], false, "depth 2 starts closed");
		assert_eq!(find(&node, "tree").len(), 1);
	}

	#[test]
	fn json_streams_arrays_and_non_json() {
		let stream = json_tree("{\"a\":1}\n{\"a\":2}\n").unwrap();
		assert_eq!(stream["p"]["nodes"].as_array().unwrap().len(), 2);
		assert!(json_tree("\"just a string\"\n42").is_none());
		assert!(json_tree("not json").is_none());
		assert!(json_tree("{\"a\": ").is_none());
		let big = format!("[{}]", vec!["0"; MAX_ROWS + 7].join(","));
		let nodes = json_tree(&big).unwrap()["p"]["nodes"]
			.as_array()
			.unwrap()
			.clone();
		assert_eq!(nodes.len(), MAX_ROWS + 1);
		assert_eq!(nodes[MAX_ROWS]["label"][0]["t"], "… 7 more (Raw shows everything)");
	}

	#[test]
	fn locations_read_path_line_and_optional_column() {
		assert_eq!(location("src/main.rs:12:5: error: x"), Some(("src/main.rs", 12, Some(5))));
		assert_eq!(location("Makefile:3: *** missing"), Some(("Makefile", 3, None)));
		assert_eq!(location("a.ts:7"), Some(("a.ts", 7, None)));
		assert_eq!(location("C:12:4"), Some(("C", 12, Some(4))));
		assert_eq!(location("12:30:01 started"), None);
		assert_eq!(location("error: something: 3"), None);
		assert_eq!(location("http://host:80/x"), None);
		assert_eq!(location("a.rs:12abc"), None);
		assert_eq!(location("no location"), None);
	}

	#[test]
	fn sizes_read_binary_letters_and_decimal_byte_units() {
		assert_eq!(size("512B"), Some(512));
		assert_eq!(size("12"), Some(12));
		assert_eq!(size("4.0K"), Some(4096));
		assert_eq!(size("1.5Gi"), Some(1_610_612_736));
		assert_eq!(size("2MiB"), Some(2_097_152));
		assert_eq!(size("1.2GB"), Some(1_200_000_000));
		assert_eq!(size(" 3.1 kB "), Some(3100));
		assert_eq!(size("0Bi"), None);
		assert_eq!(size("-"), None);
		assert_eq!(size("1.2X"), None);
		assert_eq!(size(""), None);
	}
}
