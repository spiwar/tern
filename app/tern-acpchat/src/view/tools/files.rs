//! File shapes: `read` (Claude `Read`, Codex read commands and `view_image`,
//! Antigravity `read_file`, Claude `WebFetch` as omp's read of a URL; runs of
//! reads as one group), `edit` (`Edit`, `MultiEdit`, Codex `fileChange`,
//! Antigravity `edit_file`), `write` (`Write`, a Codex add, Antigravity
//! `write_file`) and `notebook` (`NotebookEdit`, `NotebookRead`).

use std::{
	fmt::Write as _,
	path::{Path, PathBuf},
};

use serde_json::Value;
use stencil_acp::acp;
use stencil_filetype::FileType;
use tern_sdk::ui::{self, Hunk, Node, Span};

use super::{
	Card, Clamp, Cx, FileRow, NumLine, diff_hunks, diff_meta, display_path, error_message, fail,
	file_href, file_row, hunk_stats, input, input_u64, input_value, lang_of, line_href,
	location_line, note_text, notice_text, numbered_code, output_text, path_input, path_of,
	stats_text, texts, tool_response, unfence,
};
use crate::{
	model::{Tool, ToolStatus},
	msg::Msg,
};

/// Content lines a URL read shows (omp's `PREVIEW_LIMITS.EXPANDED_LINES`).
const URL_LINES: usize = 12;
/// A write's collapsed clamp (omp's `NATIVE_WRITE_PREVIEW`).
const WRITE_CLAMP: u32 = 8;
/// A figure write's collapsed clamp (omp's `NATIVE_FIGURE_PREVIEW_LINES`).
const FIGURE_CLAMP: u32 = 26;

// ---------------------------------------------------------------------------
// read
// ---------------------------------------------------------------------------

/// omp's read (`read.ts`): inline `Read` · `path:range` (link), the content
/// as numbered `code` from its first line (Markdown files as `md`, images as
/// an `image`), no collapsed preview. A URL (`WebFetch`) is omp's read of a
/// URL instead.
pub(super) fn read(tool: &Tool, cx: &Cx<'_>) -> Card {
	if let Some(url) = input(tool, "url") {
		return read_url(tool, url);
	}
	let file = ReadFile::of(tool, cx);
	let mut card = Card::new(stencil_i18n::tr!("view_tools_files.read").into_owned(), "path");
	card.target = Some(file.target());
	card.href.clone_from(&file.href);
	if let Some(pages) = input(tool, "pages") {
		card
			.meta
			.push(stencil_i18n::tr!("view_tools_files.pages", pages = pages).into());
	}
	card.inline = true;
	if tool.status == ToolStatus::Done {
		card.body = read_body(tool, &file);
	}
	card
}

/// omp's read group (`read-group.tsx` with its default, content previews
/// off): inline `Read`; one file → its `path:range` head, the reads' content
/// folded under it as a lone read's is; several → their [`file_names`] over
/// one row per read (role `omp.tool.file`: range, link, status tone, error
/// detail), always shown. Completed image reads go in a gallery instead
/// of file rows, even when the same path was read several times.
pub(super) fn read_group(reads: &[&Tool], cx: &Cx<'_>) -> Card {
	let files: Vec<ReadFile> = reads.iter().map(|t| ReadFile::of(t, cx)).collect();
	let mut targets: Vec<String> = files.iter().map(ReadFile::target).collect();
	targets.sort_unstable();
	targets.dedup();
	let failed = reads.iter().find(|t| t.status == ToolStatus::Error);
	let mut card = Card::new(stencil_i18n::tr!("view_tools_files.read").into_owned(), "path");
	card.inline = true;
	let mut images = Vec::new();
	for (tool, file) in reads.iter().zip(&files) {
		if tool.status == ToolStatus::Done {
			for (i, (_, blob)) in tool.images.iter().enumerate() {
				images.push(read_image(file, blob, &format!("{}:{i}", tool.id), "omp.reads.image"));
			}
		}
	}
	if targets.len() <= 1 && images.is_empty() {
		if let Some(file) = files.first() {
			card.target = Some(file.target());
			card.href.clone_from(&file.href);
		}
		for (tool, file) in reads.iter().zip(&files) {
			let body = settled_body(tool, file);
			if !body.is_empty() {
				card.body.push(
					ui::col()
						.key(format!("p{}", tool.id))
						.role("omp.tool.read.preview")
						.gap("xs")
						.children(body)
						.into(),
				);
			}
		}
		if let Some(tool) = failed {
			fail(&mut card, &read_error(tool));
		}
	} else {
		if !images.is_empty() {
			let row = ui::row()
				.key("images")
				.role("omp.reads.images")
				.children(images);
			card
				.body
				.push(ui::col().key("reads").role("omp.reads").child(row).into());
		}
		card.target = Some(file_names(files.iter().map(|f| f.path.as_str())));
		card.target_kind = "text";
		if failed.is_some() {
			card.tone = Some("error");
		}
		for (tool, file) in reads.iter().zip(&files) {
			if tool.status == ToolStatus::Done && !tool.images.is_empty() {
				continue;
			}
			let error = (tool.status == ToolStatus::Error).then(|| read_error(tool));
			let tone = match tool.status {
				ToolStatus::Error => Some("error"),
				ToolStatus::Pending | ToolStatus::Running => Some("pending"),
				ToolStatus::Cancelled => Some("warning"),
				ToolStatus::Done => None,
			};
			card.body.push(file_row(&file.path, FileRow {
				range: file.range.as_deref(),
				href: file.href.clone(),
				icon: error.is_some().then_some("x-circle"),
				tone,
				detail: error
					.as_deref()
					.map(|e| format!("— {}", e.lines().next().unwrap_or(""))),
				key: Some(tool.id.clone()),
				..FileRow::default()
			}));
		}
		card.open = true;
	}
	card
}

/// A grouped read's content once it settled well.
fn settled_body(tool: &Tool, file: &ReadFile) -> Vec<Node<Msg>> {
	if tool.status == ToolStatus::Done {
		read_body(tool, file)
	} else {
		Vec::new()
	}
}

fn read_image(file: &ReadFile, blob: &str, key: &str, role: &str) -> Node<Msg> {
	let mut image = ui::image()
		.key(key)
		.role(role)
		.blob(blob)
		.alt(file.path.as_str());
	if let Some(abs) = &file.abs {
		image = image.path(abs.display().to_string());
	}
	image.into()
}

/// A failed read's message (omp's `#errorFor`: `Read failed` without one).
fn read_error(tool: &Tool) -> String {
	error_message(tool)
		.filter(|m| !m.trim().is_empty())
		.unwrap_or_else(|| stencil_i18n::tr!("view_tools_files.read_failed").into_owned())
}

/// The file a read is about, as its head shows it.
struct ReadFile {
	/// Its display path (cwd-relative, else `~/…`); `…` when unknown.
	path:  String,
	/// omp's range selector (`:1-20`, `:40`) from `offset` / `limit`.
	range: Option<String>,
	/// Its `file://` link.
	href:  Option<String>,
	/// Its absolute path.
	abs:   Option<PathBuf>,
}

impl ReadFile {
	/// The file of `tool`: its path input (Claude `file_path`, Codex
	/// `view_image`'s `path`, Antigravity `Path`), else its first location
	/// (Codex reads), else the path in its title (`Read file '…'`, `View
	/// Image …`), else Claude's `toolResponse.file.filePath`. The range is
	/// Claude's `offset` / `limit` or Antigravity's inclusive `StartLine` /
	/// `EndLine`.
	fn of(tool: &Tool, cx: &Cx<'_>) -> Self {
		let raw = path_input(tool)
			.map(PathBuf::from)
			.or_else(|| tool.locations.first().map(|l| l.path.clone()))
			.or_else(|| title_path(&tool.title).map(PathBuf::from))
			.or_else(|| {
				tool_response(tool)
					.and_then(|r| r.get("file")?.get("filePath")?.as_str())
					.map(PathBuf::from)
			});
		let given = |key: &str| input_value(tool, key).is_some();
		let range = if given("StartLine") || given("EndLine") {
			let start = input_u64(tool, "StartLine").unwrap_or(1);
			Some(match input_u64(tool, "EndLine") {
				Some(end) if end > start => format!(":{start}-{end}"),
				_ => format!(":{start}"),
			})
		} else if given("offset") || given("limit") {
			let start = input_u64(tool, "offset").unwrap_or(1);
			Some(match input_u64(tool, "limit") {
				Some(limit) if limit > 0 => format!(":{start}-{}", start + limit - 1),
				_ => format!(":{start}"),
			})
		} else {
			None
		};
		match raw {
			Some(raw) => {
				// Without a range of its own, the location's line (ACP
				// `locations[].line`) is the head's `:line` and the link's;
				// line 1 is where any whole-file read starts (Claude's), not
				// worth a range.
				let line = range
					.is_none()
					.then(|| location_line(tool, &raw, cx.cwd))
					.flatten()
					.filter(|&line| line > 1);
				Self {
					path:  display_path(&raw, cx.cwd),
					range: range.or_else(|| line.map(|l| format!(":{l}"))),
					href:  Some(line_href(file_href(&raw, cx.cwd), line)),
					abs:   Some(super::absolute(&raw, cx.cwd)),
				}
			},
			None => Self { path: "…".to_owned(), range, href: None, abs: None },
		}
	}

	/// The head target: `path:range`.
	fn target(&self) -> String {
		format!("{}{}", self.path, self.range.as_deref().unwrap_or(""))
	}

	/// The grammar of the file.
	fn lang(&self) -> Option<&'static str> {
		lang_of(self.abs.as_deref().unwrap_or_else(|| Path::new(&self.path)))
	}

	/// Whether omp shows the file as Markdown (`text/markdown`).
	fn markdown(&self) -> bool {
		self.lang() == Some("markdown")
	}
}

/// The path in a Codex read title: `Read file 'src/lib.rs'`, `View Image
/// /work/shot.png`.
fn title_path(title: &str) -> Option<&str> {
	if let Some(path) = title.strip_prefix("View Image ") {
		return Some(path.trim()).filter(|p| !p.is_empty());
	}
	let start = title.find('\'')? + 1;
	let end = title.rfind('\'')?;
	(end > start).then(|| &title[start..end])
}

/// What a settled read shows: its image, notebook cells or text (numbered
/// `code`, or `md` for Markdown).
fn read_body(tool: &Tool, file: &ReadFile) -> Vec<Node<Msg>> {
	if let Some((_, blob)) = tool.images.first() {
		return vec![read_image(file, blob, "image", "omp.tool.read.image")];
	}
	let response = tool_response(tool);
	match response.and_then(|r| r.get("type")).and_then(Value::as_str) {
		Some("notebook") => {
			let cells = response
				.and_then(|r| r.get("file")?.get("cells")?.as_array())
				.map_or_default(Vec::as_slice);
			return notebook_cells(cells);
		},
		Some("file_unchanged") => {
			return vec![note_text(stencil_i18n::tr!(
				"view_tools_files.unchanged_since_the_last_read"
			))];
		},
		Some("pdf" | "parts") => {
			return output_text(tool)
				.map_or_default(|t| vec![note_text(strip_reminders(unfence(&t)))]);
		},
		_ => {},
	}
	if input(tool, "Path").is_some()
		&& let Some(text) = output_text(tool).filter(|text| without_lines(text))
	{
		return vec![note_text(text)];
	}
	let Some(text) = read_text(tool) else {
		return Vec::new();
	};
	if text.text.is_empty() {
		return text.notice.map(notice_text).into_iter().collect();
	}
	let mut out = if file.markdown() {
		vec![ui::md(text.text.as_str()).key("md").into()]
	} else if let Some(start) = text.start {
		let numbered: Vec<NumLine<'_>> = text
			.text
			.split('\n')
			.enumerate()
			.map(|(i, line)| NumLine {
				n:    Some(
					text
						.numbers
						.as_ref()
						.and_then(|n| n.get(i).copied())
						.unwrap_or(start + i as u64),
				),
				text: line,
				mark: false,
			})
			.collect();
		numbered_code(&numbered, file.lang()).into_iter().collect()
	} else {
		let code = ui::code(text.text.as_str()).key("code");
		vec![
			match file.lang() {
				Some(lang) => code.lang(lang),
				None => code,
			}
			.into(),
		]
	};
	out.extend(text.notice.map(notice_text));
	out
}

/// A read's text and where its lines start.
struct ReadText {
	/// The first line's number, when the agent says or implies it.
	start:   Option<u64>,
	/// Each line's number, when the agent numbered them.
	numbers: Option<Vec<u64>>,
	/// The lines.
	text:    String,
	/// A truncation notice.
	notice:  Option<String>,
}

/// Whether `text` is what Antigravity's `read_file` says of a file it has no
/// lines of: an empty one, or media the model sees (`Showing 0–5000 ms.` above
/// a video's).
fn without_lines(text: &str) -> bool {
	let media = |line: &str| line.starts_with("Showing binary file of type ");
	match text.split_once('\n') {
		Some((span, line)) => span.contains(" ms") && media(line),
		None => text == "File is empty" || media(text),
	}
}

/// The lines Antigravity's `read_file` returned, from the head above them.
struct ShownLines<'a> {
	/// The first line's number, unless they are a later part of a cut read.
	first:  Option<u64>,
	/// Whether they are the whole file.
	whole:  bool,
	/// Whether they are only a part of the lines asked for.
	cut:    bool,
	/// The head as a notice.
	notice: &'a str,
}

impl<'a> ShownLines<'a> {
	/// `head` as `Showing lines 2-4 of 5`, or, at agy's size limit, `Partial
	/// read (lines 1-228 of 228). Showing bytes 0-46080 of 46359 in this line
	/// range, truncated at the 46080-byte limit. To read the rest …`.
	fn of(head: &'a str) -> Option<Self> {
		let (span, bytes) = if let Some(span) = head.strip_prefix("Showing lines ") {
			(span, None)
		} else {
			let part = head.strip_prefix("Partial read (lines ")?;
			let (span, bytes) = part.split_once("). Showing bytes ")?;
			(span, Some(bytes))
		};
		let (lines, total) = span.split_once(" of ")?;
		let (first, last) = lines.split_once('-')?;
		let number = |n: &str| n.parse::<u64>().ok();
		let (first, last, total) = (number(first)?, number(last)?, number(total)?);
		Some(Self {
			first:  bytes
				.is_none_or(|bytes| bytes.starts_with("0-"))
				.then_some(first),
			whole:  first == 1 && last == total,
			cut:    bytes.is_some(),
			notice: head.split(" To read the rest ").next().unwrap_or(head),
		})
	}
}

/// The text a read returned: Claude's `FileReadOutput` (`file.content` from
/// `file.startLine`), else the content's text (Claude's fenced `N\t` lines
/// keep their numbers, Antigravity's count from its head ([`ShownLines`]),
/// Codex's plain output from the `offset` or 1), else a string `rawOutput`
/// without its `<system-reminder>`s. Antigravity's head is a notice when it
/// read part of the file unasked or less than was asked for.
fn read_text(tool: &Tool) -> Option<ReadText> {
	if let Some(response) = tool_response(tool)
		&& response.get("type").and_then(Value::as_str) == Some("text")
		&& let Some(file) = response.get("file")
		&& let Some(content) = file.get("content").and_then(Value::as_str)
	{
		let truncated = file.get("truncatedByTokenCap").and_then(Value::as_bool) == Some(true);
		let notice = truncated.then(|| {
			let n = |k: &str| file.get(k).and_then(Value::as_u64).unwrap_or(0);
			stencil_i18n::tr!(
				"view_tools_files.truncated",
				shown = n("numLines"),
				total = n("totalLines")
			)
		});
		return Some(ReadText {
			start: Some(file.get("startLine").and_then(Value::as_u64).unwrap_or(1)),
			numbers: None,
			text: content
				.strip_suffix('\n')
				.unwrap_or(content)
				.replace('\r', ""),
			notice,
		});
	}
	let joined = texts(tool).map(unfence).collect::<Vec<_>>().join("\n");
	let raw = if joined.trim().is_empty() {
		match &tool.raw_output {
			Some(Value::String(s)) => strip_reminders(s),
			_ => return None,
		}
	} else {
		joined
	};
	let raw = raw.replace('\r', "");
	let mut body = raw.strip_suffix('\n').unwrap_or(&raw);
	let mut notice = None;
	if let Some((head, last)) = body.rsplit_once('\n')
		&& last.starts_with("[File truncated")
	{
		notice = Some(last.trim_matches(['[', ']']).to_owned());
		body = head;
	}
	let (head, rest) = body.split_once('\n').unwrap_or((body, ""));
	if input(tool, "Path").is_some()
		&& let Some(shown) = ShownLines::of(head)
	{
		let asked = ["StartLine", "EndLine"]
			.into_iter()
			.any(|key| input_value(tool, key).is_some());
		if shown.cut || !shown.whole && !asked {
			notice = Some(shown.notice.to_owned());
		}
		// Older versions of agy number them (`2: code`).
		let lines =
			numbered_lines(rest, |r| r.strip_prefix(": ").or_else(|| (r == ":").then_some("")))
				.filter(|lines| Some(lines[0].0) == shown.first);
		return Some(match lines {
			Some(lines) => numbered(lines, notice),
			None => ReadText { start: shown.first, numbers: None, text: rest.to_owned(), notice },
		});
	}
	if let Some(lines) =
		numbered_lines(body, |r| r.strip_prefix('\t').or_else(|| r.strip_prefix('→')))
	{
		return Some(numbered(lines, notice));
	}
	Some(ReadText {
		start: Some(input_u64(tool, "offset").unwrap_or(1)),
		numbers: None,
		text: body.to_owned(),
		notice,
	})
}

/// The [`ReadText`] of numbered `lines`.
fn numbered(lines: Vec<(u64, &str)>, notice: Option<String>) -> ReadText {
	let start = lines.first().map(|(n, _)| *n);
	let (numbers, text): (Vec<u64>, Vec<&str>) = lines.into_iter().unzip();
	ReadText { start, numbers: Some(numbers), text: text.join("\n"), notice }
}

/// Numbered lines (`cat -n`'s `     1\tcode`, Claude's `1→code`, older
/// Antigravity's `1: code`) split into number and text, `sep` taking the
/// separator off what follows a number; `None` unless every line is one.
fn numbered_lines(text: &str, sep: fn(&str) -> Option<&str>) -> Option<Vec<(u64, &str)>> {
	let mut out = Vec::new();
	for line in text.split('\n') {
		let t = line.trim_start();
		let digits = t.bytes().take_while(u8::is_ascii_digit).count();
		if digits == 0 {
			return None;
		}
		let n = t[..digits].parse().ok()?;
		out.push((n, sep(&t[digits..])?));
	}
	(!out.is_empty()).then_some(out)
}

/// `text` without its `<system-reminder>…</system-reminder>` blocks, trailing
/// space trimmed.
fn strip_reminders(text: &str) -> String {
	const OPEN: &str = "<system-reminder>";
	const CLOSE: &str = "</system-reminder>";
	let mut out = String::with_capacity(text.len());
	let mut rest = text;
	while let Some(i) = rest.find(OPEN) {
		out.push_str(&rest[..i]);
		rest = rest[i..]
			.find(CLOSE)
			.map_or_default(|j| &rest[i + j + CLOSE.len()..]);
	}
	out.push_str(rest);
	out.truncate(out.trim_end().len());
	out
}

/// Notebook cells (Claude's `NotebookCellSource`s): code cells as `code` in
/// their language (titled `cell <id>`), Markdown cells as `md`.
fn notebook_cells(cells: &[Value]) -> Vec<Node<Msg>> {
	cells
		.iter()
		.enumerate()
		.filter_map(|(i, cell)| {
			let source = match cell.get("source")? {
				Value::String(s) => s.clone(),
				Value::Array(parts) => parts.iter().filter_map(Value::as_str).collect(),
				_ => return None,
			};
			let kind = cell
				.get("cellType")
				.or_else(|| cell.get("cell_type"))
				.and_then(Value::as_str);
			let key = format!("cell{i}");
			if kind == Some("markdown") {
				return Some(ui::md(source).key(key).into());
			}
			let lang = cell
				.get("language")
				.and_then(Value::as_str)
				.unwrap_or("python")
				.to_owned();
			let mut code = ui::code(source.trim_end()).key(key).lang(lang);
			if let Some(id) = cell
				.get("cell_id")
				.or_else(|| cell.get("id"))
				.and_then(Value::as_str)
			{
				code = code.title(stencil_i18n::tr!("view_tools_files.cell", id = id));
			}
			Some(code.into())
		})
		.collect()
}

/// omp's read of a URL (`fetch.ts`, Claude `WebFetch`): `Read` · `domain
/// /path` (linked, `from <domain>` after a redirect), inline until it
/// settles; then a card of the first 12 lines (dim) over a stats line.
fn read_url(tool: &Tool, url: &str) -> Card {
	let response = tool_response(tool);
	let fetched = response
		.and_then(|r| r.get("url")?.as_str())
		.filter(|u| !u.is_empty())
		.unwrap_or(url);
	let mut card = Card::new(stencil_i18n::tr!("view_tools_files.read").into_owned(), "text");
	card.target = Some(url_label(fetched));
	card.href = Some(fetched.to_owned());
	if fetched != url {
		card.meta.push(format!("from {}", url_domain(url)).into());
	}
	card.inline = !matches!(tool.status, ToolStatus::Done | ToolStatus::Error);
	if tool.status != ToolStatus::Done {
		return card;
	}
	let text = response
		.and_then(|r| r.get("result")?.as_str())
		.map(str::to_owned)
		.or_else(|| output_text(tool))
		.map_or_default(|t| strip_reminders(&t));
	let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
	let shown = &lines[..lines.len().min(URL_LINES)];
	if shown.is_empty() {
		card
			.body
			.push(note_text(stencil_i18n::tr!("view_tools_files.no_content")));
	} else {
		let shown = shown
			.iter()
			.map(|l| l.trim_end())
			.collect::<Vec<_>>()
			.join("\n");
		card.body.push(
			ui::text(Span::new(shown).style("dim"))
				.key("content")
				.wrap("word")
				.into(),
		);
	}
	let mut stats = Vec::new();
	if let Some(code) = response.and_then(|r| r.get("code")?.as_u64()) {
		let reason = response
			.and_then(|r| r.get("codeText")?.as_str())
			.unwrap_or("");
		stats.push(format!("{code} {reason}").trim_end().to_owned());
	}
	stats.push(stencil_i18n::tr!("counts.lines", count = lines.len()));
	stats.push(format!("{} chars", text.trim().chars().count()));
	if lines.len() > shown.len() {
		stats.push(stencil_i18n::tr!("view_tools_files.hidden", count = lines.len() - shown.len()));
	}
	card.body.extend(stats_text(&stats));
	card
}

/// omp's URL label: `domain /path` (the host without `www.`).
fn url_label(url: &str) -> String {
	let rest = url.split_once("://").map_or(url, |(_, r)| r);
	let path = rest.find(['/', '?', '#']).map_or_default(|i| &rest[i..]);
	let domain = url_domain(url);
	if path.is_empty() {
		domain.to_owned()
	} else {
		format!("{domain} {path}")
	}
}

/// omp's `getDomain`: the URL's host without `www.`.
fn url_domain(url: &str) -> &str {
	let rest = url.split_once("://").map_or(url, |(_, r)| r);
	let host = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
	host.strip_prefix("www.").unwrap_or(host)
}

// ---------------------------------------------------------------------------
// edit
// ---------------------------------------------------------------------------

/// What an edit does to one file (omp's `getOperationTitle`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
	/// Changes it.
	Edit,
	/// Creates it.
	Create,
	/// Deletes it.
	Delete,
}

impl Op {
	/// The head verb.
	fn title(self) -> String {
		match self {
			Self::Edit => stencil_i18n::tr!("view_tools_files.edit").into_owned(),
			Self::Create => stencil_i18n::tr!("view_tools_files.create").into_owned(),
			Self::Delete => stencil_i18n::tr!("view_tools_files.delete").into_owned(),
		}
	}
}

/// One file's change.
struct Change {
	/// The file.
	path:  PathBuf,
	/// What happens to it.
	op:    Op,
	/// Its hunks (no line numbers when only a snippet is known).
	hunks: Vec<Hunk>,
}

impl Change {
	/// The first changed line of the new file, when the hunks know where
	/// they sit.
	fn line(&self) -> Option<u64> {
		let hunk = self.hunks.first()?;
		let mut n = hunk.new_start?;
		for line in &hunk.lines {
			match line.as_bytes().first() {
				Some(b'+' | b'-') => return Some(n),
				_ => n += 1,
			}
		}
		None
	}

	/// The `diff` node (omp's `nativeDiff`: hunks and the file's grammar; the
	/// head or section names the file). A created or deleted file goes out as
	/// a unified patch whose `/dev/null` header says so in every language:
	/// the work review badges it from that, not from the translated title.
	fn diff(&self, key: &str, cx: &Cx<'_>) -> Node<Msg> {
		let diff = ui::diff().key(key);
		let mut diff = match self.op {
			Op::Edit => diff.hunks(self.hunks.clone()),
			Op::Create => diff
				.text(self.patch(format!("--- /dev/null\n+++ b/{}", display_path(&self.path, cx.cwd)))),
			Op::Delete => diff
				.text(self.patch(format!("--- a/{}\n+++ /dev/null", display_path(&self.path, cx.cwd)))),
		};
		if let Some(lang) = lang_of(&self.path) {
			diff = diff.lang(lang);
		}
		diff.into()
	}

	/// The hunks as a unified patch under `header`, each `@@` head counted
	/// from its lines.
	fn patch(&self, header: String) -> String {
		let mut out = header;
		for hunk in &self.hunks {
			let side = |other: u8| {
				hunk
					.lines
					.iter()
					.filter(|l| l.as_bytes().first() != Some(&other))
					.count()
			};
			let _ = write!(
				out,
				"\n@@ -{},{} +{},{} @@",
				hunk.old_start.unwrap_or(1),
				side(b'+'),
				hunk.new_start.unwrap_or(1),
				side(b'-')
			);
			for line in &hunk.lines {
				out.push('\n');
				out.push_str(line);
			}
		}
		out
	}
}

/// The files an edit changes, by what is best known: Claude's
/// `toolResponse.structuredPatch` (real line numbers), else the ACP diffs
/// grouped by path (Codex's `_meta.kind` add/delete/update, one block per
/// hunk; a null `oldText` creates), else the input (Claude's `old_string` →
/// `new_string` and `MultiEdit`'s `edits`, Antigravity's `Target` →
/// `Replacement` and `Edits`).
fn changes(tool: &Tool) -> Vec<Change> {
	if let Some(response) = tool_response(tool)
		&& let Some(path) = response.get("filePath").and_then(Value::as_str)
		&& let Some(patch) = response.get("structuredPatch").and_then(Value::as_array)
	{
		let mut hunks: Vec<Hunk> = patch.iter().filter_map(structured_hunk).collect();
		if hunks.is_empty()
			&& let Some(original) = response.get("originalFile").and_then(Value::as_str)
			&& let Some(content) = response.get("content").and_then(Value::as_str)
		{
			hunks = diff_hunks(Some(original), content);
		}
		if !hunks.is_empty() {
			let op = if response.get("type").and_then(Value::as_str) == Some("create") {
				Op::Create
			} else {
				Op::Edit
			};
			return vec![Change { path: PathBuf::from(path), op, hunks }];
		}
	}
	let mut out: Vec<Change> = Vec::new();
	for c in &tool.content {
		let acp::ToolCallContent::Diff(d) = c else {
			continue;
		};
		let kind = d
			.meta
			.as_ref()
			.and_then(|m| m.get("kind"))
			.and_then(Value::as_str);
		let op = match kind {
			Some("add") => Op::Create,
			Some("delete") => Op::Delete,
			Some(_) => Op::Edit,
			None if d.old_text.is_none() => Op::Create,
			None => Op::Edit,
		};
		let mut hunks = diff_hunks(d.old_text.as_deref(), &d.new_text);
		if op == Op::Edit {
			unplace(&mut hunks);
		}
		match out.iter_mut().find(|f| f.path == d.path) {
			Some(file) => file.hunks.extend(hunks),
			None => out.push(Change { path: d.path.clone(), op, hunks }),
		}
	}
	if out.is_empty()
		&& let Some(path) = path_input(tool)
	{
		let pair = |v: &Value| {
			let old = v.get("old_string").or_else(|| v.get("Target"))?.as_str()?;
			let new = v
				.get("new_string")
				.or_else(|| v.get("Replacement"))?
				.as_str()?;
			Some(diff_hunks(Some(old), new))
		};
		let edits = input_value(tool, "edits").or_else(|| input_value(tool, "Edits"));
		let mut hunks: Vec<Hunk> = match edits.and_then(Value::as_array) {
			Some(edits) => edits.iter().filter_map(pair).flatten().collect(),
			None => tool.raw_input.as_ref().and_then(pair).unwrap_or_default(),
		};
		if !hunks.is_empty() {
			unplace(&mut hunks);
			out.push(Change { path: PathBuf::from(path), op: Op::Edit, hunks });
		}
	}
	out
}

/// Drops the line numbers of hunks diffed from snippets (they'd count from
/// the snippet, not the file).
fn unplace(hunks: &mut [Hunk]) {
	for h in hunks {
		h.old_start = None;
		h.new_start = None;
	}
}

/// One hunk of Claude's `structuredPatch` (`{oldStart, newStart, lines}`).
fn structured_hunk(v: &Value) -> Option<Hunk> {
	let lines: Vec<String> = v
		.get("lines")?
		.as_array()?
		.iter()
		.filter_map(Value::as_str)
		.filter(|l| !l.starts_with('\\'))
		.map(str::to_owned)
		.collect();
	(!lines.is_empty()).then(|| Hunk {
		old_start: v.get("oldStart").and_then(Value::as_u64),
		new_start: v.get("newStart").and_then(Value::as_u64),
		lines,
	})
}

/// omp's edit (`edit.ts`): one file → `Edit` / `Create` / `Delete` ·
/// `path:line` (link) · `+a −r` · its `diff`; several → `Edit` · [`file_names`]
/// · the total, one `section` per file (role `omp.tool.edit.file`, headed by
/// its path and stat). A failure shows only its error.
pub(super) fn edit(tool: &Tool, cx: &Cx<'_>) -> Card {
	let changes = changes(tool);
	let failed = tool.status == ToolStatus::Error;
	let mut card = match changes.as_slice() {
		[] => {
			let title = if tool.kind == acp::ToolKind::Delete {
				stencil_i18n::tr!("view_tools_files.delete").into_owned()
			} else {
				stencil_i18n::tr!("view_tools_files.edit").into_owned()
			};
			let mut card = Card::new(title, "path");
			if let Some(path) = path_of(tool) {
				let line = location_line(tool, &path, cx.cwd);
				let mut target = display_path(&path, cx.cwd);
				if let Some(line) = line {
					let _ = write!(target, ":{line}");
				}
				card.target = Some(target);
				card.href = Some(line_href(file_href(&path, cx.cwd), line));
			}
			if tool.status == ToolStatus::Done
				&& let Some(text) = texts(tool).map(unfence).find(|t| !t.trim().is_empty())
			{
				card.body.push(note_text(text));
			}
			card
		},
		[one] => {
			let mut card = Card::new(one.op.title(), "path");
			let mut target = display_path(&one.path, cx.cwd);
			let line = one
				.line()
				.or_else(|| location_line(tool, &one.path, cx.cwd).map(u64::from));
			if let Some(line) = line {
				let _ = write!(target, ":{line}");
			}
			card.target = Some(target);
			// The link stays the bare file: Clawdi reads an edit's path
			// (next to its `+a −r`) from it.
			card.href = Some(file_href(&one.path, cx.cwd));
			push_stats(&mut card, &changes);
			card.body.push(one.diff("diff", cx));
			card
		},
		many => {
			let mut card = Card::new(stencil_i18n::tr!("view_tools_files.edit").into_owned(), "text");
			let paths: Vec<String> = many.iter().map(|c| display_path(&c.path, cx.cwd)).collect();
			card.target = Some(file_names(paths.iter().map(String::as_str)));
			// omp has no link here; the first file's keeps Clawdi's edit
			// detection on a path.
			card.href = Some(file_href(&many[0].path, cx.cwd));
			push_stats(&mut card, &changes);
			for change in many {
				card.body.push(file_section(change, cx));
			}
			card
		},
	};
	if failed {
		card.meta.clear();
		card.body.clear();
	}
	card
}

/// File names a multi-file head lists before `N more files`.
const LISTED_FILES: usize = 3;

/// Several files as the head target of a multi-file edit or read group
/// (omp's `fileNames`): each file's name, led by as many parent directories
/// as set it apart from the others' (`touch/mod.rs, vfs/mod.rs`); past four
/// files, the first three and `N more files`.
fn file_names<'a>(paths: impl IntoIterator<Item = &'a str>) -> String {
	let mut files: Vec<Vec<&str>> = Vec::new();
	let mut seen: Vec<&str> = Vec::new();
	for path in paths {
		if seen.contains(&path) {
			continue;
		}
		seen.push(path);
		let parts: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
		files.push(if parts.is_empty() { vec![path] } else { parts });
	}
	let mut depth = vec![1; files.len()];
	let label = |depth: &[usize], i: usize| &files[i][files[i].len() - depth[i]..];
	loop {
		let mut grow = vec![false; files.len()];
		for i in 0..files.len() {
			for j in i + 1..files.len() {
				if label(&depth, i) == label(&depth, j) {
					grow[i] = true;
					grow[j] = true;
				}
			}
		}
		let mut grew = false;
		for (i, d) in depth.iter_mut().enumerate() {
			if grow[i] && *d < files[i].len() {
				*d += 1;
				grew = true;
			}
		}
		if !grew {
			break;
		}
	}
	let mut names: Vec<String> = Vec::new();
	for i in 0..files.len() {
		let name = label(&depth, i).join("/");
		if !names.contains(&name) {
			names.push(name);
		}
	}
	if names.len() > LISTED_FILES + 1 {
		let more = stencil_i18n::tr!("counts.more_files", count = names.len() - LISTED_FILES);
		names.truncate(LISTED_FILES);
		names.push(more);
	}
	names.join(", ")
}

/// Pushes the `+a −r` total of `changes` (a plain string: Clawdi reads it).
fn push_stats(card: &mut Card, changes: &[Change]) {
	let (added, removed) = changes
		.iter()
		.map(|c| hunk_stats(&c.hunks))
		.fold((0, 0), |(a, r), (x, y)| (a + x, r + y));
	if added + removed > 0 {
		card.meta.push(diff_meta(added, removed).into());
	}
}

/// omp's `fileDiffSection`: a borderless `section` (role
/// `omp.tool.edit.file`, keyed by path) headed `path +a −r` over the file's
/// diff.
fn file_section(change: &Change, cx: &Cx<'_>) -> Node<Msg> {
	let path = display_path(&change.path, cx.cwd);
	let (added, removed) = hunk_stats(&change.hunks);
	let mut head = vec![Span::new(path.as_str()).style("path")];
	if added > 0 {
		head.push(Span::new(format!(" +{added}")).style("ins"));
	}
	if removed > 0 {
		head.push(Span::new(format!(" −{removed}")).style("del"));
	}
	ui::section()
		.key(path)
		.role("omp.tool.edit.file")
		.head(head)
		.child(change.diff("diff", cx))
		.into()
}

// ---------------------------------------------------------------------------
// write
// ---------------------------------------------------------------------------

/// omp's write (`write.ts`): `Write` · path (link) · `N lines` · the new
/// source as numbered `code` (key `source`), led by the drawing for figure
/// formats (svg, mermaid, 3D); collapsed to 8 lines (26 with a figure).
/// Claude's overwrite (`toolResponse.type: update`) shows as an edit's diff
/// with its `+a −r`.
pub(super) fn write(tool: &Tool, cx: &Cx<'_>) -> Card {
	let failed = tool.status == ToolStatus::Error;
	let response = tool_response(tool);
	if response.and_then(|r| r.get("type")).and_then(Value::as_str) == Some("update")
		&& let [change] = changes(tool).as_slice()
	{
		let mut card = Card::new(stencil_i18n::tr!("view_tools_files.write").into_owned(), "path");
		card.target = Some(display_path(&change.path, cx.cwd));
		card.href = Some(file_href(&change.path, cx.cwd));
		if !failed {
			push_stats(&mut card, std::slice::from_ref(change));
			card.body.push(change.diff("diff", cx));
		}
		return card;
	}
	let (path, content) = write_source(tool);
	let mut card = Card::new(stencil_i18n::tr!("view_tools_files.write").into_owned(), "path");
	if let Some(path) = &path {
		card.target = Some(display_path(path, cx.cwd));
		card.href = Some(file_href(path, cx.cwd));
	}
	let Some(content) = content else {
		return card;
	};
	let content = content.replace('\r', "");
	let lines = content.lines().count();
	if lines > 0 {
		card
			.meta
			.push(stencil_i18n::tr!("counts.lines", count = lines).into());
	}
	if failed || content.is_empty() {
		return card;
	}
	let settled = tool.status.settled();
	let figure = path
		.as_deref()
		.and_then(figure_lang)
		.filter(|_| !content.trim().is_empty());
	if let Some(lang) = figure
		&& (lang != "mermaid" || settled)
	{
		card.body.push(
			ui::md(fenced(lang, &content, !settled))
				.key("figure")
				.role("omp.tool.write.figure")
				.stream(!settled)
				.into(),
		);
	}
	let mut source = ui::code(content.strip_suffix('\n').unwrap_or(&content))
		.key("source")
		.numbers(true);
	if let Some(lang) = path.as_deref().and_then(lang_of) {
		source = source.lang(lang);
	}
	card.body.push(source.into());
	card.preview = Some(Clamp::Lines(if figure.is_some() {
		FIGURE_CLAMP
	} else {
		WRITE_CLAMP
	}));
	card
}

/// The file a write creates and its content: the input (Claude's
/// `file_path`, `content`; Antigravity's `Path`, `Content`), else Claude's
/// `toolResponse`, else the first new-file diff (Codex's add).
fn write_source(tool: &Tool) -> (Option<PathBuf>, Option<String>) {
	let diff = tool.content.iter().find_map(|c| match c {
		acp::ToolCallContent::Diff(d) => Some(d),
		_ => None,
	});
	let response = tool_response(tool);
	let path = path_input(tool)
		.or_else(|| response.and_then(|r| r.get("filePath")?.as_str()))
		.map(PathBuf::from)
		.or_else(|| diff.map(|d| d.path.clone()))
		.or_else(|| path_of(tool));
	let content = input_value(tool, "content")
		.or_else(|| input_value(tool, "Content"))
		.and_then(Value::as_str)
		.or_else(|| response.and_then(|r| r.get("content")?.as_str()))
		.or_else(|| diff.map(|d| d.new_text.as_str()))
		.map(str::to_owned);
	(path, content)
}

/// The fence a written file draws as (omp's `FIGURE_FENCES`).
fn figure_lang(path: &Path) -> Option<&'static str> {
	use FileType as F;
	let kind = F::from_path(path)?;
	match kind {
		F::Mermaid => Some("mermaid"),
		F::Svg | F::Obj | F::Ply | F::Vrml | F::X3dv | F::Stl | F::Gltf | F::Usda | F::Usd => {
			kind.extension()
		},
		_ => None,
	}
}

/// omp's `fencedCode`: `source` in a fence longer than any backtick run in
/// it; left open while it streams.
fn fenced(lang: &str, source: &str, open: bool) -> String {
	let mut longest = 2;
	let mut run = 0;
	for c in source.chars() {
		run = if c == '`' { run + 1 } else { 0 };
		longest = longest.max(run);
	}
	let fence = "`".repeat(longest + 1);
	if open {
		format!("{fence}{lang}\n{source}")
	} else {
		format!("{fence}{lang}\n{}\n{fence}", source.trim_end())
	}
}

// ---------------------------------------------------------------------------
// notebook
// ---------------------------------------------------------------------------

/// A notebook cell edit (omp has no notebook tool; drawn as an edit of the
/// cell): `Edit` (replace) / `Create` (insert) / `Delete` · `path #cell`
/// (link) · `N lines` · the cell's new source as numbered `code` in its
/// language. `NotebookRead` is a read whose body is the cells.
pub(super) fn notebook(tool: &Tool, cx: &Cx<'_>) -> Card {
	let cell = input(tool, "cell_id");
	if tool.given.as_deref() == Some("NotebookRead") {
		let mut card = read(tool, cx);
		if let (Some(target), Some(cell)) = (&mut card.target, cell) {
			let _ = write!(target, " #{cell}");
		}
		return card;
	}
	let mode = input(tool, "edit_mode").unwrap_or("replace");
	let op = match mode {
		"insert" => Op::Create,
		"delete" => Op::Delete,
		_ => Op::Edit,
	};
	let mut card = Card::new(op.title(), "path");
	if let Some(path) = path_of(tool) {
		let mut target = display_path(&path, cx.cwd);
		if let Some(cell) = cell {
			let _ = write!(target, " #{cell}");
		}
		card.target = Some(target);
		card.href = Some(file_href(&path, cx.cwd));
	}
	let source = input(tool, "new_source").unwrap_or("");
	if op == Op::Delete || source.is_empty() || tool.status == ToolStatus::Error {
		return card;
	}
	let response = tool_response(tool);
	let lang = if input(tool, "cell_type") == Some("markdown") {
		"markdown"
	} else {
		response
			.and_then(|r| r.get("language")?.as_str())
			.unwrap_or("python")
	};
	card
		.meta
		.push(stencil_i18n::tr!("counts.lines", count = source.lines().count()).into());
	card.body.push(
		ui::code(source.trim_end_matches('\n'))
			.key("source")
			.lang(lang)
			.numbers(true)
			.into(),
	);
	card
}

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};

	use super::super::testkit::{all, apply, child_roles, end, live, render, tool};

	/// One renderer case: the fixture's updates, the node to check and what
	/// it must show.
	struct Case {
		name:    &'static str,
		updates: Vec<Value>,
		key:     &'static str,
		check:   fn(&tern_sdk::ui::Node<crate::msg::Msg>),
	}

	fn p<'a>(n: &'a tern_sdk::ui::Node<crate::msg::Msg>, key: &str) -> &'a Value {
		n.props().get(key).unwrap_or(&Value::Null)
	}

	fn cases() -> Vec<Case> {
		vec![
			Case {
				name:    "claude read (8.2)",
				key:     "toolu_02R",
				updates: vec![
					json!({"_meta":{"claudeCode":{"toolName":"Read"}},"toolCallId":"toolu_02R","sessionUpdate":"tool_call","name":"Read",
						"rawInput":{"file_path":"/work/app/src/index.ts","offset":1,"limit":2},"status":"pending",
						"title":"Read src/index.ts (1 - 2)","kind":"read","content":[],
						"locations":[{"path":"/work/app/src/index.ts","line":1}]}),
					json!({"_meta":{"claudeCode":{"toolName":"Read"}},"toolCallId":"toolu_02R","sessionUpdate":"tool_call_update","status":"completed",
						"rawOutput":"     1\tconst x = 1;\n     2\texport default x;\n\n<system-reminder>…</system-reminder>",
						"content":[{"type":"content","content":{"type":"text","text":"```\n1\tconst x = 1;\n2\texport default x;\n```"}}]}),
					json!({"_meta":{"claudeCode":{"toolName":"Read","toolResponse":{"type":"text","file":{"filePath":"/work/app/src/index.ts","content":"const x = 1;\nexport default x;\n","numLines":2,"startLine":1,"totalLines":2}}}},
						"toolCallId":"toolu_02R","sessionUpdate":"tool_call_update"}),
				],
				check:   |n| {
					assert_eq!(p(n, "role"), "omp.tool.read");
					assert_eq!(p(n, "title"), "Read");
					assert_eq!(p(n, "target"), "src/index.ts:1-2");
					assert_eq!(p(n, "targetKind"), "path");
					assert_eq!(p(n, "href"), "file:///work/app/src/index.ts");
					assert_eq!(p(n, "frame"), "inline");
					assert_eq!(p(n, "preview"), "none");
					assert_eq!(p(n, "status"), "done");
					let code = all(n, "code");
					assert_eq!(code.len(), 1);
					assert_eq!(p(code[0], "start"), 1);
					assert_eq!(p(code[0], "numbers"), true);
					assert_eq!(p(code[0], "lang"), "typescript");
					assert_eq!(p(code[0], "text"), "const x = 1;\nexport default x;");
				},
			},
			Case {
				name:    "claude edit (8.3)",
				key:     "toolu_03E",
				updates: vec![
					json!({"_meta":{"claudeCode":{"toolName":"Edit"}},"toolCallId":"toolu_03E","sessionUpdate":"tool_call","name":"Edit",
						"rawInput":{"file_path":"/work/app/src/a.ts","old_string":"const a = 1;","new_string":"const a = 2;"},
						"status":"pending","title":"Edit src/a.ts","kind":"edit",
						"content":[{"type":"diff","path":"/work/app/src/a.ts","oldText":"const a = 1;","newText":"const a = 2;"}],
						"locations":[{"path":"/work/app/src/a.ts"}]}),
					json!({"_meta":{"claudeCode":{"toolName":"Edit"}},"toolCallId":"toolu_03E","sessionUpdate":"tool_call_update","status":"completed",
						"rawOutput":"The file /work/app/src/a.ts has been updated successfully."}),
					json!({"_meta":{"claudeCode":{"toolName":"Edit","toolResponse":{"filePath":"/work/app/src/a.ts","oldString":"const a = 1;","newString":"const a = 2;","originalFile":"import x from \"x\";\nconst a = 1;\nexport { a };\n","structuredPatch":[{"oldStart":1,"oldLines":3,"newStart":1,"newLines":3,"lines":[" import x from \"x\";","-const a = 1;","+const a = 2;"," export { a };"]}],"userModified":false,"replaceAll":false}}},
						"toolCallId":"toolu_03E","sessionUpdate":"tool_call_update",
						"content":[{"type":"diff","path":"/work/app/src/a.ts","oldText":"import x from \"x\";\nconst a = 1;\nexport { a };","newText":"import x from \"x\";\nconst a = 2;\nexport { a };"}],
						"locations":[{"path":"/work/app/src/a.ts","line":1}]}),
				],
				check:   |n| {
					assert_eq!(p(n, "role"), "omp.tool.edit");
					assert_eq!(p(n, "title"), "Edit");
					assert_eq!(p(n, "target"), "src/a.ts:2");
					assert_eq!(p(n, "href"), "file:///work/app/src/a.ts");
					assert_eq!(p(n, "meta"), &json!(["+1 −1"]));
					assert_eq!(p(n, "frame"), "card");
					assert_eq!(p(n, "collapsed"), true);
					let diff = all(n, "diff");
					assert_eq!(diff.len(), 1);
					assert_eq!(p(diff[0], "lang"), "typescript");
					let hunks = p(diff[0], "hunks").as_array().expect("hunks");
					assert_eq!(hunks.len(), 1);
					assert_eq!(hunks[0]["oldStart"], 1);
					assert_eq!(hunks[0]["newStart"], 1);
					assert_eq!(hunks[0]["lines"][1], "-const a = 1;");
				},
			},
			Case {
				name:    "claude write (8.4)",
				key:     "toolu_04W",
				updates: vec![
					json!({"_meta":{"claudeCode":{"toolName":"Write"}},"toolCallId":"toolu_04W","sessionUpdate":"tool_call","name":"Write",
						"rawInput":{},"status":"pending","title":"Preparing file…","kind":"edit","content":[],"locations":[]}),
					json!({"_meta":{"claudeCode":{"toolName":"Write"}},"toolCallId":"toolu_04W","sessionUpdate":"tool_call_update",
						"rawInput":{"file_path":"/work/app/src/new.ts","content":"export const x = 1;\n"},
						"title":"Write src/new.ts","kind":"edit",
						"content":[{"type":"diff","path":"/work/app/src/new.ts","oldText":null,"newText":"export const x = 1;\n"}],
						"locations":[{"path":"/work/app/src/new.ts"}]}),
					json!({"_meta":{"claudeCode":{"toolName":"Write"}},"toolCallId":"toolu_04W","sessionUpdate":"tool_call_update","status":"completed",
						"rawOutput":"File created successfully at: /work/app/src/new.ts"}),
					json!({"_meta":{"claudeCode":{"toolName":"Write","toolResponse":{"type":"create","filePath":"/work/app/src/new.ts","content":"export const x = 1;\n","structuredPatch":[],"originalFile":null}}},
						"toolCallId":"toolu_04W","sessionUpdate":"tool_call_update"}),
				],
				check:   |n| {
					assert_eq!(p(n, "role"), "omp.tool.write");
					assert_eq!(p(n, "title"), "Write");
					assert_eq!(p(n, "target"), "src/new.ts");
					assert_eq!(p(n, "href"), "file:///work/app/src/new.ts");
					assert_eq!(p(n, "meta"), &json!(["1 line"]));
					assert_eq!(p(n, "preview"), &json!({"lines": 8}));
					let code = all(n, "code");
					assert_eq!(code.len(), 1);
					assert_eq!(p(code[0], "key"), "source");
					assert_eq!(p(code[0], "numbers"), true);
					assert_eq!(p(code[0], "lang"), "typescript");
				},
			},
			Case {
				name:    "claude write of an svg (figure)",
				key:     "toolu_04F",
				updates: vec![
					json!({"_meta":{"claudeCode":{"toolName":"Write"}},"toolCallId":"toolu_04F","sessionUpdate":"tool_call","name":"Write",
						"rawInput":{"file_path":"/work/app/logo.svg","content":"<svg/>\n"},"status":"pending","title":"Write logo.svg","kind":"edit",
						"content":[{"type":"diff","path":"/work/app/logo.svg","oldText":null,"newText":"<svg/>\n"}],"locations":[{"path":"/work/app/logo.svg"}]}),
					json!({"_meta":{"claudeCode":{"toolName":"Write"}},"toolCallId":"toolu_04F","sessionUpdate":"tool_call_update","status":"completed"}),
				],
				check:   |n| {
					assert_eq!(p(n, "preview"), &json!({"lines": 26}));
					assert_eq!(child_roles(n), ["omp.tool.write.figure", ""]);
				},
			},
			Case {
				name:    "claude webfetch (8.7)",
				key:     "toolu_07F",
				updates: vec![
					json!({"_meta":{"claudeCode":{"toolName":"WebFetch"}},"toolCallId":"toolu_07F","sessionUpdate":"tool_call","name":"WebFetch",
						"rawInput":{"url":"https://example.com/docs","prompt":"Summarize the install steps"},
						"status":"pending","title":"Fetch https://example.com/docs","kind":"fetch",
						"content":[{"type":"content","content":{"type":"text","text":"Summarize the install steps"}}]}),
					json!({"_meta":{"claudeCode":{"toolName":"WebFetch"}},"toolCallId":"toolu_07F","sessionUpdate":"tool_call_update","status":"completed",
						"rawOutput":"1. Run `npm i`. 2. Set `API_KEY`.",
						"content":[{"type":"content","content":{"type":"text","text":"1. Run `npm i`. 2. Set `API_KEY`."}}]}),
				],
				check:   |n| {
					assert_eq!(p(n, "role"), "omp.tool.read");
					assert_eq!(p(n, "title"), "Read");
					assert_eq!(p(n, "target"), "example.com /docs");
					assert_eq!(p(n, "targetKind"), "text");
					assert_eq!(p(n, "href"), "https://example.com/docs");
					assert_eq!(p(n, "frame"), "card");
					assert_eq!(child_roles(n), ["", "omp.tool.stats"]);
				},
			},
			Case {
				name:    "claude notebook edit (8.16)",
				key:     "toolu_16N",
				updates: vec![
					json!({"_meta":{"claudeCode":{"toolName":"NotebookEdit"}},"toolCallId":"toolu_16N","sessionUpdate":"tool_call","name":"NotebookEdit",
						"rawInput":{"notebook_path":"/work/app/n.ipynb","cell_id":"abc","new_source":"print(1)","edit_mode":"replace"},
						"status":"pending","title":"NotebookEdit","kind":"other","content":[]}),
					json!({"_meta":{"claudeCode":{"toolName":"NotebookEdit"}},"toolCallId":"toolu_16N","sessionUpdate":"tool_call_update","status":"completed",
						"rawOutput":"Updated cell abc with print(1)","content":[{"type":"content","content":{"type":"text","text":"Updated cell abc with print(1)"}}]}),
				],
				check:   |n| {
					assert_eq!(p(n, "role"), "omp.tool.notebook");
					assert_eq!(p(n, "title"), "Edit");
					assert_eq!(p(n, "target"), "n.ipynb #abc");
					assert_eq!(p(n, "href"), "file:///work/app/n.ipynb");
					assert_eq!(p(n, "meta"), &json!(["1 line"]));
					let code = all(n, "code");
					assert_eq!(code.len(), 1);
					assert_eq!(p(code[0], "lang"), "python");
				},
			},
			Case {
				name:    "codex read (13.2)",
				key:     "item_0002",
				updates: vec![
					json!({"sessionUpdate":"tool_call","toolCallId":"item_0002","kind":"read","title":"Read file 'src/lib.rs'","status":"in_progress","locations":[{"path":"src/lib.rs"}]}),
					json!({"sessionUpdate":"tool_call_update","toolCallId":"item_0002","name":"exec_command","status":"completed","content":[{"type":"content","content":{"type":"text","text":"pub fn main() {}\n"}}],"rawOutput":{"exit_code":0}}),
				],
				check:   |n| {
					assert_eq!(p(n, "role"), "omp.tool.read");
					assert_eq!(p(n, "target"), "src/lib.rs");
					assert_eq!(p(n, "href"), "file:///work/app/src/lib.rs");
					let code = all(n, "code");
					assert_eq!(code.len(), 1);
					assert_eq!(p(code[0], "start"), 1);
					assert_eq!(p(code[0], "lang"), "rust");
					assert_eq!(p(code[0], "text"), "pub fn main() {}");
				},
			},
			Case {
				name:    "codex file change (13.4)",
				key:     "item_0003",
				updates: vec![
					json!({"sessionUpdate":"tool_call","toolCallId":"item_0003","title":"Editing files","kind":"edit","status":"in_progress","content":[{"type":"diff","oldText":"fn a() {}\n","newText":"fn a() { 1 }\n","path":"/work/repo/src/a.rs","_meta":{"kind":"update"}}]}),
					json!({"sessionUpdate":"tool_call_update","toolCallId":"item_0003","status":"completed"}),
				],
				check:   |n| {
					assert_eq!(p(n, "role"), "omp.tool.edit");
					assert_eq!(p(n, "title"), "Edit");
					assert_eq!(p(n, "target"), "/work/repo/src/a.rs");
					assert_eq!(p(n, "href"), "file:///work/repo/src/a.rs");
					assert_eq!(p(n, "meta"), &json!(["+1 −1"]));
					let diff = all(n, "diff");
					assert_eq!(diff.len(), 1);
					assert_eq!(p(diff[0], "lang"), "rust");
				},
			},
			Case {
				name:    "codex file change, several files",
				key:     "item_0009",
				updates: vec![
					json!({"sessionUpdate":"tool_call","toolCallId":"item_0009","title":"Editing files","kind":"edit","status":"in_progress","content":[
						{"type":"diff","oldText":"fn a() {}\n","newText":"fn a() { 1 }\n","path":"/work/app/src/a.rs","_meta":{"kind":"update"}},
						{"type":"diff","oldText":"fn b() {}\n","newText":"fn b() { 2 }\n","path":"/work/app/src/a.rs","_meta":{"kind":"update"}},
						{"type":"diff","oldText":null,"newText":"x\ny\n","path":"/work/app/new.txt","_meta":{"kind":"add"}},
						{"type":"diff","oldText":"gone\n","newText":"","path":"/work/app/old.txt","_meta":{"kind":"delete"}}]}),
					json!({"sessionUpdate":"tool_call_update","toolCallId":"item_0009","status":"completed"}),
				],
				check:   |n| {
					assert_eq!(p(n, "title"), "Edit");
					assert_eq!(p(n, "target"), "a.rs, new.txt, old.txt");
					assert_eq!(p(n, "targetKind"), "text");
					assert_eq!(p(n, "meta"), &json!(["+4 −3"]));
					assert_eq!(child_roles(n), ["omp.tool.edit.file"; 3]);
					let sections = all(n, "section");
					assert_eq!(p(sections[0], "key"), "src/a.rs");
					assert_eq!(
						p(&sections[0].child_nodes()[0], "hunks")
							.as_array()
							.map(Vec::len),
						Some(2)
					);
					let text = |i: usize| p(&sections[i].child_nodes()[0], "text").as_str().unwrap();
					assert!(text(1).starts_with("--- /dev/null\n+++ b/new.txt\n@@ "), "{}", text(1));
					assert!(text(1).ends_with(" +1,2 @@\n+x\n+y"), "{}", text(1));
					assert!(
						text(2).starts_with("--- a/old.txt\n+++ /dev/null\n@@ -1,1 "),
						"{}",
						text(2)
					);
				},
			},
			Case {
				name:    "codex add file → write",
				key:     "item_0010",
				updates: vec![
					json!({"sessionUpdate":"tool_call","toolCallId":"item_0010","title":"Editing files","kind":"edit","status":"in_progress","content":[{"type":"diff","oldText":null,"newText":"a\nb\n","path":"/work/app/notes.md","_meta":{"kind":"add"}}]}),
					json!({"sessionUpdate":"tool_call_update","toolCallId":"item_0010","status":"completed"}),
				],
				check:   |n| {
					assert_eq!(p(n, "role"), "omp.tool.write");
					assert_eq!(p(n, "target"), "notes.md");
					assert_eq!(p(n, "meta"), &json!(["2 lines"]));
					assert_eq!(all(n, "code").len(), 1);
				},
			},
			Case {
				name:    "codex image view (13.8)",
				key:     "item_0007",
				updates: vec![
					json!({"sessionUpdate":"tool_call","toolCallId":"item_0007","name":"view_image","kind":"read","title":"View Image /work/repo/shot.png","status":"completed","content":[{"type":"content","content":{"type":"resource_link","name":"/work/repo/shot.png","uri":"/work/repo/shot.png"}}],"locations":[{"path":"/work/repo/shot.png"}],"rawInput":{"path":"/work/repo/shot.png"}}),
				],
				check:   |n| {
					assert_eq!(p(n, "role"), "omp.tool.read");
					assert_eq!(p(n, "title"), "Read");
					assert_eq!(p(n, "target"), "/work/repo/shot.png");
					assert_eq!(p(n, "href"), "file:///work/repo/shot.png");
					assert_eq!(p(n, "frame"), "inline");
				},
			},
			Case {
				name:    "read group of two reads",
				key:     "toolu_A",
				updates: vec![
					json!({"_meta":{"claudeCode":{"toolName":"Read"}},"toolCallId":"toolu_A","sessionUpdate":"tool_call","name":"Read",
						"rawInput":{"file_path":"/work/app/src/a.ts"},"status":"pending","title":"Read src/a.ts","kind":"read","content":[],
						"locations":[{"path":"/work/app/src/a.ts","line":1}]}),
					json!({"_meta":{"claudeCode":{"toolName":"Read"}},"toolCallId":"toolu_B","sessionUpdate":"tool_call","name":"Read",
						"rawInput":{"file_path":"/work/app/src/b.rs","offset":10,"limit":5},"status":"pending","title":"Read src/b.rs (10 - 14)","kind":"read","content":[],
						"locations":[{"path":"/work/app/src/b.rs","line":10}]}),
					json!({"_meta":{"claudeCode":{"toolName":"Read","toolResponse":{"type":"text","file":{"filePath":"/work/app/src/a.ts","content":"1\n2\n3\n4\n5\n","numLines":5,"startLine":1,"totalLines":5}}}},
						"toolCallId":"toolu_A","sessionUpdate":"tool_call_update","status":"completed"}),
					json!({"_meta":{"claudeCode":{"toolName":"Read"}},"toolCallId":"toolu_B","sessionUpdate":"tool_call_update","status":"failed",
						"content":[{"type":"content","content":{"type":"text","text":"```\n<tool_use_error>File does not exist.</tool_use_error>\n```"}}]}),
				],
				check:   |n| {
					assert_eq!(p(n, "role"), "omp.tool.read");
					assert_eq!(p(n, "title"), "Read");
					assert_eq!(p(n, "target"), "a.ts, b.rs");
					assert_eq!(p(n, "targetKind"), "text");
					assert_eq!(p(n, "frame"), "inline");
					assert_eq!(p(n, "status"), "error");
					assert_eq!(p(n, "tone"), "error");
					assert_eq!(p(n, "collapsed"), &json!(false), "its rows always show");
					// omp's default: a row per read, no content.
					assert_eq!(child_roles(n), ["omp.tool.file", "omp.tool.file"]);
					assert!(all(n, "code").is_empty());
					let rows = all(n, "row");
					let texts = all(rows[1], "text");
					assert_eq!(p(texts[0], "spans")[2]["t"], ":10-14");
					assert_eq!(p(texts[1], "spans")[0]["t"], "— File does not exist.");
					assert_eq!(
						all(rows[1], "icon").first().map(|i| p(i, "name")),
						Some(&json!("x-circle"))
					);
				},
			},
			Case {
				name:    "antigravity read of a range: its `N: ` lines",
				key:     "call_RF",
				updates: vec![
					json!({"sessionUpdate":"tool_call","toolCallId":"call_RF","name":"read_file","status":"completed","kind":"read",
						"title":"File ../../app/src/main.rs","locations":[{"path":"/work/app/src/main.rs"}],
						"rawInput":{"EndLine":4,"Path":"/work/app/src/main.rs","StartLine":2},
						"rawOutput":"Showing lines 2-4 of 5\n2:     let a = 10;\n3: \n4:     let b = 20;",
						"content":[{"type":"content","content":{"type":"text","text":"Showing lines 2-4 of 5\n2:     let a = 10;\n3: \n4:     let b = 20;"}}]}),
				],
				check:   |n| {
					assert_eq!(p(n, "role"), "omp.tool.read");
					assert_eq!(p(n, "target"), "src/main.rs:2-4");
					let code = all(n, "code");
					assert_eq!(code.len(), 1);
					assert_eq!(p(code[0], "start"), 2);
					assert_eq!(p(code[0], "text"), "    let a = 10;\n\n    let b = 20;");
					assert!(
						all(n, "text")
							.iter()
							.all(|t| p(t, "role") != "omp.tool.notice")
					);
				},
			},
			Case {
				name:    "antigravity read of a range, agy 1.6.3: its lines without numbers",
				key:     "call_RR",
				updates: vec![
					json!({"sessionUpdate":"tool_call","toolCallId":"call_RR","name":"read_file","status":"completed","kind":"read",
						"title":"File src/main.rs","locations":[{"path":"/work/app/src/main.rs"}],
						"rawInput":{"EndLine":4,"Path":"/work/app/src/main.rs","StartLine":2},
						"rawOutput":"Showing lines 2-4 of 5\n    let a = 10;\n\n    let b = 20;",
						"content":[{"type":"content","content":{"type":"text","text":"Showing lines 2-4 of 5\n    let a = 10;\n\n    let b = 20;"}}]}),
				],
				check:   |n| {
					assert_eq!(p(n, "target"), "src/main.rs:2-4");
					let code = all(n, "code");
					assert_eq!(p(code[0], "start"), 2);
					assert_eq!(p(code[0], "text"), "    let a = 10;\n\n    let b = 20;");
					assert!(
						all(n, "text")
							.iter()
							.all(|t| p(t, "role") != "omp.tool.notice")
					);
				},
			},
			Case {
				name:    "antigravity read of a range past its size limit: a notice",
				key:     "call_RP",
				updates: vec![
					json!({"sessionUpdate":"tool_call","toolCallId":"call_RP","name":"read_file","status":"completed","kind":"read",
						"title":"File big.log","locations":[{"path":"/work/app/big.log"}],
						"rawInput":{"EndLine":800,"Path":"/work/app/big.log","StartLine":7},
						"rawOutput":"Partial read (lines 7-800 of 1036). Showing bytes 0-46080 of 46633 in this line range, truncated at the 46080-byte limit. To read the rest of this line range, call this tool again with the same StartLine and EndLine and ByteOffset=46080.\nseven\neig",
						"content":[{"type":"content","content":{"type":"text","text":"Partial read (lines 7-800 of 1036). Showing bytes 0-46080 of 46633 in this line range, truncated at the 46080-byte limit. To read the rest of this line range, call this tool again with the same StartLine and EndLine and ByteOffset=46080.\nseven\neig"}}]}),
				],
				check:   |n| {
					let code = all(n, "code");
					assert_eq!(
						(p(code[0], "start"), p(code[0], "text")),
						(&json!(7), &json!("seven\neig"))
					);
					let notices: Vec<&Value> = all(n, "text")
						.into_iter()
						.filter(|t| p(t, "role") == "omp.tool.notice")
						.map(|t| &p(t, "spans")[0]["t"])
						.collect();
					assert_eq!(notices, ["Partial read (lines 7-800 of 1036). Showing bytes 0-46080 \
					                      of 46633 in this line range, truncated at the 46080-byte \
					                      limit."]);
				},
			},
			Case {
				name:    "antigravity later part of a cut read: lines without numbers, a notice",
				key:     "call_RN",
				updates: vec![
					json!({"sessionUpdate":"tool_call","toolCallId":"call_RN","name":"read_file","status":"completed","kind":"read",
						"title":"File big.py","locations":[{"path":"/work/app/big.py"}],
						"rawInput":{"ByteOffset":46080,"EndLine":800,"Path":"/work/app/big.py","StartLine":7},
						"rawOutput":"Partial read (lines 7-800 of 1036). Showing bytes 46080-46633 of 46633 in this line range.\nht\nnine",
						"content":[{"type":"content","content":{"type":"text","text":"Partial read (lines 7-800 of 1036). Showing bytes 46080-46633 of 46633 in this line range.\nht\nnine"}}]}),
				],
				check:   |n| {
					let code = all(n, "code");
					assert_eq!(p(code[0], "text"), "ht\nnine");
					assert_eq!(p(code[0], "lang"), "python");
					assert!(code[0].props().get("numbers").is_none());
					let notices: Vec<&Value> = all(n, "text")
						.into_iter()
						.filter(|t| p(t, "role") == "omp.tool.notice")
						.map(|t| &p(t, "spans")[0]["t"])
						.collect();
					assert_eq!(notices, ["Partial read (lines 7-800 of 1036). Showing bytes \
					                      46080-46633 of 46633 in this line range."]);
				},
			},
			Case {
				name:    "antigravity read cut short unasked: a notice",
				key:     "call_RL",
				updates: vec![
					json!({"sessionUpdate":"tool_call","toolCallId":"call_RL","name":"read_file","status":"completed","kind":"read",
						"title":"File big.rs","locations":[{"path":"/work/app/big.rs"}],"rawInput":{"Path":"/work/app/big.rs"},
						"rawOutput":"Showing lines 1-2 of 900\n1: a\n2: b",
						"content":[{"type":"content","content":{"type":"text","text":"Showing lines 1-2 of 900\n1: a\n2: b"}}]}),
				],
				check:   |n| {
					assert_eq!(p(n, "target"), "big.rs");
					assert_eq!(p(all(n, "code")[0], "text"), "a\nb");
					assert!(
						all(n, "text")
							.iter()
							.any(|t| p(t, "role") == "omp.tool.notice")
					);
				},
			},
		]
	}

	#[test]
	fn antigravity_edits_show_their_input_before_the_diff() {
		let mut t = live();
		apply(&mut t, &[
			json!({"sessionUpdate":"tool_call","toolCallId":"call_EF","name":"edit_file","status":"in_progress","kind":"edit",
				"title":"File src/main.rs","locations":[{"path":"/work/app/src/main.rs"}],
				"rawInput":{"Edits":[{"Replacement":"    let b = 20;","Target":"    let b = 2;"},
					{"Replacement":"    println!(\"{}\", a * b);","Target":"    println!(\"{}\", a + b);"}],"Path":"/work/app/src/main.rs"}}),
			json!({"sessionUpdate":"tool_call","toolCallId":"call_WF","name":"write_file","status":"in_progress","kind":"edit",
				"title":"File notes.txt","locations":[{"path":"/work/app/notes.txt"}],
				"rawInput":{"Content":"First line.\nSecond line.\n","Overwrite":true,"Path":"/work/app/notes.txt"}}),
		]);
		let nodes = render(&t);
		let edit = tool(&nodes, "call_EF");
		assert_eq!(p(edit, "role"), "omp.tool.edit");
		assert_eq!(p(edit, "target"), "src/main.rs");
		assert_eq!(p(edit, "meta"), &json!(["+2 −2"]));
		assert_eq!(p(all(edit, "diff")[0], "hunks").as_array().map(Vec::len), Some(2));
		let write = tool(&nodes, "call_WF");
		assert_eq!(p(write, "role"), "omp.tool.write");
		assert_eq!(p(write, "target"), "notes.txt");
		assert_eq!(p(write, "meta"), &json!(["2 lines"]));
	}

	#[test]
	fn renders_file_tools() {
		for case in cases() {
			let mut t = live();
			apply(&mut t, &case.updates);
			end(&mut t);
			let nodes = render(&t);
			let n = tool(&nodes, case.key);
			eprintln!("case: {}", case.name);
			(case.check)(n);
		}
	}

	#[test]
	fn antigravity_reads_without_lines_say_so_in_a_note() {
		for said in [
			"File is empty",
			"Showing binary file of type image/png (MediaResolution=high)",
			"Showing 0–5000 ms.\nShowing binary file of type video/mp4 (EndTime=5000, FPS=12)",
		] {
			let mut t = live();
			apply(&mut t, &[json!({"sessionUpdate":"tool_call","toolCallId":"call_RB",
				"name":"read_file","status":"completed","kind":"read","title":"File shot.png",
				"rawInput":{"Path":"/work/app/shot.png"},"rawOutput":said,
				"content":[{"type":"content","content":{"type":"text","text":said}}]})]);
			end(&mut t);
			let nodes = render(&t);
			let n = tool(&nodes, "call_RB");
			assert!(all(n, "code").is_empty(), "{said}");
			let [note] = n.child_nodes() else {
				panic!("{said}: {n:?}")
			};
			assert_eq!(p(note, "spans"), &json!([{"t": said, "s": "muted"}]));
		}
	}

	#[test]
	fn file_names_tell_same_named_files_apart_and_count_past_four() {
		assert_eq!(
			super::file_names([
				"crates/natives/src/ipc/touch/mod.rs",
				"crates/vfs/src/mod.rs",
				"crates/natives/src/ipc/touch/mod.rs",
				"src/lib.rs",
			]),
			"touch/mod.rs, src/mod.rs, lib.rs"
		);
		assert_eq!(super::file_names(["a/x.rs", "b/a/x.rs"]), "a/x.rs, b/a/x.rs");
		assert_eq!(super::file_names(["a.rs", "b.rs", "c.rs", "d.rs"]), "a.rs, b.rs, c.rs, d.rs");
		assert_eq!(
			super::file_names(["a.rs", "b.rs", "c.rs", "d.rs", "e.rs"]),
			"a.rs, b.rs, c.rs, 2 more files"
		);
	}

	#[test]
	fn streaming_edit_stays_open_with_snippet_hunks() {
		let mut t = live();
		apply(&mut t, &[
			json!({"_meta":{"claudeCode":{"toolName":"Edit"}},"toolCallId":"toolu_03E","sessionUpdate":"tool_call","name":"Edit",
			"rawInput":{"file_path":"/work/app/src/a.ts","old_string":"const a = 1;","new_string":"const a = 2;"},
			"status":"pending","title":"Edit src/a.ts","kind":"edit",
			"content":[{"type":"diff","path":"/work/app/src/a.ts","oldText":"const a = 1;","newText":"const a = 2;"}],
			"locations":[{"path":"/work/app/src/a.ts"}]}),
		]);
		let nodes = render(&t);
		let n = tool(&nodes, "toolu_03E");
		assert_eq!(p(n, "target"), "src/a.ts");
		assert_eq!(p(n, "meta"), &json!(["+1 −1"]));
		assert_eq!(p(n, "collapsed"), false);
		let diff = all(n, "diff");
		let hunk = &p(diff[0], "hunks")[0];
		assert!(hunk.get("oldStart").is_none(), "snippet hunks have no line numbers");
	}

	#[test]
	fn codex_image_view_draws_the_image() {
		let mut t = live();
		let update: stencil_acp::acp::SessionUpdate = serde_json::from_value(json!({"sessionUpdate":"tool_call","toolCallId":"item_0007","name":"view_image","kind":"read","title":"View Image /work/repo/shot.png","status":"completed","content":[{"type":"content","content":{"type":"image","data":"iVBORw0KGgo=","mimeType":"image/png"}}],"locations":[{"path":"/work/repo/shot.png"}],"rawInput":{"path":"/work/repo/shot.png"}}))
			.expect("update");
		t.apply(update, 1_100, &mut |_, _| Some("blob1".to_owned()));
		let nodes = render(&t);
		let n = tool(&nodes, "item_0007");
		let image = all(n, "image");
		assert_eq!(image.len(), 1);
		assert_eq!(p(image[0], "blob"), "blob1");
		assert_eq!(p(image[0], "alt"), "/work/repo/shot.png");
		assert_eq!(p(image[0], "role"), "omp.tool.read.image");

		let update = serde_json::from_value(json!({
			"sessionUpdate":"tool_call", "toolCallId":"item_0008", "name":"view_image",
			"kind":"read", "title":"View Image /work/repo/next.png", "status":"completed",
			"content":[{"type":"content","content":{"type":"image","data":"iVBORw0KGgo=","mimeType":"image/png"}}],
			"locations":[{"path":"/work/repo/next.png"}], "rawInput":{"path":"/work/repo/next.png"}
		})).expect("second read");
		t.apply(update, 1_200, &mut |_, _| Some("blob2".to_owned()));
		let nodes = render(&t);
		let group = tool(&nodes, "item_0007");
		let images = all(group, "image");
		assert_eq!(images.len(), 2);
		assert_eq!(p(images[0], "blob"), "blob1");
		assert_eq!(p(images[1], "blob"), "blob2");
		assert_eq!(p(images[1], "alt"), "/work/repo/next.png");
		assert!(
			images
				.iter()
				.all(|image| p(image, "role") == "omp.reads.image")
		);
	}
}
