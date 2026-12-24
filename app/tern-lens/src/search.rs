//! `search.grep`: `rg`, `grep`, `ag`, `ack` and `git grep` results grouped by
//! file as omp's grep tool draws them: each file a row (path and match count)
//! over its line-numbered lines, matches marked; `-l` becomes a list of paths
//! and `-c` a count table.

use std::path::{Path, PathBuf};

use regex::{Regex, RegexBuilder};
use serde_json::json;
use stencil_term::{Color, Lens, OutputLine};

use crate::{
	Builtin, Family, Incremental,
	build::{self, Align, Col, Item, MAX_ROWS, Node, NodeExt},
	command::Command,
	stream,
};

/// Options of `git` itself that take a value, so `git -C dir grep` finds
/// `grep`.
const GIT_VALUED: &[&str] = &["-C", "-c", "--git-dir", "--work-tree", "--namespace"];

/// Long options of the search tools that take a value (`--regexp pat`,
/// `--glob '*.rs'`, `--regexp=pat`).
const LONG_VALUED: &[&str] = &[
	"--regexp",
	"--file",
	"--glob",
	"--iglob",
	"--type",
	"--type-not",
	"--type-add",
	"--after-context",
	"--before-context",
	"--context",
	"--max-count",
	"--max-columns",
	"--max-depth",
	"--threads",
	"--replace",
	"--color",
	"--colors",
	"--sort",
	"--sortr",
	"--encoding",
	"--pre",
	"--pre-glob",
	"--path-separator",
	"--include",
	"--exclude",
	"--exclude-dir",
	"--label",
	"--devices",
	"--directories",
	"--binary-files",
	"--ignore-file",
	"--context-separator",
	"--field-match-separator",
	"--field-context-separator",
];

/// Short options that take a value (attached or in the next argument). `-r`,
/// `-E` and `-T` take values for `rg` only.
const SHORT_VALUED: &[char] =
	&['e', 'f', 'g', 't', 'T', 'A', 'B', 'C', 'm', 'M', 'j', 'd', 'D', 'E', 'r'];

fn valued_short(tool: Tool, c: char) -> bool {
	SHORT_VALUED.contains(&c) && (tool == Tool::Rg || !matches!(c, 'r' | 'E' | 'T'))
}

/// The search tool that ran; its defaults decide headings, line numbers and
/// file prefixes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
	Rg,
	Grep,
	Ag,
	Ack,
	GitGrep,
}

/// What the output lists.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Output {
	Matches,
	Files,
	Counts,
}

/// How the output of one invocation is laid out.
struct Mode {
	output:   Output,
	/// Files are announced on a line of their own, their lines following
	/// unprefixed (`rg` on a tty).
	heading:  bool,
	/// Lines carry `12:`/`12-` numbers.
	numbers:  bool,
	/// Match lines carry a `col:` after the line number (`--vimgrep`,
	/// `--column`).
	column:   bool,
	/// Lines start with their file's path.
	prefixed: bool,
	/// The file of unprefixed lines: the single file searched.
	single:   Option<String>,
	/// The searched pattern, to find matches in output that carries no match
	/// color.
	pattern:  Option<Regex>,
}

/// Search tools' matches.
pub const FAMILY: Family = Family {
	title_key: "families.search",
	lenses: &[Builtin {
		id:           "search.grep",
		name_key:     "builtins.search_grep_name",
		commands_key: "builtins.search_grep_commands",
	}],
	open,
};

/// Opens `search.grep` for a recognized search command.
pub fn open(cmd: &Command<'_>) -> Option<Box<dyn Lens>> {
	let mode = mode(cmd)?;
	let state = Search::new(mode, format!("{}: ", cmd.program), cmd.cwd.map(Path::to_path_buf));
	Some(stream("search.grep", state))
}

/// The tool behind `program`/`args`, and the options it was given (`git grep`'s
/// are the ones after `grep`).
fn tool<'a>(cmd: &'a Command<'a>) -> Option<(Tool, &'a [String])> {
	let tool = match cmd.program.as_str() {
		"rg" => Tool::Rg,
		"grep" | "egrep" | "fgrep" => Tool::Grep,
		"ag" => Tool::Ag,
		"ack" => Tool::Ack,
		"git" if cmd.sub(GIT_VALUED) == Some("grep") && !crate::git_tree::paged(cmd) => {
			return Some((Tool::GitGrep, cmd.rest(GIT_VALUED)));
		},
		_ => return None,
	};
	Some((tool, &cmd.args))
}

/// The layout of `cmd`'s output, or `None` for search commands whose output
/// this lens can't read.
fn mode(cmd: &Command<'_>) -> Option<Mode> {
	let (tool, args) = tool(cmd)?;
	let parsed = parse_args(tool, args);
	let declined: &[&str] = match tool {
		Tool::Rg => &[
			"--json",
			"-o",
			"--only-matching",
			"-0",
			"--null",
			"-q",
			"--quiet",
			"--stats",
			"-b",
			"--byte-offset",
			"-h",
			"--help",
			"-V",
			"--version",
			"--files",
			"--type-list",
			"--debug",
			"--trace",
			"--null-data",
			"--passthru",
		],
		Tool::Grep => &[
			"-o",
			"--only-matching",
			"-Z",
			"--null",
			"-z",
			"--null-data",
			"-q",
			"--quiet",
			"--silent",
			"-s",
			"-b",
			"--byte-offset",
			"-V",
			"--version",
			"--help",
			"-T",
			"--initial-tab",
		],
		Tool::Ag => &[
			"-o",
			"--only-matching",
			"-0",
			"--null",
			"--print0",
			"-q",
			"--silent",
			"-g",
			"--ackmate",
			"-h",
			"--help",
			"--version",
		],
		Tool::Ack => &["-o", "--output", "-f", "-g", "--print0", "-h", "--help", "--version", "-s"],
		Tool::GitGrep => &[
			"-o",
			"--only-matching",
			"-z",
			"--null",
			"-q",
			"--quiet",
			"-O",
			"--open-files-in-pager",
			"-W",
			"--function-context",
			"-p",
			"--show-function",
		],
	};
	if parsed.flag(declined) {
		return None;
	}
	let files = match tool {
		Tool::Grep | Tool::Ack => &["-l", "--files-with-matches", "-L", "--files-without-match"][..],
		Tool::Rg => &["-l", "--files-with-matches", "--files-without-match"][..],
		Tool::Ag => &["-l", "--files-with-matches", "-L", "--files-without-matches"][..],
		Tool::GitGrep => {
			&["-l", "--files-with-matches", "--name-only", "-L", "--files-without-match"][..]
		},
	};
	let output = if parsed.flag(files) {
		Output::Files
	} else if parsed.flag(&["-c", "--count", "--count-matches"]) {
		Output::Counts
	} else {
		Output::Matches
	};
	let mut operands: Vec<&str> = parsed.operands.iter().map(String::as_str).collect();
	if parsed.explicit.is_empty() && !parsed.pattern_file && !operands.is_empty() {
		operands.remove(0);
	}
	let pattern = pattern(tool, &cmd.program, &parsed);
	let vimgrep = parsed.flag(&["--vimgrep"]);
	let explicit = parsed.flag(&["-H", "--with-filename", "--filename"]) || vimgrep;
	let hidden = match tool {
		Tool::Rg => parsed.flag(&["-I", "--no-filename"]),
		Tool::Grep | Tool::Ack => parsed.flag(&["-h", "--no-filename"]),
		Tool::Ag => parsed.flag(&["--nofilename", "--no-filename"]),
		Tool::GitGrep => parsed.flag(&["-h"]),
	};
	let prefixed = explicit
		|| (!hidden
			&& match tool {
				Tool::Grep => {
					parsed.flag(&["-r", "-R", "--recursive", "--dereference-recursive"])
						|| operands.len() > 1
				},
				Tool::GitGrep => true,
				Tool::Rg | Tool::Ag | Tool::Ack => {
					!(operands.len() == 1 && is_file(operands[0], cmd.cwd))
				},
			});
	let heading = prefixed
		&& !vimgrep
		&& match tool {
			Tool::Rg => !parsed.flag(&["--no-heading"]),
			Tool::Ag => !parsed.flag(&["--nogroup", "--noheading", "--no-heading"]),
			Tool::Ack => !parsed.flag(&["--nogroup", "--noheading", "--no-heading"]),
			Tool::GitGrep => parsed.flag(&["--heading"]),
			Tool::Grep => false,
		};
	let numbers = vimgrep
		|| match tool {
			Tool::Rg => !parsed.flag(&["-N", "--no-line-number"]),
			Tool::Ag | Tool::Ack => !parsed.flag(&["--nonumbers", "--no-numbers"]),
			Tool::Grep | Tool::GitGrep => parsed.flag(&["-n", "--line-number"]),
		};
	Some(Mode {
		output,
		heading,
		numbers,
		column: vimgrep || parsed.flag(&["--column"]),
		prefixed,
		single: (!prefixed).then(|| operands.first().copied().unwrap_or("(stdin)").to_owned()),
		pattern,
	})
}

/// Options, explicit patterns and positional arguments of one search command,
/// read in a single walk so an option's value never reads as flags or paths.
struct Args {
	flags:        Vec<String>,
	/// Patterns given with `-e`/`--regexp`.
	explicit:     Vec<String>,
	/// `-f`/`--file` reads patterns from a file.
	pattern_file: bool,
	/// Arguments that aren't options or option values (`--` ends options).
	operands:     Vec<String>,
}

impl Args {
	fn flag(&self, names: &[&str]) -> bool {
		self.flags.iter().any(|f| names.contains(&f.as_str()))
	}
}

fn parse_args(tool: Tool, args: &[String]) -> Args {
	let mut out = Args {
		flags:        Vec::new(),
		explicit:     Vec::new(),
		pattern_file: false,
		operands:     Vec::new(),
	};
	let mut options = true;
	let mut it = args.iter();
	while let Some(arg) = it.next() {
		if options && arg == "--" {
			options = false;
		} else if options && arg.starts_with("--") {
			let (name, inline) = match arg.split_once('=') {
				Some((name, value)) => (name, Some(value)),
				None => (arg.as_str(), None),
			};
			out.flags.push(name.to_owned());
			if name == "--regexp" {
				if let Some(value) = inline {
					out.explicit.push(value.to_owned());
				} else if let Some(value) = it.next() {
					out.explicit.push(value.clone());
				}
			} else if name == "--file" {
				out.pattern_file = true;
				if inline.is_none() {
					it.next();
				}
			} else if inline.is_none()
				&& LONG_VALUED.contains(&name)
				&& (tool == Tool::Rg || name != "--color")
			{
				// Only rg's `--color` takes its value from the next argument.
				it.next();
			}
		} else if options && arg.len() > 1 && arg.starts_with('-') {
			for (i, c) in arg.char_indices().skip(1) {
				out.flags.push(format!("-{c}"));
				// ag's are switches: follow links, search all text, debug.
				if tool == Tool::Ag && matches!(c, 'f' | 't' | 'D') {
					continue;
				}
				if c == 'e' {
					let rest = &arg[i + 1..];
					if rest.is_empty() {
						if let Some(value) = it.next() {
							out.explicit.push(value.clone());
						}
					} else {
						out.explicit.push(rest.to_owned());
					}
					break;
				}
				if c == 'f' {
					out.pattern_file = true;
					if arg[i + 1..].is_empty() {
						it.next();
					}
					break;
				}
				if valued_short(tool, c) {
					if arg[i + 1..].is_empty() {
						it.next();
					}
					break;
				}
			}
		} else {
			out.operands.push(arg.clone());
		}
	}
	out
}

/// The pattern `parsed` searches for, compiled with the case, word and
/// fixed-string options given; `None` for `-f` pattern files and patterns the
/// `regex` crate can't compile.
fn pattern(tool: Tool, program: &str, parsed: &Args) -> Option<Regex> {
	if parsed.pattern_file {
		return None;
	}
	let fixed = parsed.flag(&["-F", "-Q", "--fixed-strings", "--literal"]) || program == "fgrep";
	let icase = parsed.flag(&["-i", "--ignore-case"]);
	let smart = tool != Tool::Grep && parsed.flag(&["-S", "--smart-case"]);
	let word = parsed.flag(&["-w", "--word-regexp"]);
	let pats = if parsed.explicit.is_empty() {
		vec![parsed.operands.first()?.clone()]
	} else {
		parsed.explicit.clone()
	};
	let pats: Vec<String> = pats
		.iter()
		.map(|p| {
			let p = if fixed { regex::escape(p) } else { p.clone() };
			if word {
				format!(r"\b(?:{p})\b")
			} else {
				format!("(?:{p})")
			}
		})
		.collect();
	let lower = !pats.iter().any(|p| p.chars().any(char::is_uppercase));
	RegexBuilder::new(&pats.join("|"))
		.case_insensitive(icase || (smart && lower))
		.build()
		.map_err(|e| tracing::debug!(error = %e, "cannot compile the search pattern"))
		.ok()
}

/// Whether `path` names a file (not a directory), resolved against `cwd`;
/// guessed from an extension when unresolvable.
fn is_file(path: &str, cwd: Option<&Path>) -> bool {
	let p = Path::new(path);
	match (p.is_absolute(), cwd) {
		(true, _) => p.is_file(),
		(false, Some(cwd)) => cwd.join(p).is_file(),
		(false, None) => p.extension().is_some(),
	}
}

/// One contiguous stretch of lines of a file.
#[derive(Default, Clone)]
struct Run {
	start: Option<u32>,
	text:  Vec<String>,
	/// Match lines: absolute numbers, or 1-based indexes when the output has no
	/// line numbers.
	marks: Vec<u32>,
}

/// A file's hits.
#[derive(Clone)]
struct File {
	path:    String,
	runs:    Vec<Run>,
	matches: usize,
}

impl File {
	/// Appends `hit` (holding `matches` matches) to this file.
	fn push(&mut self, broken: &mut bool, hit: &Hit<'_>, matches: usize) {
		let next = self
			.runs
			.last()
			.and_then(|r| Some(r.start? + r.text.len() as u32));
		let contiguous = !*broken && (hit.number.is_none() || next == hit.number);
		let run = match self.runs.last_mut() {
			Some(run) if contiguous => run,
			_ => self
				.runs
				.push_mut(Run { start: hit.number, ..Run::default() }),
		};
		*broken = false;
		run.text.push(hit.text.to_owned());
		if hit.matched {
			let line = match run.start {
				Some(start) => start + run.text.len() as u32 - 1,
				None => run.text.len() as u32,
			};
			self.matches += matches.max(1);
			run.marks.push(line);
		}
	}
}

/// Sink for incremental match parsing: either committed [`Results`] or an
/// ephemeral [`ResultsOverlay`] for the live tail.
trait ResultsSink {
	/// Marks the current run broken (on `--` or a new file header).
	fn break_run(&mut self);
	/// Appends `hit` (holding `matches` matches) to `path`.
	fn push(&mut self, path: &str, hit: &Hit<'_>, matches: usize);
}

/// Files and their runs, in output order.
#[derive(Default)]
struct Results {
	files:  Vec<File>,
	/// A `--` or a new file header ends the current run.
	broken: bool,
}

impl ResultsSink for Results {
	fn break_run(&mut self) {
		self.broken = true;
	}

	fn push(&mut self, path: &str, hit: &Hit<'_>, matches: usize) {
		let file = match self.files.last_mut() {
			Some(file) if file.path == path => file,
			_ => {
				self.broken = true;
				self
					.files
					.push_mut(File { path: path.to_owned(), runs: Vec::new(), matches: 0 })
			},
		};
		file.push(&mut self.broken, hit, matches);
	}
}

/// Ephemeral overlay holding live `tail` match lines on top of committed
/// [`Results`], cloning at most the single last [`File`] when continued.
struct ResultsOverlay<'a> {
	base:    &'a Results,
	updated: Option<File>,
	extra:   Vec<File>,
	broken:  bool,
}

impl<'a> ResultsOverlay<'a> {
	/// Empty overlay starting from `base`'s run state.
	const fn new(base: &'a Results) -> Self {
		Self { base, updated: None, extra: Vec::new(), broken: base.broken }
	}
}

impl ResultsSink for ResultsOverlay<'_> {
	fn break_run(&mut self) {
		self.broken = true;
	}

	fn push(&mut self, path: &str, hit: &Hit<'_>, matches: usize) {
		let file = if self.extra.last().is_some_and(|f| f.path == path) {
			self.extra.last_mut().expect("checked non-empty")
		} else if self.extra.is_empty() && self.updated.as_ref().is_some_and(|f| f.path == path) {
			self.updated.as_mut().expect("checked Some")
		} else if self.extra.is_empty()
			&& self.updated.is_none()
			&& self.base.files.last().is_some_and(|f| f.path == path)
		{
			let cloned = self.base.files.last().expect("checked Some").clone();
			self.updated.insert(cloned)
		} else {
			self.broken = true;
			self
				.extra
				.push_mut(File { path: path.to_owned(), runs: Vec::new(), matches: 0 })
		};
		file.push(&mut self.broken, hit, matches);
	}
}

/// A parsed output line.
struct Hit<'a> {
	path:    Option<&'a str>,
	number:  Option<u32>,
	text:    &'a str,
	/// Byte offset of `text` in the line, for match styles.
	at:      usize,
	matched: bool,
}

/// Whether `color` is the red search tools paint matches with.
const fn red(color: Color) -> bool {
	matches!(color, Color::Indexed(1 | 9))
}

/// Whether `color` is the magenta search tools paint paths with.
const fn magenta(color: Color) -> bool {
	matches!(color, Color::Indexed(5 | 13))
}

/// How many matches `hit` in `line` holds: the tool's red highlights
/// (adjacent ones merged), or, when it printed none, the matches of the
/// searched pattern.
fn match_count(mode: &Mode, line: &OutputLine, hit: &Hit<'_>) -> usize {
	let mut count = 0;
	let mut end = None;
	for (range, pen) in &line.styles {
		if range.start < hit.at || !red(pen.fg) {
			continue;
		}
		if end != Some(range.start) {
			count += 1;
		}
		end = Some(range.end);
	}
	if count == 0
		&& hit.matched
		&& let Some(re) = &mode.pattern
	{
		count = re.find_iter(hit.text).filter(|m| !m.is_empty()).count();
	}
	count
}

/// The path at the start of `line` painted magenta, when the tool colored it.
fn styled_path(line: &OutputLine) -> Option<&str> {
	let (range, _) = line
		.styles
		.iter()
		.find(|(r, pen)| r.start == 0 && magenta(pen.fg))?;
	line.text.get(range.clone()).filter(|p| !p.is_empty())
}

/// Splits leading digits followed by `:` or `-`: `(number, separator, rest)`.
fn number(s: &str) -> Option<(u32, char, &str)> {
	let digits = s.bytes().take_while(u8::is_ascii_digit).count();
	let n = s.get(..digits)?.parse().ok()?;
	let sep = s[digits..]
		.chars()
		.next()
		.filter(|c| matches!(c, ':' | '-'))?;
	Some((n, sep, &s[digits + 1..]))
}

/// The end of the path in a `path:12:…`/`path-12-…` line: the first separator
/// followed by digits and the same separator.
fn numbered_path_end(s: &str) -> Option<usize> {
	s.char_indices()
		.filter(|&(i, c)| i > 0 && matches!(c, ':' | '-'))
		.find_map(|(i, c)| {
			let (_, sep, _) = number(&s[i + 1..])?;
			(sep == c).then_some(i)
		})
}

/// Parses the part of a line after its path (or the whole unprefixed line)
/// starting at byte `at`.
fn body<'a>(mode: &Mode, text: &'a str, at: usize, sep: Option<char>) -> Hit<'a> {
	let rest = &text[at..];
	if mode.numbers
		&& let Some((n, sep, mut content)) = number(rest)
	{
		if mode.column
			&& sep == ':'
			&& let Some((_, ':', after)) = number(content)
		{
			content = after;
		}
		return Hit {
			path:    None,
			number:  Some(n),
			text:    content,
			at:      text.len() - content.len(),
			matched: sep == ':',
		};
	}
	Hit { path: None, number: None, text: rest, at, matched: sep.is_none_or(|c| c == ':') }
}

/// Parses a `path:…` line of prefixed output; `last` is the previous line's
/// path, which disambiguates dashed paths.
fn prefixed<'a>(mode: &Mode, line: &'a OutputLine, last: Option<&str>) -> Option<Hit<'a>> {
	let text = line.text.as_str();
	let known =
		|p: &str| text.starts_with(p) && matches!(text[p.len()..].chars().next(), Some(':' | '-'));
	let end = if let Some(p) = styled_path(line) {
		p.len()
	} else if let Some(p) = last.filter(|p| known(p)) {
		p.len()
	} else if mode.numbers {
		numbered_path_end(text)?
	} else {
		text.find(':')?
	};
	let sep = text[end..]
		.chars()
		.next()
		.filter(|c| matches!(c, ':' | '-'))?;
	let hit = body(mode, text, end + 1, Some(sep));
	(!mode.numbers || hit.number.is_some()).then_some(Hit { path: Some(&text[..end]), ..hit })
}

/// Incremental parser state for `search.grep`, specialized by output mode.
enum SearchState {
	/// `-l` file path list.
	Files { paths: Vec<String> },
	/// `-c` per-file match count rows plus running totals.
	Counts { rows: Vec<(String, u64)>, total: u64, hit: usize },
	/// Grouped match and context runs plus the current heading/prefixed path.
	Matches { results: Results, current: Option<String> },
}

/// Incremental `search.grep` lens state: compiles `Mode` (including its regex)
/// once in `open` and parses each committed line once in [`Incremental::push`].
struct Search {
	mode:         Mode,
	error:        String,
	cwd:          Option<PathBuf>,
	state:        SearchState,
	#[cfg(test)]
	parsed_lines: usize,
}

impl Search {
	/// Creates incremental state for `mode`.
	fn new(mode: Mode, error: String, cwd: Option<PathBuf>) -> Self {
		let state = match mode.output {
			Output::Files => SearchState::Files { paths: Vec::new() },
			Output::Counts => SearchState::Counts { rows: Vec::new(), total: 0, hit: 0 },
			Output::Matches => SearchState::Matches { results: Results::default(), current: None },
		};
		Self {
			mode,
			error,
			cwd,
			state,
			#[cfg(test)]
			parsed_lines: 0,
		}
	}
}

impl Incremental for Search {
	fn push(&mut self, line: &OutputLine) {
		if line.text.starts_with(&self.error) {
			return;
		}
		#[cfg(test)]
		{
			self.parsed_lines += 1;
		}
		match &mut self.state {
			SearchState::Files { paths } => {
				if !line.text.is_empty() {
					paths.push(line.text.clone());
				}
			},
			SearchState::Counts { rows, total, hit } => {
				if let Some((path, n)) = parse_count(&self.mode, &line.text) {
					*total += n;
					if n > 0 {
						*hit += 1;
					}
					rows.push((path.to_owned(), n));
				}
			},
			SearchState::Matches { results, current } => {
				feed_match(&self.mode, line, results, current);
			},
		}
	}

	fn view(&mut self, tail: &[OutputLine], status: Option<i32>) -> Option<Node> {
		let cwd = self.cwd.as_deref();
		let node = match &self.state {
			SearchState::Files { paths } => {
				let extra: Vec<&str> = tail
					.iter()
					.map(|l| l.text.as_str())
					.filter(|t| !t.is_empty() && !t.starts_with(&self.error))
					.collect();
				render_files(paths, &extra, cwd)
			},
			SearchState::Counts { rows, total, hit } => {
				let mut extra = Vec::new();
				let mut extra_total = 0;
				let mut extra_hit = 0;
				for l in tail {
					if l.text.starts_with(&self.error) {
						continue;
					}
					if let Some((path, n)) = parse_count(&self.mode, &l.text) {
						extra_total += n;
						if n > 0 {
							extra_hit += 1;
						}
						extra.push((path, n));
					}
				}
				render_counts(rows, *total + extra_total, *hit + extra_hit, &extra, cwd)
			},
			SearchState::Matches { results, current } => {
				if tail.is_empty() {
					render_matches(results.files.iter(), results.files.len(), cwd)
				} else {
					let mut overlay = ResultsOverlay::new(results);
					let mut cur = current.clone();
					for l in tail {
						if !l.text.starts_with(&self.error) {
							feed_match(&self.mode, l, &mut overlay, &mut cur);
						}
					}
					let keep = results.files.len() - usize::from(overlay.updated.is_some());
					let count = keep + usize::from(overlay.updated.is_some()) + overlay.extra.len();
					let files = results.files[..keep]
						.iter()
						.chain(overlay.updated.iter())
						.chain(overlay.extra.iter());
					render_matches(files, count, cwd)
				}
			},
		};
		match (node, status) {
			(Some(node), _) => Some(node),
			(None, Some(1)) => {
				Some(build::text(vec![build::span(stencil_i18n::tr!("search.no_matches"), "muted")]))
			},
			(None, _) => None,
		}
	}
}

/// Parses one `-c` count line into `(path, count)`.
fn parse_count<'a>(mode: &'a Mode, text: &'a str) -> Option<(&'a str, u64)> {
	match (mode.prefixed, text.rsplit_once(':')) {
		(true, Some((path, n))) => Some((path, n.parse().ok()?)),
		(false, _) => Some((mode.single.as_deref()?, text.parse().ok()?)),
		(true, None) => None,
	}
}

/// Feeds one match/context/header line into `sink`, updating `current`.
fn feed_match(
	mode: &Mode,
	line: &OutputLine,
	sink: &mut impl ResultsSink,
	current: &mut Option<String>,
) {
	let text = line.text.as_str();
	if text == "--" {
		sink.break_run();
		return;
	}
	if mode.heading {
		if text.is_empty() {
			*current = None;
			return;
		}
		let numbered = mode.numbers && number(text).is_some();
		let path = match current.take() {
			Some(path) if styled_path(line).is_none_or(|p| p != text) => path,
			_ if numbered => mode.single.clone().unwrap_or_default(),
			_ => {
				*current = Some(text.to_owned());
				sink.break_run();
				return;
			},
		};
		let hit = body(mode, text, 0, None);
		sink.push(&path, &hit, match_count(mode, line, &hit));
		*current = Some(path);
	} else if mode.prefixed {
		let Some(hit) = prefixed(mode, line, current.as_deref()) else {
			return;
		};
		let path = hit.path.unwrap_or_default();
		sink.push(path, &hit, match_count(mode, line, &hit));
		*current = Some(path.to_owned());
	} else {
		if text.is_empty() {
			return;
		}
		let hit = body(mode, text, 0, None);
		sink.push(mode.single.as_deref().unwrap_or_default(), &hit, match_count(mode, line, &hit));
	}
}

/// `N matches in M files`.
fn tally(matches: usize, files: usize) -> String {
	stencil_i18n::tr!("search.match_tally", matches = matches, files = files)
}

/// `-l`: the paths as a list.
fn render_files(committed: &[String], extra: &[&str], cwd: Option<&Path>) -> Option<Node> {
	let total = committed.len() + extra.len();
	if total == 0 {
		return None;
	}
	let shown = total.min(MAX_ROWS);
	let items = committed
		.iter()
		.map(String::as_str)
		.chain(extra.iter().copied())
		.take(shown)
		.map(|p| Item {
			label: vec![build::path(p, cwd)],
			icon: Some("file".into()),
			..Item::default()
		})
		.collect();
	let mut c = vec![
		build::text(vec![build::span(stencil_i18n::tr!("counts.files", count = total), "muted")]),
		build::list(items),
	];
	if shown < total {
		c.push(build::overflow(total - shown));
	}
	Some(build::col(c))
}

/// `-c`: path and count per line as a table.
fn render_counts(
	committed: &[(String, u64)],
	total: u64,
	hit: usize,
	extra: &[(&str, u64)],
	cwd: Option<&Path>,
) -> Option<Node> {
	let count = committed.len() + extra.len();
	if count == 0 {
		return None;
	}
	let shown = count.min(MAX_ROWS);
	let cols = vec![Col { grow: 1.0, ..Col::new("path", stencil_i18n::tr!("search.path")) }, Col {
		align: Align::End,
		priority: 1,
		..Col::new("count", stencil_i18n::tr!("search.matches"))
	}];
	let table = build::table(
		cols,
		committed
			.iter()
			.map(|(p, n)| (p.as_str(), *n))
			.chain(extra.iter().copied())
			.take(shown)
			.map(|(p, n)| {
				vec![vec![build::path(p, cwd)], vec![build::span(
					n.to_string(),
					if n > 0 { "num" } else { "muted" },
				)]]
			})
			.collect(),
	);
	let mut c = vec![build::text(vec![build::span(tally(total as usize, hit), "muted")]), table];
	if shown < count {
		c.push(build::overflow(count - shown));
	}
	Some(build::col(c))
}

/// Match and context lines grouped by file into code runs.
fn render_matches<'a>(
	files: impl Iterator<Item = &'a File> + Clone,
	file_count: usize,
	cwd: Option<&Path>,
) -> Option<Node> {
	if file_count == 0 {
		return None;
	}
	// A lone file's section head already says how many matches it holds.
	let mut c = Vec::new();
	if file_count > 1 {
		let total: usize = files.clone().map(|f| f.matches).sum();
		c.push(build::text(vec![build::span(tally(total, file_count), "muted")]));
	}
	let mut budget = MAX_ROWS;
	let mut hidden = 0;
	for file in files {
		let shown: usize = file.runs.iter().map(|r| r.text.len()).sum();
		if budget == 0 {
			hidden += shown;
			continue;
		}
		c.push(group(file, cwd, &mut budget, &mut hidden));
	}
	if hidden > 0 {
		c.push(build::overflow(hidden));
	}
	Some(build::col(c))
}

/// One file's matches as omp's grep tool draws them (acpchat's
/// `search_file`, role `lens.search.file`): its [`build::file_row`] with the
/// match count over one code block of its runs, match lines marked. Numbered
/// runs keep their numbers (`nums` where they jump: the surface draws a `…`
/// row there unless both sides are matches); unnumbered ones count on.
fn group(file: &File, cwd: Option<&Path>, budget: &mut usize, hidden: &mut usize) -> Node {
	let numbered = file.runs.iter().all(|r| r.start.is_some());
	let mut lines: Vec<&str> = Vec::new();
	let mut nums: Vec<u32> = Vec::new();
	let mut marks = Vec::new();
	for run in &file.runs {
		let take = run.text.len().min(*budget);
		*hidden += run.text.len() - take;
		*budget -= take;
		let base = run.start.unwrap_or(1);
		let at = lines.len() as u32;
		marks.extend(
			run.marks
				.iter()
				.filter(|&&m| ((m - base) as usize) < take)
				.map(|&m| {
					let line = if numbered { m } else { at + m - base + 1 };
					json!({"line": line, "tone": "accent"})
				}),
		);
		if numbered {
			nums.extend(base..base + take as u32);
		}
		lines.extend(run.text[..take].iter().map(String::as_str));
	}
	let lang = build::lang_of(&file.path);
	let mut code =
		build::code(lines.join("\n"), Some(&lang), nums.first().copied()).prop("marks", marks);
	if nums.array_windows().any(|&[a, b]| b != a + 1) {
		code = code.prop("nums", nums);
	}
	let chip = build::badge(file.matches.to_string(), "neutral")
		.prop("title", stencil_i18n::tr!("search.matches_2", count = file.matches));
	build::col(vec![build::file_row(&file.path, cwd, chip), code])
		.prop("gap", "xs")
		.role("lens.search.file")
		.key(file.path.clone())
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use serde_json::Value;
	use stencil_term::{Invocation, Lenses};

	use super::{Search, Tool, mode, parse_args};
	use crate::{
		Command, Registry,
		build::Node,
		collect::Incremental,
		testing::{find, recognize, view},
	};

	/// The final view of `line` fed `ansi`.
	fn run(line: &str, ansi: &str, status: i32) -> Node {
		let lens = Registry::default()
			.open(&Invocation { line, typed: line, cwd: Some(std::path::Path::new("/tmp")) })
			.expect("recognized");
		view(lens, ansi, status).expect("a view")
	}

	/// Every file's group.
	fn groups(node: &Value) -> Vec<&Value> {
		find(node, "col")
			.into_iter()
			.filter(|c| c["p"]["role"] == "lens.search.file")
			.collect()
	}

	/// A group's row: its path and its match count chip.
	fn head(group: &Value) -> (String, String) {
		let path = find(group, "text")[0]["p"]["spans"]
			.as_array()
			.unwrap()
			.iter()
			.map(|s| s["t"].as_str().unwrap())
			.collect();
		(
			path,
			find(group, "badge")[0]["p"]["text"]
				.as_str()
				.unwrap()
				.to_owned(),
		)
	}

	fn summary(node: &Value) -> String {
		find(node, "text")[0]["p"]["spans"][0]["t"]
			.as_str()
			.unwrap()
			.to_owned()
	}

	/// `(line numbers, text, marked lines)` of every code node; an
	/// unnumbered one's lines count from 1.
	fn codes(node: &Value) -> Vec<(Vec<u64>, String, Vec<u64>)> {
		find(node, "code")
			.into_iter()
			.map(|c| {
				let p = &c["p"];
				let text = p["text"].as_str().unwrap().to_owned();
				let nums = if let Some(nums) = p["nums"].as_array() {
					nums.iter().map(|n| n.as_u64().unwrap()).collect()
				} else {
					let start = p["start"].as_u64().unwrap_or(1);
					(start..).take(text.split('\n').count()).collect()
				};
				let marks = p["marks"]
					.as_array()
					.unwrap()
					.iter()
					.map(|m| m["line"].as_u64().unwrap())
					.collect();
				(nums, text, marks)
			})
			.collect()
	}

	#[test]
	fn rg_heading_groups_runs_and_counts_styled_matches() {
		let v = run(
			"rg -C1 'pub struct|pub use' crates/term/src",
			include_str!("../tests/fixtures/search/rg_heading.txt"),
			0,
		);
		let files = groups(&v);
		assert_eq!(files.len(), 2);
		assert_eq!(head(files[0]), ("crates/term/src/cell.rs".into(), "2".into()));
		// Line 41 highlights `pub use` and the `pub` of `pty`.
		assert_eq!(head(files[1]), ("crates/term/src/lib.rs".into(), "2".into()));
		assert_eq!(summary(&v), "4 matches in 2 files");
		// A file's runs are one block, numbered across the jump between them.
		let c = codes(&v);
		assert_eq!(c.len(), 2);
		assert_eq!(c[0].0, vec![111, 112, 113, 136, 137, 138]);
		assert_eq!(c[0].2, vec![112, 137]);
		assert!(c[0].1.starts_with("#[derive"));
		// Context line 138 is empty: `split`, not `lines`, which drops a trailing
		// empty line.
		assert_eq!(c[0].1.split('\n').count(), 6);
		assert_eq!((c[1].0.clone(), c[1].2.clone()), (vec![40, 41, 42], vec![41]));
	}

	#[test]
	fn rg_no_heading_splits_dashed_paths_and_non_contiguous_lines() {
		let v = run(
			"rg --no-heading 'pub enum' crates/term/src",
			include_str!("../tests/fixtures/search/rg_no_heading.txt"),
			0,
		);
		let files = groups(&v);
		assert_eq!(files.len(), 2);
		assert_eq!(head(files[1]), ("crates/term/src/cell-x.rs".into(), "1".into()));
		let c = codes(&v);
		assert_eq!(c.iter().map(|c| c.0.clone()).collect::<Vec<_>>(), [vec![11, 82], vec![9, 10]]);
		assert_eq!(c[1].1, "// context\npub enum ColorSpace {");
		assert_eq!(c[1].2, vec![10]);
	}

	#[test]
	fn grep_rn_reads_grep_colors() {
		let v = run(
			"grep -rn Surface crates/term/src/surface",
			include_str!("../tests/fixtures/search/grep_rn.txt"),
			0,
		);
		assert_eq!(summary(&v), "3 matches in 2 files");
		let c = codes(&v);
		assert_eq!((c[0].0.clone(), c[0].2.clone()), (vec![3, 4], vec![3, 4]));
		assert_eq!(c[0].1, "use crate::SurfaceEnv;\npub struct Surface {");
	}

	#[test]
	fn uncolored_grep_context_uses_separators() {
		let v = run(
			"grep -rn -C1 'let x' src",
			include_str!("../tests/fixtures/search/grep_plain_context.txt"),
			0,
		);
		assert_eq!(summary(&v), "3 matches in 2 files");
		let c = codes(&v);
		assert_eq!(c.len(), 2);
		assert_eq!((c[0].0.clone(), c[0].2.clone()), (vec![1, 2, 3, 9], vec![2, 9]));
		assert_eq!((c[1].0.clone(), c[1].2.clone()), (vec![4], vec![4]));
	}

	#[test]
	fn unnumbered_runs_count_on_in_one_block() {
		let v = run(
			"grep -r -A1 'let' src",
			"src/a.rs:let x = 1;\nsrc/a.rs-}\n--\nsrc/a.rs:let y = x;\n",
			0,
		);
		let c = codes(&v);
		assert_eq!(c.len(), 1);
		assert!(find(&v, "code")[0]["p"].get("numbers").is_none());
		assert_eq!(c[0].1, "let x = 1;\n}\nlet y = x;");
		assert_eq!(c[0].2, vec![1, 3]);
	}

	#[test]
	fn uncolored_output_counts_pattern_matches() {
		let count = |line: &str| {
			let v = run(line, "src/a.rs:1:let x = 1; let x = 2;\n", 0);
			head(groups(&v)[0]).1
		};
		assert_eq!(count("grep -rn 'let x' src"), "2");
		// Case, fixed strings and an uncompilable pattern (one match per line).
		assert_eq!(count("grep -rniF 'LET X' src"), "2");
		assert_eq!(count("grep -rn '(let x' src"), "1");
	}

	#[test]
	fn single_file_grep_uses_the_file_argument() {
		let v = run(
			"grep -n 'let' src/main.rs",
			include_str!("../tests/fixtures/search/grep_single.txt"),
			0,
		);
		assert_eq!(head(groups(&v)[0]), ("src/main.rs".into(), "2".into()));
		assert_eq!(codes(&v)[0].0, vec![12, 13]);
	}

	#[test]
	fn vimgrep_drops_columns() {
		let v = run("rg --vimgrep foo", include_str!("../tests/fixtures/search/vimgrep.txt"), 0);
		let c = codes(&v);
		assert_eq!(c.len(), 1);
		assert_eq!(c[0].0, vec![3, 5]);
		assert_eq!(c[0].1, "let foo = 1;\nfoo();");
	}

	#[test]
	fn git_grep() {
		let v = run(
			"git grep -n Screen -- crates/term/src/lib.rs",
			include_str!("../tests/fixtures/search/git_grep.txt"),
			0,
		);
		let c = codes(&v);
		assert_eq!(c[0].0, vec![67]);
		assert!(c[0].1.trim_start().starts_with("Screen, SelectionMode,"));
	}

	#[test]
	fn files_mode_lists_paths() {
		let v = run("rg -l 'pub enum'", include_str!("../tests/fixtures/search/rg_l.txt"), 0);
		assert_eq!(find(&v, "list").len(), 1);
		assert_eq!(summary(&v), "2 files");
	}

	#[test]
	fn count_mode_tables_counts() {
		let v = run("rg -c 'pub '", include_str!("../tests/fixtures/search/rg_c.txt"), 0);
		assert_eq!(find(&v, "table").len(), 1);
		assert_eq!(summary(&v), "61 matches in 2 files");
	}

	#[test]
	fn no_matches_shows_a_note_but_errors_stay_raw() {
		let lens = Registry::default()
			.open(&Invocation { line: "rg nope", typed: "rg nope", cwd: None })
			.unwrap();
		assert_eq!(summary(&view(lens, "", 1).unwrap()), "No matches");
		let lens = Registry::default()
			.open(&Invocation { line: "rg nope x", typed: "rg nope x", cwd: None })
			.unwrap();
		assert!(view(lens, "rg: x: No such file or directory (os error 2)\n", 2).is_none());
	}

	#[test]
	fn recognizes_and_declines() {
		assert_eq!(recognize("rg foo").as_deref(), Some("search.grep"));
		assert_eq!(recognize("grep -rn foo .").as_deref(), Some("search.grep"));
		assert_eq!(recognize("egrep foo a b").as_deref(), Some("search.grep"));
		assert_eq!(recognize("git -C x grep -n foo").as_deref(), Some("search.grep"));
		assert_eq!(recognize("ag foo").as_deref(), Some("search.grep"));
		assert_eq!(recognize("rg --json foo").as_deref(), None);
		assert_eq!(recognize("rg -o foo").as_deref(), None);
		assert_eq!(recognize("grep -Z -r foo .").as_deref(), None);
		assert_eq!(recognize("rg --null foo").as_deref(), None);
		assert_eq!(recognize("grep -q foo x").as_deref(), None);
	}
	#[test]
	fn switches_that_take_values_elsewhere_leave_the_next_option_alone() {
		let tool = |line: &str| {
			let args: Vec<String> = line.split(' ').skip(1).map(str::to_owned).collect();
			let tool = if line.starts_with("ag ") {
				Tool::Ag
			} else {
				Tool::Grep
			};
			parse_args(tool, &args)
		};
		let counted = tool("grep --color -c foo a.txt");
		assert!(counted.flag(&["-c"]));
		assert_eq!(counted.operands, ["foo", "a.txt"]);
		let listed = tool("ag -fl foo src");
		assert!(listed.flag(&["-l"]) && !listed.pattern_file);
		assert_eq!(listed.operands, ["foo", "src"]);
	}

	#[test]
	fn attached_short_option_values_are_not_flags_or_files() {
		assert_eq!(recognize("rg -efoo src").as_deref(), Some("search.grep"));
		assert_eq!(recognize("rg -thtml foo src").as_deref(), Some("search.grep"));
		assert_eq!(recognize("grep -efoo src").as_deref(), Some("search.grep"));
		assert_eq!(recognize("git grep -efoo").as_deref(), Some("search.grep"));

		// `-e that` attached: the `h` in `that` must not read as `-h` (no
		// prefix).
		let input = "a.txt:2:that one\nb.txt:3:that two\n";
		let attached = run("grep -n -ethat a.txt b.txt", input, 0);
		let separate = run("grep -n -e that a.txt b.txt", input, 0);
		assert_eq!(attached, separate);
		let files = groups(&attached);
		assert_eq!(files.len(), 2);
		assert_eq!(head(files[0]), ("a.txt".into(), "1".into()));
		assert_eq!(head(files[1]), ("b.txt".into(), "1".into()));
		assert_eq!(codes(&attached)[1].0, vec![3]);

		// `-g all` attached: the `l` in `all` must not select file-list output.
		let heading = "src/a.rs\n4:foo one\n";
		let glob = run("rg -gall foo src", heading, 0);
		assert_eq!(glob, run("rg -g all foo src", heading, 0));
		assert_eq!(head(groups(&glob)[0]), ("src/a.rs".into(), "1".into()));

		// Long `--regexp=` keeps the pattern and leaves the path an operand.
		let inline = run("grep -n --regexp=that a.txt b.txt", input, 0);
		assert_eq!(inline, run("grep -n -e that a.txt b.txt", input, 0));
	}

	#[test]
	fn bundled_short_options_skip_values_and_keep_flags() {
		// `-ng '*.rs'`: `n` is a flag, `g` takes `*.rs` as its value, not an
		// operand.
		let heading = "src/a.rs\n4:foo foo\n";
		let v = run("rg -ng '*.rs' foo src", heading, 0);
		assert_eq!(v, run("rg -n -g '*.rs' foo src", heading, 0));
		// Two `foo` matches on line 4 need `pattern` = `foo`, not `*.rs`.
		assert_eq!(head(groups(&v)[0]), ("src/a.rs".into(), "2".into()));

		// `-nC 2`: `n` stays a flag and `2` is `C`'s value, not the pattern.
		let ctx = "1-alpha\n2:foo bar\n3-gamma\n";
		let grep = run("grep -nC 2 foo a.txt", ctx, 0);
		assert_eq!(grep, run("grep -n -C 2 foo a.txt", ctx, 0));
		assert_eq!(head(groups(&grep)[0]), ("a.txt".into(), "1".into()));
		assert_eq!(codes(&grep)[0], (vec![1, 2, 3], "alpha\nfoo bar\ngamma".into(), vec![2]));
	}

	#[test]
	fn bundled_replace_values_and_operands_after_dash_dash() {
		assert_eq!(recognize("rg -rnfoo foo src").as_deref(), Some("search.grep"));
		assert_eq!(recognize("rg -- -o").as_deref(), Some("search.grep"));
		assert_eq!(recognize("rg -no foo").as_deref(), None);
		assert_eq!(recognize("grep -rZ foo .").as_deref(), None);
	}
	#[test]
	fn streaming_matches_batch_and_parses_each_line_once() {
		let cases = [
			("rg -C 1 'pub '", include_str!("../tests/fixtures/search/rg_heading.txt")),
			("rg -l 'pub enum'", include_str!("../tests/fixtures/search/rg_l.txt")),
			("rg -c 'pub '", include_str!("../tests/fixtures/search/rg_c.txt")),
			("grep -rn 'pub '", include_str!("../tests/fixtures/search/grep_rn.txt")),
		];
		for (line, fixture) in cases {
			let all = crate::testing::lines(fixture);
			let batch = run(line, fixture, 0);
			let mut lens = Registry::default()
				.open(&Invocation { line, typed: line, cwd: Some(Path::new("/tmp")) })
				.expect("recognized");
			for (i, l) in all.iter().enumerate() {
				lens.line(l);
				let tail = all[i + 1..(i + 3).min(all.len())].to_vec();
				lens.tail(tail);
				let _ = lens.view();
			}
			lens.finish(0);
			assert_eq!(lens.view().expect("streamed view"), batch, "{line}");
		}

		// Verify Search parses every committed line once across repeated live
		// ticks.
		let cmd = Command::parse(&Invocation {
			line:  "rg -C 1 'pub '",
			typed: "rg -C 1 'pub '",
			cwd:   Some(Path::new("/tmp")),
		})
		.expect("cmd");
		let mut state = Search::new(mode(&cmd).expect("mode"), "rg: ".into(), None);
		let all = crate::testing::lines(include_str!("../tests/fixtures/search/rg_heading.txt"));
		for (i, l) in all.iter().enumerate() {
			state.push(l);
			let _ = state.view(&all[i + 1..(i + 3).min(all.len())], None);
		}
		assert_eq!(state.parsed_lines, all.len());
	}
}
