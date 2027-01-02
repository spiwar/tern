//! `sys.*`: process tables (`ps`, `pgrep`), disk usage (`df`), the environment
//! (`env`, `printenv`, `export -p`), sockets (`lsof -i`, `netstat`, `ss`), load
//! and memory (`uptime`, `free`, `vm_stat`, `sysctl vm.loadavg`), system
//! identity (`uname -a`, `sw_vers`, `hostnamectl`, `lsb_release`),
//! shell `history`, `cal` month grids and Homebrew (`brew
//! list`/`outdated`/`info`/`search`/`install`).

use serde_json::json;
use stencil_term::{Attrs, Lens, OutputLine};

use crate::{
	Builtin, Ctx, Family,
	build::{self, Align, Cell, Col, Item, MAX_ROWS, Node, NodeExt, Span, Truncate, span},
	collect, collect_done,
	command::Command,
	parse,
};

/// A family view builder, as `collect` takes it.
type View = fn(&[OutputLine], Option<i32>, &Ctx) -> Option<Node>;

/// Static column ids for tables whose headers come from the output.
const IDS: [&str; 16] = [
	"c0", "c1", "c2", "c3", "c4", "c5", "c6", "c7", "c8", "c9", "c10", "c11", "c12", "c13", "c14",
	"c15",
];
/// Weekday column ids of a month grid.
const DAYS: [&str; 7] = ["d0", "d1", "d2", "d3", "d4", "d5", "d6"];
/// Masked stand-in for a secret-looking environment value.
const MASK: &str = "••••";
/// Words that make an environment variable name look like it holds a secret.
const SECRETS: [&str; 5] = ["TOKEN", "SECRET", "PASSWORD", "PASSWD", "KEY"];
/// Meter part colors (omp theme tokens): memory in use, caches, wired,
/// inactive.
const PART_USED: &str = "statusLineModel";
const PART_CACHE: &str = "statusLineContext";
const PART_WIRED: &str = "statusLineDirty";
const PART_IDLE: &str = "statusLineSpend";
/// `vm_stat` rows that count events, not resident pages.
const VM_EVENTS: [&str; 4] =
	["Pages copy-on-write", "Pages zero filled", "Pages reactivated", "Pages purged"];
/// `netstat` modes that print routes, statistics or interfaces instead of
/// sockets.
const NETSTAT_OTHER: &[&str] = &[
	"-r",
	"-s",
	"-i",
	"-I",
	"-m",
	"-g",
	"-M",
	"--route",
	"--statistics",
	"--interfaces",
	"--groups",
	"--masquerade",
];

/// Processes, disks, the environment and the machine.
pub const FAMILY: Family = Family {
	title_key: "families.system",
	lenses: &[
		Builtin {
			id:           "sys.ps",
			name_key:     "builtins.sys_ps_name",
			commands_key: "builtins.sys_ps_commands",
		},
		Builtin {
			id:           "sys.df",
			name_key:     "builtins.sys_df_name",
			commands_key: "builtins.sys_df_commands",
		},
		Builtin {
			id:           "sys.env",
			name_key:     "builtins.sys_env_name",
			commands_key: "builtins.sys_env_commands",
		},
		Builtin {
			id:           "sys.sockets",
			name_key:     "builtins.sys_sockets_name",
			commands_key: "builtins.sys_sockets_commands",
		},
		Builtin {
			id:           "sys.load",
			name_key:     "builtins.sys_load_name",
			commands_key: "builtins.sys_load_commands",
		},
		Builtin {
			id:           "sys.info",
			name_key:     "builtins.sys_info_name",
			commands_key: "builtins.sys_info_commands",
		},
		Builtin {
			id:           "sys.history",
			name_key:     "builtins.sys_history_name",
			commands_key: "builtins.sys_history_commands",
		},
		Builtin {
			id:           "sys.cal",
			name_key:     "builtins.sys_cal_name",
			commands_key: "builtins.sys_cal_commands",
		},
		Builtin {
			id:           "sys.brew",
			name_key:     "builtins.sys_brew_name",
			commands_key: "builtins.sys_brew_commands",
		},
	],
	open,
};

/// A lens for the system command lines this family reads.
pub fn open(cmd: &Command<'_>) -> Option<Box<dyn Lens>> {
	let lens = |id: &'static str, f: View| Some(collect(id, f, Ctx::of(cmd)));
	let done = |id: &'static str, f: View| Some(collect_done(id, f, Ctx::of(cmd)));
	let bare = cmd.positional().next().is_none();
	match cmd.program.as_str() {
		"ps" => lens("sys.ps", ps),
		"pgrep" if cmd.flag(&["-l", "-a", "--list-name", "--list-full"]) => lens("sys.ps", ps),
		"df" if !cmd.flag(&["--output"]) => done("sys.df", df),
		"env" | "printenv" if bare && !cmd.flag(&["-0", "--null"]) => done("sys.env", env),
		"export" if cmd.args.iter().all(|a| a == "-p") => done("sys.env", env),
		"lsof" if cmd.args.iter().any(|a| a.starts_with("-i")) && !cmd.flag(&["-t", "-F"]) => {
			lens("sys.sockets", sockets)
		},
		"netstat" if !cmd.flag(NETSTAT_OTHER) => lens("sys.sockets", sockets),
		"ss" if !cmd.flag(&["-s", "--summary"]) => lens("sys.sockets", sockets),
		"uptime" if !cmd.flag(&["-p", "--pretty", "-s", "--since"]) => done("sys.load", load),
		"free" | "vm_stat" if bare => done("sys.load", load),
		"sysctl" if cmd.positional().eq(["vm.loadavg"]) => done("sys.load", load),
		"uname" if cmd.flag(&["-a", "--all"]) => done("sys.info", info),
		"sw_vers" if cmd.args.is_empty() => done("sys.info", info),
		"hostnamectl"
			if matches!(cmd.positional().next(), None | Some("status")) && !cmd.flag(&["--json"]) =>
		{
			done("sys.info", info)
		},
		"lsb_release" if !cmd.flag(&["-s", "--short"]) => done("sys.info", info),
		"history" => done("sys.history", history),
		"fc" if cmd.flag(&["-l"]) => done("sys.history", history),
		"cal" if !cmd.flag(&["-j"]) => done("sys.cal", cal),
		"brew" if !cmd.flag(&["--json"]) => match cmd.sub(&[])? {
			"list" | "ls" if cmd.rest(&[]).iter().all(|a| a.starts_with('-')) => {
				lens("sys.brew", brew)
			},
			"outdated" | "info" | "abv" | "search" | "install" | "upgrade" | "reinstall" => {
				lens("sys.brew", brew)
			},
			_ => None,
		},
		_ => None,
	}
}

/// Non-blank line texts.
fn filled(lines: &[OutputLine]) -> Vec<&str> {
	lines
		.iter()
		.map(|l| l.text.as_str())
		.filter(|t| !t.trim().is_empty())
		.collect()
}

/// Whether short option letter `c` is set in `args` (`-h`, bundled `-mh`).
fn short(args: &[String], c: char) -> bool {
	args
		.iter()
		.any(|a| a.len() > 1 && a.starts_with('-') && !a.starts_with("--") && a[1..].contains(c))
}

/// Whitespace-separated words of `line` with their byte offsets.
fn words(line: &str) -> Vec<(usize, &str)> {
	let mut out = Vec::new();
	let mut start = None;
	for (i, c) in line.char_indices() {
		match (c.is_whitespace(), start) {
			(true, Some(s)) => {
				out.push((s, &line[s..i]));
				start = None;
			},
			(false, None) => start = Some(i),
			_ => {},
		}
	}
	if let Some(s) = start {
		out.push((s, &line[s..]));
	}
	out
}

/// `words` of `line` as `n` fields, field `wide` taking every extra word (its
/// original spacing kept).
fn spread<'a>(
	line: &'a str,
	words: &[(usize, &'a str)],
	n: usize,
	wide: usize,
) -> Option<Vec<&'a str>> {
	if wide >= n || words.len() < n {
		return None;
	}
	let last = wide + words.len() - n;
	let from = words[wide].0;
	let (at, word) = words[last];
	let mut out: Vec<&str> = words[..wide].iter().map(|w| w.1).collect();
	out.push(&line[from..at + word.len()]);
	out.extend(words[last + 1..].iter().map(|w| w.1));
	Some(out)
}

/// Bytes of a size as `df`, `free` and `ps` print it (`476Gi`, `1.8T`, `0B`);
/// bare numbers count `unit`s.
fn bytes(s: &str, unit: u64) -> Option<u64> {
	match s.parse::<f64>() {
		Ok(n) => Some((n * unit as f64).round() as u64),
		Err(_) => parse::size(s),
	}
}

/// A byte count for reading: `1.4 GiB`, `512 B`.
fn human(n: u64) -> String {
	const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
	let mut v = n as f64;
	let mut u = 0;
	while v >= 1024.0 && u < UNITS.len() - 1 {
		v /= 1024.0;
		u += 1;
	}
	match u {
		0 => format!("{n} B"),
		_ if v >= 100.0 => format!("{v:.0} {}", UNITS[u]),
		_ => format!("{v:.1} {}", UNITS[u]),
	}
}

/// `n` with thousands separators.
fn grouped(n: u64) -> String {
	let digits = n.to_string();
	let mut out = String::with_capacity(digits.len() + digits.len() / 3);
	for (i, c) in digits.chars().enumerate() {
		if i > 0 && (digits.len() - i).is_multiple_of(3) {
			out.push(',');
		}
		out.push(c);
	}
	out
}

/// Number span style for `v` under `warn`/`bad` thresholds.
fn level(v: f64, warn: f64, bad: f64) -> &'static str {
	if v >= bad {
		"num error"
	} else if v >= warn {
		"num warning"
	} else {
		"num"
	}
}

/// `node` followed by an overflow line when `total` exceeds `MAX_ROWS`.
fn capped(node: Node, total: usize) -> Node {
	if total > MAX_ROWS {
		build::col(vec![node, build::overflow(total - MAX_ROWS)])
	} else {
		node
	}
}

/// Byte index of char column `col` in `s` (its length past the end).
fn byte_at(s: &str, col: usize) -> usize {
	s.char_indices().nth(col).map_or(s.len(), |(b, _)| b)
}

// ── ps / pgrep ──────────────────────────────────────────────────────────────

/// `sys.ps`: a process table from `ps` (any format with a header) or `pgrep
/// -l`/`-a`.
fn ps(lines: &[OutputLine], _: Option<i32>, ctx: &Ctx) -> Option<Node> {
	let texts = filled(lines);
	if ctx.program == "pgrep" {
		return pgrep(&texts);
	}
	let (head, body) = texts.split_first()?;
	let names: Vec<&str> = head.split_whitespace().collect();
	if names.len() > IDS.len() || !names.iter().any(|n| *n == "PID" || is_command(n)) {
		return None;
	}
	let wide = names
		.iter()
		.position(|n| is_command(n))
		.unwrap_or(names.len() - 1);
	let rows: Vec<Vec<Cell>> = body
		.iter()
		.take(MAX_ROWS)
		.filter_map(|line| {
			let cells = spread(line, &words(line), names.len(), wide)?;
			let mut row = Vec::with_capacity(cells.len() + 2);
			for (n, c) in names.iter().zip(cells) {
				row.push(ps_cell(n, c).into());
				if is_cpu(n) {
					let (warn, bad) = CPU_LEVELS;
					row.push(match c.parse::<f64>() {
						Ok(v) => build::meter_cell(v / 100.0, Some((warn / 100.0, bad / 100.0))),
						Err(_) => Vec::new().into(),
					});
				}
			}
			Some(row)
		})
		.collect();
	if rows.is_empty() {
		return None;
	}
	let mut cols = Vec::with_capacity(names.len() + 2);
	for (n, id) in names.iter().zip(IDS) {
		cols.push(ps_col(id, n));
		if is_cpu(n) {
			cols.push(Col { priority: -2, ..Col::new("cpu_meter", "") });
		}
	}
	Some(capped(build::table(cols, rows), body.len()))
}

/// `%CPU` `(warn, bad)` percentages: its number's tone and the meter beside it.
const CPU_LEVELS: (f64, f64) = (50.0, 90.0);

/// Whether a `ps` header is the CPU share, which gets a meter beside its number
/// (`%MEM` stays a number: a process rarely holds enough memory to fill a bar).
fn is_cpu(name: &str) -> bool {
	matches!(name, "%CPU" | "PCPU")
}

/// Whether a `ps` header names the command column.
fn is_command(name: &str) -> bool {
	matches!(name, "COMMAND" | "CMD" | "ARGS" | "COMM" | "UCOMM")
}

/// The column for `ps` header `name`: ids and the command matter most, terminal
/// and state least.
fn ps_col(id: &'static str, name: &str) -> Col {
	let base = Col::new(id, name);
	match name {
		"PID" => Col { align: Align::End, priority: 3, ..base },
		"PPID" | "PGID" | "SID" | "SESS" | "TPGID" => Col { align: Align::End, ..base },
		"USER" | "UID" | "RUSER" | "RUID" => Col { priority: 2, ..base },
		"%CPU" | "%MEM" | "C" | "CP" | "PCPU" | "PMEM" => {
			Col { align: Align::End, priority: 2, ..base }
		},
		"RSS" | "RSZ" => Col { align: Align::End, priority: 1, ..base },
		"TIME" | "ETIME" | "ELAPSED" => Col { align: Align::End, ..base },
		n if is_command(n) => Col { grow: 1.0, truncate: Truncate::Middle, priority: 3, ..base },
		_ => Col {
			align: if name == "VSZ" {
				Align::End
			} else {
				Align::Start
			},
			priority: -1,
			..base
		},
	}
}

/// Spans of one `ps` cell: CPU and memory toned by load, sizes in human units,
/// the command's directory muted.
fn ps_cell(name: &str, cell: &str) -> Vec<Span> {
	let pct = |(warn, bad)| match cell.parse::<f64>() {
		Ok(v) => vec![span(cell, level(v, warn, bad))],
		Err(_) => vec![span(cell, "")],
	};
	match name {
		"%CPU" | "PCPU" | "C" | "CP" => pct(CPU_LEVELS),
		"%MEM" | "PMEM" => pct((10.0, 25.0)),
		"RSS" | "RSZ" | "VSZ" => match cell.parse::<u64>() {
			Ok(k) => vec![span(human(k * 1024), "num")],
			Err(_) => vec![span(cell, "")],
		},
		"PID" | "PPID" | "PGID" | "SID" | "SESS" | "TPGID" => vec![span(cell, "num")],
		n if is_command(n) => command(cell),
		"USER" | "UID" | "RUSER" | "RUID" => vec![span(cell, "")],
		_ => vec![span(cell, "muted")],
	}
}

/// A command line with the directory of an absolute program path muted.
fn command(cmd: &str) -> Vec<Span> {
	let program = cmd.find(" -").map_or(cmd, |i| &cmd[..i]);
	match program.rfind('/') {
		Some(i) if cmd.starts_with(['/', '~', '.']) => {
			vec![span(&cmd[..=i], "muted"), span(&cmd[i + 1..], "")]
		},
		_ => vec![span(cmd, "")],
	}
}

/// `pgrep -l`/`-a`: `pid name` or `pid command line` rows.
fn pgrep(texts: &[&str]) -> Option<Node> {
	let rows = texts
		.iter()
		.take(MAX_ROWS)
		.map(|t| {
			let (pid, rest) = t.trim().split_once(' ')?;
			pid.parse::<u32>().ok()?;
			Some(vec![vec![span(pid, "num")], command(rest.trim_start())])
		})
		.collect::<Option<Vec<_>>>()?;
	if rows.is_empty() {
		return None;
	}
	let cols = vec![
		Col { align: Align::End, priority: 3, ..Col::new("pid", stencil_i18n::tr!("system.pid")) },
		Col {
			grow: 1.0,
			truncate: Truncate::Middle,
			priority: 3,
			..Col::new("command", stencil_i18n::tr!("system.command"))
		},
	];
	Some(capped(build::table(cols, rows), texts.len()))
}

// ── df ──────────────────────────────────────────────────────────────────────

/// `sys.df`: filesystems with sizes, capacity toned at 80 % / 90 % beside a
/// usage meter, and mount links.
fn df(lines: &[OutputLine], _: Option<i32>, ctx: &Ctx) -> Option<Node> {
	let texts = filled(lines);
	let (head, body) = texts.split_first()?;
	let head = head.replace("Mounted on", "Mounted\u{a0}on");
	// ASCII split: `char::is_whitespace` counts the no-break space joining
	// `Mounted on`.
	let names: Vec<&str> = head.split_ascii_whitespace().collect();
	if names.len() < 3
		|| names.len() > IDS.len()
		|| names[0] != "Filesystem"
		|| names[names.len() - 1] != "Mounted\u{a0}on"
	{
		return None;
	}
	let mids = &names[1..names.len() - 1];
	let block = mids.iter().find_map(|n| blocks(n));
	let si = short(&ctx.args, 'H') || ctx.args.iter().any(|a| a == "--si");
	// The block capacity (`Capacity`, `Use%`) gets a usage meter beside it;
	// inode percentages don't.
	let used = mids
		.iter()
		.position(|n| is_capacity(n) && !n.starts_with(['I', 'i', '%']));
	let rows: Vec<Vec<Cell>> = body
		.iter()
		.take(MAX_ROWS)
		.filter_map(|line| {
			let w = words(line);
			let fits = |i: usize| {
				i + mids.len() < w.len()
					&& mids
						.iter()
						.enumerate()
						.all(|(k, n)| *n == "Type" || numeric(w[i + k].1))
			};
			let i = (1..w.len()).find(|&i| fits(i))?;
			let (fs_end, fs_last) = w[i - 1];
			let pseudo = pseudo_fs(&line[..fs_end + fs_last.len()], w[i].1);
			let mut row: Vec<Cell> = vec![vec![span(&line[..fs_end + fs_last.len()], "muted")].into()];
			for (k, name) in mids.iter().enumerate() {
				let cell = w[i + k].1;
				row.push(df_cell(name, cell, block, si).into());
				if used == Some(k) {
					row.push(match cell.trim_end_matches('%').parse::<f64>() {
						// A pseudo filesystem is full by design: no warning.
						Ok(v) if pseudo => build::meter_cell(v / 100.0, None),
						Ok(v) => build::meter_cell(v / 100.0, Some((0.8, 0.9))),
						Err(_) => Vec::new().into(),
					});
				}
			}
			row.push(vec![build::path(line[w[i + mids.len()].0..].trim_end(), None)].into());
			Some(row)
		})
		.collect();
	if rows.is_empty() {
		return None;
	}
	let mut cols: Vec<Col> = names
		.iter()
		.zip(IDS)
		.enumerate()
		.map(|(i, (n, id))| {
			let head = n.replace('\u{a0}', " ");
			match *n {
				_ if i == 0 => Col { priority: 1, truncate: Truncate::Middle, ..Col::new(id, head) },
				_ if i == names.len() - 1 => Col { priority: 3, grow: 1.0, ..Col::new(id, head) },
				"Type" => Col::new(id, head),
				n if is_capacity(n) && !n.starts_with(['I', 'i', '%']) => {
					Col { align: Align::End, priority: 3, ..Col::new(id, head) }
				},
				"Used" => Col { align: Align::End, priority: 1, ..Col::new(id, head) },
				n if n.starts_with(['I', 'i', '%']) => {
					Col { align: Align::End, priority: -1, ..Col::new(id, head) }
				},
				_ => Col { align: Align::End, priority: 2, ..Col::new(id, head) },
			}
		})
		.collect();
	if let Some(k) = used {
		cols.insert(k + 2, Col { priority: 1, ..Col::new("meter", "") });
	}
	Some(capped(build::table(cols, rows), body.len()))
}

/// Whether a `df` row is a virtual filesystem (`devfs`, autofs's `map …`,
/// `proc`, …) or one with no capacity (its size cell `size` is zero), whose
/// 100% use is by design, not pressure.
fn pseudo_fs(fs: &str, size: &str) -> bool {
	const VIRTUAL: [&str; 9] =
		["devfs", "proc", "sysfs", "devtmpfs", "udev", "none", "cgroup", "cgroup2", "efivarfs"];
	fs.starts_with("map ")
		|| VIRTUAL.contains(&fs)
		|| size.trim_end_matches(|c: char| c.is_ascii_alphabetic()) == "0"
}

/// Bytes per block of a `1K-blocks` / `512-blocks` / `1024-blocks` header.
fn blocks(name: &str) -> Option<u64> {
	let n = name.strip_suffix("-blocks")?;
	bytes(n, 1).or_else(|| n.parse().ok())
}

/// Whether a `df` header is a percentage column.
fn is_capacity(name: &str) -> bool {
	name.ends_with('%') || name.starts_with('%') || name == "Capacity"
}

/// Whether a `df` cell is a number, size, percentage or `-`.
fn numeric(s: &str) -> bool {
	s == "-" || s.starts_with(|c: char| c.is_ascii_digit())
}

/// One `df` cell: sizes to human units, percentages toned by threshold.
fn df_cell(name: &str, cell: &str, block: Option<u64>, si: bool) -> Vec<Span> {
	if is_capacity(name) {
		return match cell.trim_end_matches('%').parse::<f64>() {
			Ok(v) => vec![span(cell, level(v / 100.0, 0.8, 0.9))],
			Err(_) => vec![span(cell, "muted")],
		};
	}
	let sizes = matches!(name, "Size" | "Used" | "Avail" | "Available") || name.ends_with("-blocks");
	if !sizes || si {
		return vec![span(cell, "num")];
	}
	match bytes(cell, block.unwrap_or(1)) {
		Some(b) => vec![span(human(b), "num")],
		None => vec![span(cell, "num")],
	}
}

// ── env ─────────────────────────────────────────────────────────────────────

/// `sys.env`: variables sorted by name, path lists split into lists,
/// secret-looking values masked.
fn env(lines: &[OutputLine], _: Option<i32>, _: &Ctx) -> Option<Node> {
	let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
	let first = texts.iter().find(|t| !t.is_empty())?;
	let mut vars = if decl(first).is_some() {
		exported(&texts)?
	} else {
		assigned(&texts)?
	};
	if vars.is_empty() {
		return None;
	}
	vars.sort_by(|a, b| a.0.cmp(&b.0));
	let mut out = Vec::new();
	let mut pairs = Vec::new();
	for (k, v) in vars.iter().take(MAX_ROWS) {
		let hidden = secret(k) && !v.is_empty();
		if let Some(parts) = path_list(v).filter(|_| !hidden) {
			if !pairs.is_empty() {
				out.push(build::kv(std::mem::take(&mut pairs)));
			}
			let items = parts
				.iter()
				.map(|p| Item { label: vec![build::path(*p, None)], ..Item::default() })
				.collect();
			let head = vec![span(k, "strong"), span(format!("  {}", parts.len()), "muted")];
			out.push(build::section(head, vec![build::list(items)]).collapsed(false));
			continue;
		}
		let value = if hidden {
			span(MASK, "muted")
		} else {
			span(v, "")
		};
		pairs.push((vec![span(k, "")], vec![value]));
	}
	if !pairs.is_empty() {
		out.push(build::kv(pairs));
	}
	Some(capped(build::col(out), vars.len()))
}

/// Whether `s` is a shell variable name.
fn ident(s: &str) -> bool {
	s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
		&& s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `KEY=value` lines (`env`, `printenv`); a line that isn't an assignment
/// continues the previous value.
fn assigned(texts: &[&str]) -> Option<Vec<(String, String)>> {
	let mut vars: Vec<(String, String)> = Vec::new();
	for t in texts {
		match t.split_once('=').filter(|(k, _)| ident(k)) {
			Some((k, v)) => vars.push((k.to_owned(), v.to_owned())),
			None if vars.is_empty() && t.is_empty() => {},
			None => {
				let last = vars.last_mut()?;
				last.1.push('\n');
				last.1.push_str(t);
			},
		}
	}
	for (_, v) in &mut vars {
		v.truncate(v.trim_end_matches('\n').len());
	}
	Some(vars)
}

/// The `NAME=value` part of a `declare -x …` / `typeset -x …` / `export …`
/// line.
fn decl(line: &str) -> Option<&str> {
	if let Some(rest) = line.strip_prefix("export ") {
		return Some(rest);
	}
	let rest = line
		.strip_prefix("declare ")
		.or_else(|| line.strip_prefix("typeset "))?;
	let (flags, rest) = rest.split_once(' ')?;
	flags.starts_with('-').then_some(rest)
}

/// `declare -x K="v"` (bash) / `export K=v` (zsh) lines with shell quoting
/// undone; quoted values may span lines.
fn exported(texts: &[&str]) -> Option<Vec<(String, String)>> {
	let mut vars = Vec::new();
	let mut entry = String::new();
	for t in texts {
		if entry.is_empty() {
			if t.is_empty() {
				continue;
			}
		} else {
			entry.push('\n');
		}
		entry.push_str(t);
		let body = decl(&entry)?;
		match body.split_once('=') {
			None => vars.push((body.to_owned(), String::new())),
			Some((k, raw)) => match unquote(raw) {
				Some(v) => vars.push((k.to_owned(), v)),
				None => continue,
			},
		}
		entry.clear();
	}
	vars.retain(|(k, _)| ident(k));
	Some(vars)
}

/// A shell word with its quoting undone (`'…'`, `"…"`, `$'…'`, `\x`), or `None`
/// while a quote is open.
fn unquote(raw: &str) -> Option<String> {
	let mut out = String::with_capacity(raw.len());
	let mut chars = raw.chars();
	while let Some(c) = chars.next() {
		match c {
			'\'' => loop {
				match chars.next()? {
					'\'' => break,
					c => out.push(c),
				}
			},
			'"' => loop {
				match chars.next()? {
					'"' => break,
					'\\' => {
						let n = chars.next()?;
						if !matches!(n, '"' | '\\' | '$' | '`') {
							out.push('\\');
						}
						out.push(n);
					},
					c => out.push(c),
				}
			},
			'$' if chars.as_str().starts_with('\'') => {
				chars.next();
				loop {
					match chars.next()? {
						'\'' => break,
						'\\' => out.push(match chars.next()? {
							'n' => '\n',
							't' => '\t',
							'r' => '\r',
							'e' | 'E' => '\x1b',
							c => c,
						}),
						c => out.push(c),
					}
				}
			},
			'\\' => out.push(chars.next()?),
			c => out.push(c),
		}
	}
	Some(out)
}

/// Whether a variable name looks like it holds a credential (`GITHUB_TOKEN`,
/// `AWS_SECRET_ACCESS_KEY`).
fn secret(key: &str) -> bool {
	key.to_ascii_uppercase()
		.split(|c: char| !c.is_ascii_alphanumeric())
		.any(|w| SECRETS.iter().any(|s| w.ends_with(s)))
}

/// The entries of a `PATH`-like value: `:`-separated, every entry a path.
fn path_list(v: &str) -> Option<Vec<&str>> {
	if !v.contains(':') || !v.contains('/') || v.contains("://") {
		return None;
	}
	let parts: Vec<&str> = v.split(':').filter(|p| !p.is_empty()).collect();
	(!parts.is_empty() && parts.iter().all(|p| p.starts_with(['/', '~', '.']))).then_some(parts)
}

// ── sockets ─────────────────────────────────────────────────────────────────

/// One socket row of `lsof`, `netstat` or `ss`.
struct Sock {
	proto:   String,
	local:   String,
	remote:  String,
	state:   String,
	/// Process name and pid.
	process: Option<(String, String)>,
}

/// `sys.sockets`: a socket table with a state summary.
fn sockets(lines: &[OutputLine], _: Option<i32>, ctx: &Ctx) -> Option<Node> {
	let texts = filled(lines);
	let socks = match ctx.program.as_str() {
		"lsof" => lsof(&texts)?,
		"netstat" => netstat(&texts)?,
		_ => ss(&texts, &ctx.args)?,
	};
	if socks.is_empty() {
		return None;
	}
	let mut counts: Vec<(&str, usize)> = Vec::new();
	for s in socks.iter().filter(|s| !s.state.is_empty()) {
		match counts.iter_mut().find(|c| c.0 == s.state) {
			Some(c) => c.1 += 1,
			None => counts.push((s.state.as_str(), 1)),
		}
	}
	let procs = socks.iter().any(|s| s.process.is_some());
	let mut cols = vec![
		Col { priority: 1, ..Col::new("proto", stencil_i18n::tr!("system.proto")) },
		Col {
			priority: 3,
			grow: 1.0,
			truncate: Truncate::Start,
			..Col::new("local", stencil_i18n::tr!("system.local"))
		},
		Col {
			priority: 2,
			grow: 1.0,
			truncate: Truncate::Start,
			..Col::new("remote", stencil_i18n::tr!("system.remote"))
		},
		Col { priority: 3, ..Col::new("state", stencil_i18n::tr!("system.state")) },
	];
	if procs {
		cols.push(Col { priority: 2, ..Col::new("process", stencil_i18n::tr!("system.process")) });
	}
	let rows = socks
		.iter()
		.take(MAX_ROWS)
		.map(|s| {
			let tone = state_tone(&s.state);
			let mut row = vec![
				vec![span(&s.proto, "muted")],
				vec![span(&s.local, "")],
				vec![span(&s.remote, "")],
				vec![span(&s.state, if tone == "neutral" { "" } else { tone })],
			];
			if procs {
				row.push(s.process.as_ref().map_or_default(|(name, pid)| {
					vec![span(name, ""), span(format!(" {pid}"), "muted")]
				}));
			}
			row
		})
		.collect();
	let mut out = Vec::new();
	if !counts.is_empty() {
		let badges = counts
			.iter()
			.map(|(st, n)| build::badge(format!("{st} {n}"), state_tone(st)))
			.collect();
		out.push(build::row(badges).prop("wrap", true));
	}
	out.push(build::table(cols, rows));
	if socks.len() > MAX_ROWS {
		out.push(build::overflow(socks.len() - MAX_ROWS));
	}
	Some(build::col(out))
}

/// Tone of a TCP state: listening accent, established success, closing states
/// muted or warning.
fn state_tone(state: &str) -> &'static str {
	match state.to_ascii_uppercase().replace('-', "_").as_str() {
		"LISTEN" => "accent",
		"ESTABLISHED" | "ESTAB" => "success",
		"TIME_WAIT" | "UNCONN" | "CLOSED" | "CLOSE" => "muted",
		"CLOSE_WAIT" | "FIN_WAIT_1" | "FIN_WAIT1" | "FIN_WAIT_2" | "FIN_WAIT2" | "LAST_ACK"
		| "CLOSING" => "warning",
		"SYN_SENT" | "SYN_RECV" | "SYN_RCVD" | "SYN_RECEIVED" => "info",
		_ => "neutral",
	}
}

/// Whether a word is a socket state (`LISTEN`, `TIME_WAIT`, `CLOSE-WAIT`).
fn is_state(s: &str) -> bool {
	s.len() >= 3
		&& s.starts_with(|c: char| c.is_ascii_uppercase())
		&& s
			.chars()
			.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// `name` and pid of a `netstat` process cell: `bun:25962` (macOS `-v`) or
/// `612/systemd-resolve` (Linux `-p`).
fn net_process(cell: &str) -> Option<(String, String)> {
	let numeric = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
	if let Some((name, pid)) = cell.rsplit_once(':').filter(|(_, p)| numeric(p)) {
		return Some((name.to_owned(), pid.to_owned()));
	}
	let (pid, name) = cell.split_once('/').filter(|(p, _)| numeric(p))?;
	Some((name.to_owned(), pid.to_owned()))
}

/// `lsof -i`: `COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME`, NAME being
/// `local->remote (STATE)`.
fn lsof(texts: &[&str]) -> Option<Vec<Sock>> {
	let (head, body) = texts.split_first()?;
	let names: Vec<&str> = head.split_whitespace().collect();
	let at = |n: &str| names.iter().position(|h| *h == n);
	let (cmd, pid, kind, node, name) =
		(at("COMMAND")?, at("PID")?, at("TYPE")?, at("NODE")?, at("NAME")?);
	Some(
		body
			.iter()
			.filter_map(|line| {
				let f = spread(line, &words(line), names.len(), name)?;
				let (addr, state) = match f[name].rsplit_once(" (") {
					Some((a, s)) => (a, s.trim_end_matches(')')),
					None => (f[name], ""),
				};
				let (local, remote) = addr.split_once("->").unwrap_or((addr, ""));
				let v = match f[kind] {
					"IPv4" => "4",
					"IPv6" => "6",
					_ => "",
				};
				Some(Sock {
					proto:   format!("{}{v}", f[node]),
					local:   local.to_owned(),
					remote:  remote.to_owned(),
					state:   state.to_owned(),
					process: Some((f[cmd].to_owned(), f[pid].to_owned())),
				})
			})
			.collect(),
	)
}

/// `netstat`: the rows of its "Active Internet connections" sections (macOS
/// `-an`/`-anv`, Linux `-tlnp`).
fn netstat(texts: &[&str]) -> Option<Vec<Sock>> {
	struct Head {
		n:       usize,
		proto:   usize,
		local:   usize,
		remote:  usize,
		state:   Option<usize>,
		process: Option<usize>,
	}
	let mut socks = Vec::new();
	let mut inet = false;
	let mut head: Option<Head> = None;
	for line in texts {
		if line.starts_with("Active ") {
			inet = line.contains("Internet connections") && !line.contains("Multipath");
			head = None;
			continue;
		}
		if !inet {
			continue;
		}
		if line.starts_with("Proto") {
			let norm = line
				.replace("Local Address", "Local")
				.replace("Foreign Address", "Foreign")
				.replace("PID/Program name", "PID/Program");
			let names: Vec<&str> = norm.split_whitespace().collect();
			let at = |n: &str| names.iter().position(|h| *h == n);
			head = Some(Head {
				n:       names.len(),
				proto:   0,
				local:   at("Local")?,
				remote:  at("Foreign")?,
				state:   at("(state)").or_else(|| at("State")),
				process: at("process:pid").or_else(|| at("PID/Program")),
			});
			continue;
		}
		let Some(h) = &head else { continue };
		let mut w = words(line);
		if let Some(si) = h.state
			&& w.get(si).is_none_or(|x| !is_state(x.1))
		{
			w.insert(si.min(w.len()), (0, ""));
		}
		let Some(f) = spread(line, &w, h.n, h.process.unwrap_or(h.n - 1)) else {
			continue;
		};
		if !f[h.proto].starts_with(|c: char| c.is_ascii_alphabetic()) {
			continue;
		}
		socks.push(Sock {
			proto:   f[h.proto].to_owned(),
			local:   f[h.local].to_owned(),
			remote:  f[h.remote].to_owned(),
			state:   h.state.map_or_default(|i| f[i]).to_owned(),
			process: h.process.and_then(|i| net_process(f[i])),
		});
	}
	Some(socks)
}

/// `ss`: `[Netid] State Recv-Q Send-Q Local Peer [Process]`; the protocol comes
/// from Netid or `-t`/`-u`.
fn ss(texts: &[&str], args: &[String]) -> Option<Vec<Sock>> {
	let (head, body) = texts.split_first()?;
	let norm = head
		.replace("Local Address:Port", "Local")
		.replace("Peer Address:Port", "Peer");
	let names: Vec<&str> = norm.split_whitespace().collect();
	let at = |n: &str| names.iter().position(|h| *h == n);
	let (netid, state, local, peer, process) =
		(at("Netid"), at("State")?, at("Local")?, at("Peer")?, at("Process"));
	let tcp = short(args, 't') || args.iter().any(|a| a == "--tcp");
	let udp = short(args, 'u') || args.iter().any(|a| a == "--udp");
	let proto = match (tcp, udp) {
		(true, false) => "tcp",
		(false, true) => "udp",
		_ => "",
	};
	Some(
		body
			.iter()
			.filter_map(|line| {
				let w = words(line);
				let n = if process.is_some() && w.len() < names.len() {
					names.len() - 1
				} else {
					names.len()
				};
				let f = spread(line, &w, n, n - 1)?;
				Some(Sock {
					proto:   netid.map_or(proto, |i| f[i]).to_owned(),
					local:   f[local].to_owned(),
					remote:  f[peer].to_owned(),
					state:   f[state].to_owned(),
					process: process.and_then(|i| f.get(i)).copied().and_then(ss_process),
				})
			})
			.collect(),
	)
}

/// First process of an `ss -p` cell: `users:(("sshd",pid=1021,fd=3))` → `sshd`,
/// `1021`.
fn ss_process(cell: &str) -> Option<(String, String)> {
	let (_, rest) = cell.split_once('"')?;
	let (name, rest) = rest.split_once('"')?;
	let (_, pid) = rest.split_once("pid=")?;
	let pid: String = pid.chars().take_while(char::is_ascii_digit).collect();
	Some((name.to_owned(), pid))
}

// ── load ────────────────────────────────────────────────────────────────────

/// `sys.load`: load averages (`uptime`, `sysctl vm.loadavg`) and memory
/// (`free`, `vm_stat`).
fn load(lines: &[OutputLine], _: Option<i32>, ctx: &Ctx) -> Option<Node> {
	let texts = filled(lines);
	match ctx.program.as_str() {
		"uptime" => uptime(texts.first()?),
		"sysctl" => {
			let t = texts.first()?;
			let inner = t.split_once('{')?.1.split_once('}')?.0;
			Some(loads(averages(inner)?))
		},
		"free" => free(&texts, &ctx.args),
		_ => vm_stat(&texts),
	}
}

/// Three load averages separated by spaces and/or commas.
fn averages(s: &str) -> Option<[f64; 3]> {
	let v: Vec<f64> = s
		.split(|c: char| c == ',' || c.is_whitespace())
		.filter(|w| !w.is_empty())
		.map(str::parse::<f64>)
		.collect::<Result<_, _>>()
		.ok()?;
	v.try_into().ok()
}

/// Meters for the 1/5/15 minute loads (relative to the largest, at least 1) and
/// their sparkline.
fn loads([l1, l5, l15]: [f64; 3]) -> Node {
	let scale = l1.max(l5).max(l15).max(1.0);
	let meters = [("1 min", l1), ("5 min", l5), ("15 min", l15)]
		.into_iter()
		.map(|(n, v)| {
			build::meter(v / scale, vec![span(n, "muted"), span(format!(" {v:.2}"), "num")])
		})
		.collect();
	let series =
		vec![("15 min".to_owned(), l15), ("5 min".to_owned(), l5), ("1 min".to_owned(), l1)];
	build::col(vec![build::row(meters).prop("wrap", true), build::spark(series)])
}

/// `uptime` (macOS and Linux): time, up duration, users and the loads.
fn uptime(line: &str) -> Option<Node> {
	let (before, after) = line.split_once("load average")?;
	let l = averages(after.trim_start_matches('s').trim_start_matches(':'))?;
	let (time, rest) = before.trim().split_once(' ')?;
	let rest = rest.trim().strip_prefix("up")?;
	let parts: Vec<&str> = rest
		.split(',')
		.map(str::trim)
		.filter(|p| !p.is_empty())
		.collect();
	let users = parts
		.iter()
		.find(|p| p.ends_with("user") || p.ends_with("users"));
	let up = parts
		.iter()
		.filter(|p| Some(*p) != users)
		.copied()
		.collect::<Vec<_>>()
		.join(", ");
	let mut items = vec![
		(vec![span(stencil_i18n::tr!("system.time"), "")], vec![span(time, "num")]),
		(vec![span(stencil_i18n::tr!("system.up"), "")], vec![span(up, "")]),
	];
	if let Some(u) = users {
		let n = u.split_whitespace().next().unwrap_or(u);
		items.push((vec![span(stencil_i18n::tr!("system.users"), "")], vec![span(n, "num")]));
	}
	Some(build::col(vec![build::kv(items), loads(l)]))
}

/// `free`: memory as a stacked meter (used, buff/cache), swap as a meter, and
/// the table.
fn free(texts: &[&str], args: &[String]) -> Option<Node> {
	let (head, body) = texts.split_first()?;
	let names: Vec<&str> = head.split_whitespace().collect();
	if !names.contains(&"total") || names.len() + 1 > IDS.len() {
		return None;
	}
	let unit: u64 = if short(args, 'b') {
		1
	} else if short(args, 'g') {
		1 << 30
	} else if short(args, 'm') {
		1 << 20
	} else {
		1 << 10
	};
	let rows: Vec<(&str, Vec<Option<u64>>)> = body
		.iter()
		.filter_map(|t| {
			let mut w = t.split_whitespace();
			let label = w.next()?.strip_suffix(':')?;
			(!label.starts_with("-/+")).then(|| (label, w.map(|v| bytes(v, unit)).collect()))
		})
		.collect();
	let get = |row: &str, col: &str| -> Option<u64> {
		let i = names.iter().position(|n| *n == col)?;
		rows
			.iter()
			.find(|r| r.0 == row)?
			.1
			.get(i)
			.copied()
			.flatten()
	};
	let total = get("Mem", "total").filter(|t| *t > 0)?;
	let used = get("Mem", "used").unwrap_or(0);
	let cache = get("Mem", "buff/cache")
		.or_else(|| {
			Some(get("Mem", "buffers")? + get("Mem", "cached").or_else(|| get("Mem", "cache"))?)
		})
		.unwrap_or(0);
	let share = |v: u64| v as f64 / total as f64;
	let mut out = vec![
		build::meter(share(used), vec![
			span(stencil_i18n::tr!("system.memory"), "strong"),
			span(
				format!(
					"  {} used · {} buff/cache · {} total",
					human(used),
					human(cache),
					human(total)
				),
				"muted",
			),
		])
		.prop(
			"parts",
			json!([
				{"value": share(used), "token": PART_USED, "label": "used"},
				{"value": share(cache), "token": PART_CACHE, "label": "buff/cache"},
			]),
		),
	];
	if let Some(swap) = get("Swap", "total").filter(|t| *t > 0) {
		let swap_used = get("Swap", "used").unwrap_or(0);
		out.push(
			build::meter(swap_used as f64 / swap as f64, vec![
				span(stencil_i18n::tr!("system.swap"), "strong"),
				span(format!("  {} of {}", human(swap_used), human(swap)), "muted"),
			])
			.prop("thresholds", json!({"warn": 0.5, "bad": 0.8})),
		);
	}
	let mut cols = vec![Col::new(IDS[0], "")];
	cols.extend(
		names
			.iter()
			.zip(&IDS[1..])
			.map(|(n, id)| Col { align: Align::End, ..Col::new(id, *n) }),
	);
	let table = rows
		.iter()
		.map(|(label, values)| {
			let mut row = vec![vec![span(*label, "strong")]];
			row.extend((0..names.len()).map(|i| {
				values
					.get(i)
					.copied()
					.flatten()
					.map_or_default(|b| vec![span(human(b), "num")])
			}));
			row
		})
		.collect();
	out.push(build::table(cols, table));
	Some(build::col(out))
}

/// `vm_stat`: page counts converted to sizes (page size from the header), a
/// stacked memory meter, event counters.
fn vm_stat(texts: &[&str]) -> Option<Node> {
	let (head, body) = texts.split_first()?;
	let page: u64 = head
		.split_once("page size of ")?
		.1
		.split_whitespace()
		.next()?
		.parse()
		.ok()?;
	let stats: Vec<(&str, u64)> = body
		.iter()
		.filter_map(|t| {
			let (k, v) = t.rsplit_once(':')?;
			Some((k.trim().trim_matches('"'), v.trim().trim_end_matches('.').parse().ok()?))
		})
		.collect();
	if stats.is_empty() {
		return None;
	}
	let get = |k: &str| {
		stats
			.iter()
			.find(|s| s.0 == k)
			.map_or_default(|s| s.1 * page)
	};
	let items = stats
		.iter()
		.map(|(k, n)| {
			let pages = (k.starts_with("Pages ") || k.ends_with(" pages")) && !VM_EVENTS.contains(k);
			let value = if pages {
				vec![
					span(human(n * page), "num"),
					span(format!("  {}", stencil_i18n::tr!("system.pages", count = *n)), "muted"),
				]
			} else {
				vec![span(grouped(*n), "num")]
			};
			(vec![span(*k, "")], value)
		})
		.collect();
	let wired = get("Pages wired down");
	let active = get("Pages active");
	let compressed = get("Pages occupied by compressor");
	let inactive = get("Pages inactive") + get("Pages speculative");
	let free = get("Pages free");
	let total = wired + active + compressed + inactive + free;
	let mut out = Vec::new();
	if total > 0 {
		let share = |v: u64| v as f64 / total as f64;
		out.push(
			build::meter(share(wired + active + compressed), vec![
				span(stencil_i18n::tr!("system.memory"), "strong"),
				span(
					format!(
						"  {} in use · {} free of {}",
						human(wired + active + compressed),
						human(free),
						human(total)
					),
					"muted",
				),
			])
			.prop(
				"parts",
				json!([
					{"value": share(wired), "token": PART_WIRED, "label": "wired"},
					{"value": share(active), "token": PART_USED, "label": "active"},
					{"value": share(compressed), "token": PART_CACHE, "label": "compressed"},
					{"value": share(inactive), "token": PART_IDLE, "label": "inactive"},
				]),
			),
		);
	}
	out.push(build::kv(items));
	Some(build::col(out))
}

// ── info ────────────────────────────────────────────────────────────────────

/// `sys.info`: `uname -a` fields, or the `Key: value` lines of `sw_vers`,
/// `hostnamectl`, `lsb_release`.
fn info(lines: &[OutputLine], _: Option<i32>, ctx: &Ctx) -> Option<Node> {
	let texts = filled(lines);
	let items: Vec<(String, String)> = if ctx.program == "uname" {
		uname(texts.first()?)?
	} else {
		texts
			.iter()
			.filter_map(|t| t.split_once(':'))
			.map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
			.filter(|(k, _)| !k.is_empty())
			.collect()
	};
	if items.is_empty() {
		return None;
	}
	Some(build::kv(
		items
			.into_iter()
			.map(|(k, v)| (vec![span(k, "")], vec![span(v, "")]))
			.collect(),
	))
}

/// `uname -a`: kernel, host, release, version, machine and (GNU) operating
/// system.
fn uname(line: &str) -> Option<Vec<(String, String)>> {
	let w: Vec<&str> = line.split_whitespace().collect();
	if w.len() < 5 {
		return None;
	}
	let mut end = w.len();
	let named_os = w[end - 1].contains('/')
		|| w[end - 1] == w[0]
		|| matches!(w[end - 1], "Android" | "Cygwin" | "Msys");
	let os = named_os.then(|| {
		end -= 1;
		w[end]
	});
	end -= 1;
	let machine = w[end];
	while end > 4 && (w[end - 1] == machine || w[end - 1] == "unknown") {
		end -= 1;
	}
	let mut items = vec![
		(stencil_i18n::tr!("system.kernel").into_owned(), w[0].to_owned()),
		(stencil_i18n::tr!("system.host").into_owned(), w[1].to_owned()),
		(stencil_i18n::tr!("system.release").into_owned(), w[2].to_owned()),
		(stencil_i18n::tr!("system.version").into_owned(), w[3..end].join(" ")),
		(stencil_i18n::tr!("system.machine").into_owned(), machine.to_owned()),
	];
	if let Some(os) = os {
		items.push(("OS".to_owned(), os.to_owned()));
	}
	Some(items)
}

// ── history ─────────────────────────────────────────────────────────────────

/// `sys.history`: numbered commands (the latest `MAX_ROWS`), timestamps from
/// zsh `-i`/`-f`/`-E`/`-d`/`-D`.
fn history(lines: &[OutputLine], _: Option<i32>, ctx: &Ctx) -> Option<Node> {
	let a = &ctx.args;
	let stamp = if short(a, 'i') || short(a, 'f') || short(a, 'E') {
		2
	} else {
		usize::from(short(a, 'd'))
	} + usize::from(short(a, 'D'));
	let mut entries: Vec<(&str, String, String)> = Vec::new();
	for t in filled(lines) {
		let s = t.trim_start();
		let digits = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
		let rest = s[digits..].trim_start_matches('*');
		if digits == 0 || !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
			let last = entries.last_mut()?;
			last.2.push('\n');
			last.2.push_str(t);
			continue;
		}
		let mut rest = rest;
		let mut when = Vec::new();
		for _ in 0..stamp {
			let (tok, r) = rest.trim_start().split_once(char::is_whitespace)?;
			when.push(tok);
			rest = r;
		}
		entries.push((&s[..digits], when.join(" "), rest.trim_start().to_owned()));
	}
	if entries.is_empty() {
		return None;
	}
	let skip = entries.len().saturating_sub(MAX_ROWS);
	let items = entries[skip..]
		.iter()
		.map(|(n, when, cmd)| Item {
			label: vec![span(cmd, "code")],
			detail: if when.is_empty() {
				Vec::new()
			} else {
				vec![span(when, "muted")]
			},
			value: vec![span(*n, "muted")],
			..Item::default()
		})
		.collect();
	let list = build::list(items);
	Some(if skip > 0 {
		build::col(vec![build::overflow(skip), list])
	} else {
		list
	})
}

// ── cal ─────────────────────────────────────────────────────────────────────

/// `sys.cal`: each month a 7-column grid, today (drawn inverse by `cal`)
/// marked, weekends muted.
fn cal(lines: &[OutputLine], _: Option<i32>, _: &Ctx) -> Option<Node> {
	let mut months = Vec::new();
	let mut i = 0;
	while i < lines.len() {
		let Some(offs) = weekday_row(&lines[i].text) else {
			i += 1;
			continue;
		};
		let header = &lines[i].text;
		let title = lines[..i]
			.iter()
			.rev()
			.map(|l| l.text.as_str())
			.find(|t| !t.trim().is_empty())
			.unwrap_or("");
		let mut weeks: Vec<Vec<Vec<(String, bool)>>> = vec![Vec::new(); offs.len()];
		let mut j = i + 1;
		while j < lines.len()
			&& !lines[j].text.trim().is_empty()
			&& weekday_row(&lines[j].text).is_none()
		{
			for (m, &off) in offs.iter().enumerate() {
				let week: Vec<(String, bool)> = (0..7).map(|d| day(&lines[j], off + 3 * d)).collect();
				if week.iter().any(|d| !d.0.is_empty()) {
					weeks[m].push(week);
				}
			}
			j += 1;
		}
		for (m, &off) in offs.iter().enumerate() {
			let end = offs.get(m + 1).copied().unwrap_or(off + 20);
			let name = title
				.get(byte_at(title, off)..byte_at(title, end))
				.unwrap_or("")
				.trim();
			let heads: Vec<&str> = (0..7).map(|d| slice(header, off + 3 * d, 2)).collect();
			months.push(month(name, &heads, &weeks[m]));
		}
		i = j;
	}
	match months.len() {
		0 => None,
		1 => months.pop(),
		_ => Some(build::row(months).prop("gap", "lg").prop("wrap", true)),
	}
}

/// Char columns where the months of a weekday header row (`Su Mo Tu We Th Fr
/// Sa`, repeated) start.
fn weekday_row(text: &str) -> Option<Vec<usize>> {
	let w = words(text);
	if w.is_empty()
		|| !w.len().is_multiple_of(7)
		|| !w
			.iter()
			.all(|(_, t)| t.chars().count() == 2 && t.chars().all(char::is_alphabetic))
	{
		return None;
	}
	Some(
		w.iter()
			.step_by(7)
			.map(|(b, _)| text[..*b].chars().count())
			.collect(),
	)
}

/// `len` chars of `s` from char column `col`, trimmed.
fn slice(s: &str, col: usize, len: usize) -> &str {
	s[byte_at(s, col)..byte_at(s, col + len)].trim()
}

/// The day at char column `col` of a calendar line and whether it is drawn
/// inverse (today).
fn day(line: &OutputLine, col: usize) -> (String, bool) {
	let (from, to) = (byte_at(&line.text, col), byte_at(&line.text, col + 2));
	let text = line.text[from..to].trim();
	let today = !text.is_empty()
		&& line
			.styles
			.iter()
			.any(|(r, pen)| pen.attrs.contains(Attrs::INVERSE) && r.start < to && r.end > from);
	(text.to_owned(), today)
}

/// A month section: its title and a weekday table.
fn month(title: &str, heads: &[&str], weeks: &[Vec<(String, bool)>]) -> Node {
	let weekend = |d: usize| {
		if heads.first().is_some_and(|h| h.starts_with('M')) {
			d >= 5
		} else {
			d == 0 || d == 6
		}
	};
	let cols = heads
		.iter()
		.zip(DAYS)
		.map(|(h, id)| Col { align: Align::End, ..Col::new(id, *h) })
		.collect();
	let rows = weeks
		.iter()
		.map(|week| {
			week
				.iter()
				.enumerate()
				.map(|(d, (n, today))| match (n.is_empty(), today) {
					(true, _) => Vec::new(),
					(false, true) => vec![span(n, "accent strong")],
					(false, false) => vec![span(n, if weekend(d) { "muted" } else { "" })],
				})
				.collect()
		})
		.collect();
	build::section(vec![span(title, "strong")], vec![build::table(cols, rows)])
}

// ── brew ────────────────────────────────────────────────────────────────────

/// `sys.brew`: formula/cask grids (`list`, `search`), the outdated table, info
/// cards and install steps.
fn brew(lines: &[OutputLine], status: Option<i32>, ctx: &Ctx) -> Option<Node> {
	let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
	let texts = &texts[preamble(&texts)..];
	let sub = ctx
		.args
		.iter()
		.find(|a| !a.starts_with('-'))
		.map_or_default(String::as_str);
	match sub {
		"list" | "ls" if ctx.args.iter().any(|a| a == "--versions") => brew_versions(texts),
		"list" | "ls" | "search" => brew_names(texts),
		"outdated" => brew_outdated(texts),
		"info" | "abv" => brew_info(texts),
		_ => brew_steps(texts, status),
	}
}

/// Lines of Homebrew's auto-update preamble (`==> Auto-updating Homebrew...`
/// through its new/outdated lists).
fn preamble(texts: &[&str]) -> usize {
	if !texts
		.first()
		.is_some_and(|t| t.starts_with("==> Auto-updat") || t.starts_with("==> Updating Homebrew"))
	{
		return 0;
	}
	let mut listing = false;
	for (i, t) in texts.iter().enumerate().skip(1) {
		if let Some(title) = t.strip_prefix("==> ") {
			listing = ["New ", "Outdated ", "Renamed ", "Deleted ", "Modified "]
				.iter()
				.any(|p| title.starts_with(p));
			if listing || title.starts_with("Auto-updat") || title.starts_with("Updat") {
				continue;
			}
			return i;
		}
		if t.is_empty() {
			listing = false;
			continue;
		}
		let hint = [
			"Adjust how often",
			"`$HOMEBREW",
			"Updated ",
			"Already up-to-date",
			"You have ",
			"You can upgrade",
			"or list them",
		]
		.iter()
		.any(|p| t.starts_with(p));
		if !(listing || hint) {
			return i;
		}
	}
	texts.len()
}

/// Names laid out in columns (`ls -C` style, column-major) in reading order.
fn column_major<'a>(block: &[&'a str]) -> Vec<&'a str> {
	let mut words: Vec<(usize, &'a str)> = block.iter().flat_map(|&l| words(l)).collect();
	// Stable: a column's names keep the order of their rows.
	words.sort_by_key(|&(start, _)| start);
	words.into_iter().map(|(_, word)| word).collect()
}

/// A wrapping grid of name chips.
fn grid(names: &[&str]) -> Node {
	let chips = names
		.iter()
		.take(MAX_ROWS)
		.map(|n| {
			build::row(vec![build::icon("box"), build::text(vec![span(*n, "")])])
				.prop("gap", "xs")
				.prop("align", "center")
		})
		.collect();
	capped(build::row(chips).prop("wrap", true).prop("gap", "md"), names.len())
}

/// `brew list` / `brew search`: names under `==> Formulae` / `==> Casks`. A
/// `Warning:` or `Error:` and the lines after it, up to a blank line or a
/// section, are brew's message (a tap's deprecation and where to report
/// it), shown as text above the names.
fn brew_names(texts: &[&str]) -> Option<Node> {
	let mut groups: Vec<(Option<&str>, Vec<&str>)> = vec![(None, Vec::new())];
	let mut block: Vec<&str> = Vec::new();
	let mut notes: Vec<&str> = Vec::new();
	let mut in_note = false;
	for &t in texts {
		if let Some(h) = t.strip_prefix("==> ") {
			in_note = false;
			flush(&mut groups, &mut block);
			groups.push((Some(h), Vec::new()));
		} else if t.trim().is_empty() {
			in_note = false;
			flush(&mut groups, &mut block);
		} else if in_note || t.starts_with("Warning:") || t.starts_with("Error:") {
			in_note = true;
			notes.push(t.trim());
		} else {
			block.push(t);
		}
	}
	flush(&mut groups, &mut block);
	groups.retain(|g| !g.1.is_empty());
	let names = brew_groups(&groups)?;
	if notes.is_empty() {
		return Some(names);
	}
	let mut rows: Vec<Node> = notes
		.iter()
		.map(|n| build::text(vec![span(*n, "muted")]))
		.collect();
	rows.push(names);
	Some(build::col(rows))
}

/// The name groups [`brew_names`] read, or `None` when none has a name.
fn brew_groups(groups: &[(Option<&str>, Vec<&str>)]) -> Option<Node> {
	match groups {
		[] => None,
		[(None, names)] => Some(grid(names)),
		_ => Some(build::col(
			groups
				.iter()
				.map(|(h, names)| {
					let head = vec![
						span(
							h.map_or_else(
								|| stencil_i18n::tr!("system.formulae"),
								std::borrow::Cow::Borrowed,
							),
							"strong",
						),
						span(format!("  {}", names.len()), "muted"),
					];
					build::section(head, vec![grid(names)])
				})
				.collect(),
		)),
	}
}

/// Moves the names of a finished column block into the last group.
fn flush<'a>(groups: &mut [(Option<&'a str>, Vec<&'a str>)], block: &mut Vec<&'a str>) {
	if let Some(g) = groups.last_mut() {
		g.1.extend(column_major(block));
	}
	block.clear();
}

/// `brew list --versions`: `name 1.2 1.3` rows.
fn brew_versions(texts: &[&str]) -> Option<Node> {
	let rows: Vec<Vec<Vec<Span>>> = texts
		.iter()
		.filter_map(|t| t.split_once(' '))
		.take(MAX_ROWS)
		.map(|(name, versions)| vec![vec![span(name, "strong")], vec![span(versions.trim(), "num")]])
		.collect();
	if rows.is_empty() {
		return None;
	}
	let cols =
		vec![Col { priority: 3, ..Col::new("name", stencil_i18n::tr!("system.name")) }, Col {
			grow: 1.0,
			..Col::new("versions", stencil_i18n::tr!("system.versions"))
		}];
	Some(capped(build::table(cols, rows), texts.len()))
}

/// One `brew outdated` line: `name (cur) < new`, `name (cur) != new`, `name cur
/// -> new`, or a bare name.
fn outdated_row(t: &str) -> Option<(&str, Option<&str>, Option<&str>)> {
	if let Some((name, rest)) = t.split_once(" (") {
		let (cur, rest) = rest.split_once(')')?;
		let rest = rest.trim();
		let new = rest
			.strip_prefix("< ")
			.or_else(|| rest.strip_prefix("!= "))?;
		return Some((name, Some(cur), Some(new.trim())));
	}
	match t.split_whitespace().collect::<Vec<_>>().as_slice() {
		[name] => Some((*name, None, None)),
		[name, cur, "->" | "<" | "!=", new] => Some((*name, Some(*cur), Some(*new))),
		_ => None,
	}
}

/// `brew outdated`: name, installed and latest versions; warnings above.
fn brew_outdated(texts: &[&str]) -> Option<Node> {
	let mut warnings = Vec::new();
	let mut rows = Vec::new();
	for t in texts.iter().map(|t| t.trim()) {
		if let Some(w) = t.strip_prefix("Warning: ") {
			warnings.push(build::text(vec![span(w, "warning")]));
		} else if !(t.is_empty() || t.starts_with("==> ") || t.starts_with("Error:")) {
			rows.push(outdated_row(t)?);
		}
	}
	if rows.is_empty() {
		return None;
	}
	let versions = rows.iter().any(|r| r.1.is_some());
	let mut cols =
		vec![Col { priority: 3, grow: 1.0, ..Col::new("name", stencil_i18n::tr!("system.name")) }];
	if versions {
		cols.push(Col { priority: 1, ..Col::new("current", stencil_i18n::tr!("system.installed")) });
		cols.push(Col { priority: 2, ..Col::new("latest", stencil_i18n::tr!("system.latest")) });
	}
	let total = rows.len();
	let rows = rows
		.into_iter()
		.take(MAX_ROWS)
		.map(|(name, cur, new)| {
			let mut row = vec![vec![span(name, "strong")]];
			if versions {
				row.push(cur.map_or_default(|c| vec![span(c, "muted")]));
				row.push(new.map_or_default(|n| vec![span(n, "success")]));
			}
			row
		})
		.collect();
	let table = capped(build::table(cols, rows), total);
	Some(if warnings.is_empty() {
		table
	} else {
		build::col(vec![build::lines(warnings), table])
	})
}

/// Nodes of a card body, consecutive key/value lines gathered into one `kv`.
#[derive(Default)]
struct Body {
	nodes: Vec<Node>,
	pairs: Vec<(Vec<Span>, Vec<Span>)>,
}

impl Body {
	/// Adds a key/value line.
	fn pair(&mut self, k: &str, v: Vec<Span>) {
		self.pairs.push((vec![span(k, "")], v));
	}

	/// Adds a node after the pending pairs.
	fn node(&mut self, n: Node) {
		self.flush();
		self.nodes.push(n);
	}

	/// Moves the pending pairs into a `kv` node.
	fn flush(&mut self) {
		if !self.pairs.is_empty() {
			self.nodes.push(build::kv(std::mem::take(&mut self.pairs)));
		}
	}

	/// The finished nodes.
	fn done(mut self) -> Vec<Node> {
		self.flush();
		self.nodes
	}
}

/// A `Key: value` line (`License: MIT`, `Required (2): pcre2, gettext`).
fn kv_line(t: &str) -> Option<(&str, &str)> {
	let (k, v) = t.split_once(": ")?;
	(k.len() <= 40
		&& k.starts_with(|c: char| c.is_alphabetic())
		&& !k.contains("://")
		&& k.split_whitespace().count() <= 4)
		.then_some((k, v.trim()))
}

/// A value's spans: a link when it is a URL.
fn value(v: &str) -> Vec<Span> {
	if v.starts_with("https://") || v.starts_with("http://") {
		vec![build::link(v, v, "link")]
	} else {
		vec![span(v, "")]
	}
}

/// `brew info`: a card per formula or cask (`==> name: version`), its `==>
/// Section`s as kv and text.
fn brew_info(texts: &[&str]) -> Option<Node> {
	let mut cards = Vec::new();
	let mut head: Option<Vec<Span>> = None;
	let mut body = Body::default();
	let mut section: Option<(String, Body)> = None;
	let close = |body: &mut Body, section: &mut Option<(String, Body)>| {
		if let Some((title, b)) = section.take() {
			body.node(build::section(vec![span(title, "strong")], b.done()));
		}
	};
	for t in texts {
		if let Some(title) = t.strip_prefix("==> ") {
			close(&mut body, &mut section);
			if let Some((name, ver)) = title.split_once(": ").filter(|(n, _)| !n.contains(' ')) {
				if let Some(h) = head.take() {
					cards.push(build::card(h, std::mem::take(&mut body).done()));
				}
				head = Some(vec![span(name, "strong"), span(format!("  {ver}"), "muted")]);
			} else if head.is_some() {
				section = Some((title.to_owned(), Body::default()));
			}
			continue;
		}
		if head.is_none() || t.trim().is_empty() {
			continue;
		}
		match &mut section {
			Some((title, b)) => {
				let indented = t.starts_with(char::is_whitespace);
				if let Some(last) = b.pairs.last_mut().filter(|p| indented && p.1.is_empty()) {
					last.1 = vec![span(t.trim(), "")];
				} else if title.as_str() != "Caveats" && t.starts_with("--") {
					b.pair(t.trim(), Vec::new());
				} else if let Some((k, v)) = kv_line(t).filter(|_| title.as_str() != "Caveats") {
					b.pair(k, value(v));
				} else {
					b.node(build::text(vec![span(t.trim(), "")]));
				}
			},
			None => {
				if t.starts_with("Installed") {
					body.node(build::badge(*t, "success"));
				} else if t.starts_with("Not installed") {
					body.node(build::badge(*t, "muted"));
				} else if t.starts_with("https://") || t.starts_with("http://") {
					body.node(build::text(value(t.trim())));
				} else if let Some((k, v)) = kv_line(t) {
					body.pair(k, value(v));
				} else {
					body.node(build::text(vec![span(t.trim(), "")]));
				}
			},
		}
	}
	close(&mut body, &mut section);
	cards.push(build::card(head?, body.done()));
	Some(if cards.len() == 1 {
		cards.remove(0)
	} else {
		build::col(cards)
	})
}

/// `brew install` / `upgrade`: `==>` steps, the 🍺 result, warnings and errors;
/// the running step pending.
fn brew_steps(texts: &[&str], status: Option<i32>) -> Option<Node> {
	let mut items: Vec<Item> = Vec::new();
	for t in texts {
		let s = t.trim();
		if s.is_empty()
			|| s.starts_with('#')
			|| s.starts_with("Disable this behaviour")
			|| s.starts_with("Hide these hints")
		{
			continue;
		}
		let item = |label: Vec<Span>, tone| Item { label, tone, ..Item::default() };
		if let Some(step) = s.strip_prefix("==> ") {
			items.push(item(vec![span(step, "")], None));
		} else if let Some(done) = s.strip_prefix('🍺') {
			let done = done.trim();
			let (path, detail) = done.split_once(": ").unwrap_or((done, ""));
			items.push(Item {
				detail: vec![span(detail, "muted")],
				..item(vec![build::path(path, None)], Some("success"))
			});
		} else if let Some(w) = s.strip_prefix("Warning: ") {
			items.push(item(vec![span(w, "")], Some("warning")));
		} else if let Some(e) = s.strip_prefix("Error: ") {
			items.push(item(vec![span(e, "")], Some("error")));
		} else if let Some(last) = items.last_mut() {
			last.detail = vec![span(s, "muted")];
		}
	}
	if status.is_none()
		&& let Some(last) = items.last_mut().filter(|i| i.tone.is_none())
	{
		last.tone = Some("pending");
	}
	if items.is_empty() {
		return None;
	}
	let total = items.len();
	items.truncate(MAX_ROWS);
	Some(capped(build::list(items), total))
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use serde_json::Value;
	use stencil_term::Invocation;

	use super::*;
	use crate::testing::{self, find};

	/// The final view of `line` over `output`.
	fn run(line: &str, output: &str) -> Node {
		let inv = Invocation { line, typed: line, cwd: Some(Path::new("/tmp")) };
		let cmd = Command::parse(&inv).expect("simple command");
		testing::view(open(&cmd).expect("recognized"), output, 0).expect("a view")
	}

	/// All span texts under `node`, concatenated.
	fn text(node: &Value) -> String {
		match node {
			Value::Object(o) => {
				let own = o
					.get("t")
					.and_then(Value::as_str)
					.unwrap_or_default()
					.to_owned();
				o.iter()
					.filter(|(k, _)| *k != "t")
					.fold(own, |acc, (_, v)| acc + &text(v))
			},
			Value::Array(a) => a.iter().map(text).collect(),
			_ => String::new(),
		}
	}

	/// Rows of the first table in `node`.
	fn rows(node: &Node) -> &Vec<Value> {
		find(node, "table")[0]["p"]["rows"]
			.as_array()
			.expect("rows")
	}

	/// Text and style of the cell of `row` in the column headed `head`.
	fn cell<'a>(node: &'a Node, row: usize, head: &str) -> (String, &'a str) {
		let table = find(node, "table")[0];
		let cols = table["p"]["cols"].as_array().expect("cols");
		let id = cols.iter().find(|c| c["head"] == head).expect("column")["id"]
			.as_str()
			.expect("id");
		let spans = &table["p"]["rows"][row]["cells"][id];
		(
			text(spans),
			spans[spans.as_array().map_or(0, |a| a.len().saturating_sub(1))]["s"]
				.as_str()
				.unwrap_or(""),
		)
	}

	#[test]
	fn ps_aux_keeps_commands_with_spaces_whole() {
		let out = include_str!("../tests/fixtures/system/ps_aux.txt");
		let v = run("ps aux", out);
		assert_eq!(rows(&v).len(), out.lines().count() - 1);
		assert!(cell(&v, 0, "COMMAND").0.starts_with(
			"/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework"
		));
		assert_eq!(
			cell(&v, 11, "COMMAND").0,
			"bun --preload /work/pi/packages/coding-agent/scripts/omp.ts \
			 /work/pi/packages/coding-agent/scripts/../sr"
		);
		assert_eq!(cell(&v, 0, "RSS").0, "881 MiB");
		assert_eq!(cell(&v, 0, "%CPU"), ("0.5".to_owned(), "num"));
	}

	#[test]
	fn ps_o_tones_cpu_and_memory_by_threshold() {
		let v = run(
			"ps -o pid,user,%cpu,%mem,rss,vsz,args",
			include_str!("../tests/fixtures/system/ps_o.txt"),
		);
		assert_eq!(cell(&v, 1, "%CPU").1, "num error");
		assert_eq!(cell(&v, 2, "%CPU").1, "num warning");
		assert_eq!(cell(&v, 1, "%MEM").1, "num");
		assert_eq!(cell(&v, 2, "%MEM").1, "num warning");
		assert_eq!(
			cell(&v, 1, "ARGS").0,
			"/opt/homebrew/bin/python3 -u /var/folders/06/T/runner.py --mode fast"
		);
		// %CPU has a meter beside it, tinted by the same thresholds; %MEM stays a
		// number.
		let ids: Vec<&str> = find(&v, "table")[0]["p"]["cols"]
			.as_array()
			.unwrap()
			.iter()
			.filter_map(|c| c["id"].as_str())
			.collect();
		assert_eq!(&ids[2..5], ["c2", "cpu_meter", "c3"]);
		let cpu = &rows(&v)[1]["cells"]["cpu_meter"]["meter"];
		let pct: f64 = cell(&v, 1, "%CPU").0.parse().unwrap();
		assert!((cpu["value"].as_f64().unwrap() - (pct / 100.0).min(1.0)).abs() < 1e-9);
		assert_eq!(cpu["thresholds"], json!({ "warn": 0.5, "bad": 0.9 }));
		let v = run("ps -ef", include_str!("../tests/fixtures/system/ps_ef.txt"));
		assert_eq!(cell(&v, 4, "CMD").0, "/usr/libexec/UserEventAgent (Aqua)");
	}

	#[test]
	fn pgrep_needs_names_and_reads_full_lines() {
		assert_eq!(testing::recognize("pgrep zsh").as_deref(), None);
		let v = run("pgrep -a zsh", include_str!("../tests/fixtures/system/pgrep_a.txt"));
		assert_eq!(cell(&v, 0, "COMMAND").0, "/bin/zsh --login");
		let v = run("pgrep -l zsh", include_str!("../tests/fixtures/system/pgrep_l.txt"));
		assert_eq!(cell(&v, 2, "PID").0, "4730");
	}

	#[test]
	fn df_tones_capacity_and_keeps_spaced_names() {
		let v = run("df -h", include_str!("../tests/fixtures/system/df_h.txt"));
		assert_eq!(cell(&v, 1, "Capacity"), ("100%".to_owned(), "num error"));
		assert_eq!(cell(&v, 8, "Capacity"), ("63%".to_owned(), "num"));
		// The usage meter sits right after the capacity; inode percentages get
		// none.
		let cols = find(&v, "table")[0]["p"]["cols"]
			.as_array()
			.unwrap()
			.clone();
		let at = cols.iter().position(|c| c["head"] == "Capacity").unwrap();
		assert_eq!(cols[at + 1]["id"], "meter");
		assert_eq!(cols.iter().filter(|c| c["id"] == "meter").count(), 1);
		let meter = &rows(&v)[8]["cells"]["meter"]["meter"];
		assert!((meter["value"].as_f64().unwrap() - 0.63).abs() < 1e-9);
		assert_eq!(meter["thresholds"], json!({ "warn": 0.8, "bad": 0.9 }));
		assert_eq!(cell(&v, 11, "Filesystem").0, "map auto_home");
		assert_eq!(
			cell(&v, 11, "Mounted on").0,
			"/System/Volumes/Data/home",
			"cells after the meter stay in their columns"
		);
		assert_eq!(cell(&v, 0, "Size").0, "1.8 TiB");
		let v = run("df -h", include_str!("../tests/fixtures/system/df_linux.txt"));
		assert_eq!(cell(&v, 2, "Use%").1, "num error");
		assert_eq!(cell(&v, 5, "Use%").1, "num warning");
		assert_eq!(
			rows(&v)[2]["cells"]["meter"]["meter"]["value"]
				.as_f64()
				.map(|u| u >= 0.9),
			Some(true)
		);
		assert_eq!(cell(&v, 5, "Mounted on").0, "/mnt/My Backups");
	}

	#[test]
	fn env_sorts_masks_secrets_and_splits_paths() {
		let v = run("env", include_str!("../tests/fixtures/system/env.txt"));
		let all = text(&v);
		for secret in ["gt_0123456789abcdef", "hunter2", "sk-test-", "EXAMPLEKEY"] {
			assert!(!all.contains(secret), "{secret} leaked");
		}
		let kvs = find(&v, "kv");
		let keys: Vec<String> = kvs
			.iter()
			.flat_map(|kv| {
				kv["p"]["items"]
					.as_array()
					.unwrap()
					.iter()
					.map(|i| text(&i["k"]))
			})
			.collect();
		let mut sorted = keys.clone();
		sorted.sort();
		assert_eq!(keys, sorted);
		let item = kvs
			.iter()
			.flat_map(|kv| kv["p"]["items"].as_array().unwrap())
			.find(|i| text(&i["k"]) == "GITEA_TOKEN")
			.unwrap();
		assert_eq!(text(&item["v"]), MASK);
		let greeting = kvs
			.iter()
			.flat_map(|kv| kv["p"]["items"].as_array().unwrap())
			.find(|i| text(&i["k"]) == "GREETING")
			.unwrap();
		assert_eq!(text(&greeting["v"]), "hello\nworld");
		let path = find(&v, "section")
			.into_iter()
			.find(|s| text(&s["p"]["head"]).starts_with("PATH"))
			.expect("PATH section");
		assert_eq!(find(path, "item").len(), 8);
		assert!(
			find(&v, "section")
				.iter()
				.all(|s| !text(&s["p"]["head"]).starts_with("TMPDIR"))
		);
	}

	#[test]
	fn export_p_undoes_bash_and_zsh_quoting() {
		let v = run("export -p", include_str!("../tests/fixtures/system/export_p_bash.txt"));
		let all = text(&v);
		assert!(all.contains("say \"hi\" for $5"));
		assert!(!all.contains("ghp_example"));
		assert!(all.contains("OLDPWD"));
		let v = run("export -p", include_str!("../tests/fixtures/system/export_p_zsh.txt"));
		let all = text(&v);
		assert!(all.contains("it's"));
		assert!(all.contains("-R --mouse"));
		assert!(!all.contains("npm_example"));
	}

	#[test]
	fn netstat_states_get_tones_and_unix_sockets_are_left_out() {
		let v = run("netstat -an", include_str!("../tests/fixtures/system/netstat_an.txt"));
		assert_eq!(rows(&v).len(), 18);
		assert_eq!(cell(&v, 0, "State"), ("ESTABLISHED".to_owned(), "success"));
		assert_eq!(cell(&v, 6, "State"), ("LISTEN".to_owned(), "accent"));
		assert_eq!(cell(&v, 11, "State"), ("TIME_WAIT".to_owned(), "muted"));
		assert_eq!(cell(&v, 13, "State"), ("CLOSE_WAIT".to_owned(), "warning"));
		assert_eq!(cell(&v, 15, "State").0, "");
		assert_eq!(cell(&v, 15, "Local").0, "*.41641");
		let badges: Vec<&str> = find(&v, "badge")
			.iter()
			.filter_map(|b| b["p"]["text"].as_str())
			.collect();
		assert!(badges.iter().any(|b| b.contains("LISTEN 5")), "{badges:?}");
		assert_eq!(testing::recognize("netstat -rn").as_deref(), None);
	}

	#[test]
	fn netstat_processes_on_macos_and_linux() {
		let v = run("netstat -anv", include_str!("../tests/fixtures/system/netstat_anv.txt"));
		assert_eq!(cell(&v, 1, "Process").0, "Google Drive 1001");
		assert_eq!(cell(&v, 6, "Process").0, "io.tailscale.ipn 1044");
		assert_eq!(cell(&v, 6, "State").0, "");
		let v = run("netstat -tlnp", include_str!("../tests/fixtures/system/netstat_tlnp.txt"));
		assert_eq!(cell(&v, 3, "Proto").0, "udp");
		assert_eq!(cell(&v, 3, "State").0, "");
		assert_eq!(cell(&v, 3, "Process").0, "systemd-resolve 612");
	}

	#[test]
	fn ss_and_lsof_sockets() {
		let v = run("ss -tunap", include_str!("../tests/fixtures/system/ss_tunap.txt"));
		assert_eq!(cell(&v, 0, "Proto").0, "udp");
		assert_eq!(cell(&v, 2, "State").1, "success");
		assert_eq!(cell(&v, 3, "State").1, "muted");
		assert_eq!(cell(&v, 3, "Process").0, "");
		assert_eq!(cell(&v, 4, "State").1, "warning");
		let v = run("ss -tlnp", include_str!("../tests/fixtures/system/ss_tlnp.txt"));
		assert_eq!(cell(&v, 2, "Proto").0, "tcp");
		assert_eq!(cell(&v, 2, "Process").0, "redis-server 1188");
		let v = run("lsof -i -P -n", include_str!("../tests/fixtures/system/lsof_i.txt"));
		assert_eq!(rows(&v).len(), 14);
		assert_eq!(cell(&v, 8, "Remote").0, "192.168.10.173:49153");
		assert_eq!(cell(&v, 8, "State").1, "success");
		assert_eq!(cell(&v, 9, "Proto").0, "UDP4");
		assert_eq!(testing::recognize("lsof +D /tmp").as_deref(), None);
	}

	#[test]
	fn uptime_loads_are_relative_to_the_largest() {
		let v = run("uptime", include_str!("../tests/fixtures/system/uptime_mac.txt"));
		let all = text(&v);
		assert!(all.contains("2 days, 6:01"));
		assert!(all.contains("5.41"));
		assert_eq!(find(&v, "meter").len(), 3);
		let v = run("uptime", include_str!("../tests/fixtures/system/uptime_linux.txt"));
		let meters = find(&v, "meter");
		assert_eq!(meters[2]["p"]["value"], 1.0);
		assert!((meters[0]["p"]["value"].as_f64().unwrap() - 0.52 / 1.59).abs() < 1e-9);
	}

	#[test]
	fn free_and_vm_stat_convert_units() {
		let v = run("free -h", include_str!("../tests/fixtures/system/free_h.txt"));
		let mem = find(&v, "meter")[0];
		let parts = mem["p"]["parts"].as_array().unwrap();
		assert!((parts[0]["value"].as_f64().unwrap() - 4.2 / 15.0).abs() < 1e-6);
		assert!((parts[1]["value"].as_f64().unwrap() - 3.3 / 15.0).abs() < 1e-6);
		let v = run("free -m", include_str!("../tests/fixtures/system/free_m.txt"));
		assert_eq!(cell(&v, 0, "total").0, "15.5 GiB");
		let v = run("vm_stat", include_str!("../tests/fixtures/system/vm_stat.txt"));
		let all = text(&v);
		assert!(all.contains("26.9 GiB"), "{all}");
		assert!(all.contains("19,945,191,427"));
		// The plural argument must stay a raw number: a grouped "1,000"
		// string cannot be parsed by the formatter and leaks ICU syntax.
		for (count, expected) in [(999, "999 pages"), (1000, "1,000 pages")] {
			let input = format!(
				"Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free: {count}.\n"
			);
			let all = text(&run("vm_stat", &input));
			assert!(all.contains(expected), "{all}");
			assert!(!all.contains("plural"), "{all}");
		}
	}

	#[test]
	fn info_reads_uname_and_key_value_tools() {
		assert_eq!(testing::recognize("uname").as_deref(), None);
		let v = run("uname -a", include_str!("../tests/fixtures/system/uname_mac.txt"));
		let all = text(&v);
		assert!(all.contains("Machinearm64"));
		assert!(all.contains("Hoststudio"));
		let v = run("uname -a", include_str!("../tests/fixtures/system/uname_linux.txt"));
		let all = text(&v);
		assert!(all.contains("Machinex86_64"));
		assert!(all.contains("OSGNU/Linux"));
		let v = run("lsb_release -a", include_str!("../tests/fixtures/system/lsb_release.txt"));
		assert_eq!(find(&v, "kv")[0]["p"]["items"].as_array().unwrap().len(), 4);
		let v = run("sw_vers", include_str!("../tests/fixtures/system/sw_vers.txt"));
		assert!(text(&v).contains("ProductVersion27.0"));
	}

	#[test]
	fn history_keeps_command_spacing_and_timestamps() {
		let v = run("history", include_str!("../tests/fixtures/system/history.txt"));
		let items = find(&v, "item");
		assert_eq!(items.len(), 5);
		assert_eq!(text(&items[3]["p"]["label"]), "echo \"hello   world\"");
		assert_eq!(text(&items[3]["p"]["value"]), "104");
		let v = run("history -i", include_str!("../tests/fixtures/system/history_i.txt"));
		let items = find(&v, "item");
		assert_eq!(text(&items[1]["p"]["detail"]), "2026-09-30 00:13");
		assert_eq!(text(&items[1]["p"]["label"]), "cargo build -p stencil-lens");
	}

	#[test]
	fn cal_marks_today_from_inverse_video() {
		assert_eq!(testing::recognize("date").as_deref(), None);
		let v = run("cal", include_str!("../tests/fixtures/system/cal.txt"));
		assert_eq!(rows(&v).len(), 5);
		assert_eq!(cell(&v, 4, "We"), ("30".to_owned(), "accent strong"));
		assert_eq!(cell(&v, 4, "Tu").1, "");
		assert_eq!(cell(&v, 0, "Sa").1, "muted");
		let v = run("cal -3", include_str!("../tests/fixtures/system/cal_3.txt"));
		let months = find(&v, "section");
		assert_eq!(months.len(), 3);
		assert_eq!(text(&months[1]["p"]["head"]), "September 2026");
		let today: Vec<usize> = months
			.iter()
			.enumerate()
			.filter(|(_, m)| {
				text(m).contains("30") && serde_json::to_string(m).unwrap().contains("accent strong")
			})
			.map(|(i, _)| i)
			.collect();
		assert_eq!(today, [1]);
	}

	#[test]
	fn brew_list_recovers_column_major_order() {
		let v = run("brew list", include_str!("../tests/fixtures/system/brew_list.txt"));
		let sections = find(&v, "section");
		assert_eq!(text(&sections[0]["p"]["head"]), "Formulae  22");
		let names: Vec<String> = find(sections[0], "text").iter().map(|t| text(t)).collect();
		assert_eq!(names[..6], ["abseil", "actionlint", "ada-url", "agg", "aom", "asciinema"]);
		assert_eq!(text(&sections[1]["p"]["head"]), "Casks  7");
		assert_eq!(testing::recognize("brew list git").as_deref(), None);
		let v = run("brew search rip", include_str!("../tests/fixtures/system/brew_search.txt"));
		assert_eq!(find(&v, "section").len(), 2);
	}

	#[test]
	fn brew_search_keeps_a_taps_warning_out_of_the_names() {
		let output = "Warning: Calling the `verified` parameter in the `url` stanza is \
		              deprecated!\nPlease report this issue to the stablyai/homebrew-orca tap, or \
		              even better:\n  \
		              /opt/homebrew/Library/Taps/stablyai/homebrew-orca/Casks/orca@rc.rb:8\n==> \
		              Casks\nstablyai/orca/orca                         stablyai/orca/orca@rc\n";
		let v = run("brew search stablyai/orca", output);
		let sections = find(&v, "section");
		assert_eq!(sections.len(), 1);
		assert_eq!(text(&sections[0]["p"]["head"]), "Casks  2");
		assert!(text(&v).contains("Please report this issue"));
	}

	#[test]
	fn brew_outdated_reads_every_format() {
		let v = run("brew outdated", include_str!("../tests/fixtures/system/brew_outdated.txt"));
		let names: Vec<String> = (0..rows(&v).len()).map(|i| cell(&v, i, "Name").0).collect();
		assert_eq!(names, ["aom", "atuin", "aws-c-common", "aws-c-s3", "awscli", "binaryen"]);
		assert!(text(&v).contains("Skipping gromgit/fuse"));
		let v = run(
			"brew outdated --verbose",
			include_str!("../tests/fixtures/system/brew_outdated_verbose.txt"),
		);
		assert_eq!(cell(&v, 4, "Installed").0, "2.36.47, 2.36.49");
		assert_eq!(cell(&v, 4, "Latest").0, "2.37.5");
		assert_eq!(cell(&v, 6, "Latest").0, "149.0.1");
		let v =
			run("brew outdated", include_str!("../tests/fixtures/system/brew_outdated_arrow.txt"));
		assert_eq!(cell(&v, 1, "Installed").0, "18.22.0");
		assert_eq!(cell(&v, 1, "Latest").0, "18.23.0");
	}

	#[test]
	fn brew_info_and_install() {
		let v = run("brew info git", include_str!("../tests/fixtures/system/brew_info.txt"));
		let card = find(&v, "card")[0];
		assert!(text(&card["p"]["head"]).starts_with("git  2.55.0"));
		let deps = find(&v, "section")
			.into_iter()
			.find(|s| text(&s["p"]["head"]) == "Dependencies")
			.expect("deps");
		assert!(text(deps).contains("Required (2)pcre2, gettext"));
		let options = find(&v, "section")
			.into_iter()
			.find(|s| text(&s["p"]["head"]) == "Options")
			.expect("options");
		assert!(text(options).contains("--HEADInstall HEAD version"));
		let v = run("brew install jq", include_str!("../tests/fixtures/system/brew_install.txt"));
		let items = find(&v, "item");
		let done = items
			.iter()
			.find(|i| i["p"]["tone"] == "success")
			.expect("🍺 line");
		assert_eq!(text(&done["p"]["label"]), "/opt/homebrew/Cellar/jq/1.8.1");
		assert!(items.iter().any(|i| i["p"]["tone"] == "warning"));
		assert!(items.iter().all(|i| !text(i).contains('#')));
	}

	#[test]
	fn a_running_brew_shows_the_prompt_it_waits_on() {
		let line = "brew upgrade";
		let inv = Invocation { line, typed: line, cwd: Some(Path::new("/tmp")) };
		let cmd = Command::parse(&inv).expect("simple command");
		let mut lens = open(&cmd).expect("recognized");
		for l in testing::lines("==> Upgrading 1 outdated package:\njq 1.7.1 -> 1.8.1\n") {
			lens.line(&l);
		}
		// Not scrolled off yet, the last line unterminated: the live tail.
		lens.tail(testing::lines("==> Upgrading jq\nProceed? [y/N] "));
		let v = lens.view().expect("a live view");
		let items = find(&v, "item");
		let last = items.last().expect("the running step");
		assert_eq!(text(&last["p"]["label"]), "Upgrading jq");
		assert_eq!(text(&last["p"]["detail"]), "Proceed? [y/N]");
		assert_eq!(last["p"]["tone"], "pending");
		// The tail goes at the finish: only delivered lines count.
		lens.finish(1);
		let v = lens.view().expect("a final view");
		assert!(!text(&v).contains("Proceed?"), "{v}");
	}
}
