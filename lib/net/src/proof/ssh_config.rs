//! What OpenSSH's client configuration (`~/.ssh/config`, then
//! `/etc/ssh/ssh_config`) says about the keys for a host.
//!
//! Its
//! `IdentityAgent`, `IdentityFile`s and `IdentitiesOnly`, so a key held by an
//! agent that is not `$SSH_AUTH_SOCK` (Secretive, 1Password, …) or kept
//! outside the default `id_*` files signs as it would for `ssh`, and one the
//! host is not configured for does not.
//!
//! The subset `ssh_config(5)` defines for those three, nothing else:
//! - `Host` blocks: whitespace-separated patterns with `*` and `?`, case
//!   insensitive, `!` negating (a matching negation excludes the block whatever
//!   else matches). Lines before the first `Host` apply to every host.
//! - `Match all` applies everywhere; any other `Match` (its criteria can run
//!   commands or depend on the final user and address) is taken as not
//!   matching, so its block is skipped rather than guessed at.
//! - The first value obtained wins (`IdentityAgent`, `IdentitiesOnly`);
//!   `IdentityFile`s add up, in order.
//! - Values may be quoted. Paths expand a leading `~` and the tokens `%d`
//!   (home), `%u` (local user), `%h` (host), `%r` (remote user) and `%%`.
//! - `IdentityAgent none` turns the agent off; `SSH_AUTH_SOCK` or `$NAME` reads
//!   that environment variable.
//! - `Include` (up to 16 deep) reads more files; relative paths are under
//!   `~/.ssh` (or `/etc/ssh` for the system file), and `*`/`?` glob the file
//!   name, in sorted order.
//!
//! [`ssh_hosts`] lists the hosts `~/.ssh/config` names, for a host picker to
//! offer.

use std::path::{Path, PathBuf};

/// How deep `Include`s nest before the rest are ignored (OpenSSH's limit).
const MAX_INCLUDE_DEPTH: u8 = 16;

/// Which agent the configuration names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdentityAgent {
	/// `IdentityAgent none`: no agent.
	Off,
	/// The socket in this environment variable (`SSH_AUTH_SOCK`, `$NAME`).
	Env(String),
	/// This socket (or, on Windows, pipe).
	Path(PathBuf),
}

/// What the configuration says about one host's keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostConfig {
	/// `IdentityAgent`, when set.
	pub agent:           Option<IdentityAgent>,
	/// `IdentityFile`s, in the order given, tokens expanded.
	pub identity_files:  Vec<PathBuf>,
	/// `IdentitiesOnly`, when set: whether the agent's other keys stay out.
	pub identities_only: Option<bool>,
}

/// What path tokens expand to.
struct Context<'a> {
	/// The host as named for the connection.
	host:        &'a str,
	/// `%d`, and `~`.
	home:        &'a Path,
	/// `%u`.
	local_user:  &'a str,
	/// `%r`: the user to act as there, else the local one.
	remote_user: &'a str,
}

/// The configuration for reaching `host` as `user` (the local user when
/// none), from `.ssh/config` in `home` then `/etc/ssh/ssh_config`; missing
/// files say nothing.
pub fn lookup(home: &Path, host: &str, user: Option<&str>) -> HostConfig {
	let _span = tracing::debug_span!("ssh_config_load").entered();
	let local = std::env::var("USER")
		.or_else(|_| std::env::var("USERNAME"))
		.unwrap_or_default();
	let ctx = Context { host, home, local_user: &local, remote_user: user.unwrap_or(&local) };
	let mut out = HostConfig::default();
	let ssh = home.join(".ssh");
	read(&ssh.join("config"), &ssh, &ctx, &mut out, 0);
	let etc = Path::new("/etc/ssh");
	read(&etc.join("ssh_config"), etc, &ctx, &mut out, 0);
	out
}

/// The concrete hosts `.ssh/config` in `home` names on its `Host` lines:
/// what `ssh` takes as a destination by name.
///
/// In file order, each once (case insensitive, as matching is), following
/// `Include`s whatever block they sit in. Patterns with `*` or `?` and
/// negations name no one host and are left out; a missing file names none.
pub fn ssh_hosts(home: &Path) -> Vec<String> {
	let ssh = home.join(".ssh");
	let mut out = Vec::new();
	list(&ssh.join("config"), &ssh, home, &mut out, 0);
	out
}

/// Adds the hosts the file at `path` names (if readable) to `out`; `base`
/// roots relative `Include`s.
fn list(path: &Path, base: &Path, home: &Path, out: &mut Vec<String>, depth: u8) {
	if let Ok(text) = std::fs::read_to_string(path) {
		aliases(&text, base, home, out, depth);
	}
}

/// Adds the concrete hosts configuration `text` names to `out` (see
/// [`ssh_hosts`]).
fn aliases(text: &str, base: &Path, home: &Path, out: &mut Vec<String>, depth: u8) {
	for (keyword, args) in text.lines().filter_map(directive) {
		match keyword.as_str() {
			"host" => {
				for name in args {
					if !name.contains(['*', '?', '!'])
						&& !out.iter().any(|known| known.eq_ignore_ascii_case(&name))
					{
						out.push(name);
					}
				}
			},
			"include" if depth < MAX_INCLUDE_DEPTH => {
				for pattern in &args {
					for path in include(pattern, base, home) {
						list(&path, base, home, out, depth + 1);
					}
				}
			},
			_ => {},
		}
	}
}

/// Applies the file at `path` (if readable); `base` roots relative
/// `Include`s.
fn read(path: &Path, base: &Path, ctx: &Context<'_>, out: &mut HostConfig, depth: u8) {
	if let Ok(text) = std::fs::read_to_string(path) {
		apply(&text, base, ctx, out, depth);
	}
}

/// A configuration line's keyword (lowercase) and its value's words; none
/// for a blank line or a comment.
fn directive(line: &str) -> Option<(String, Vec<String>)> {
	let line = line.trim();
	if line.is_empty() || line.starts_with('#') {
		return None;
	}
	let split = line
		.find(|c: char| c.is_whitespace() || c == '=')
		.unwrap_or(line.len());
	let (keyword, rest) = line.split_at(split);
	let rest = rest.trim_start();
	let rest = rest.strip_prefix('=').unwrap_or(rest);
	Some((keyword.to_ascii_lowercase(), words(rest)))
}

/// Applies configuration `text` to `out`.
fn apply(text: &str, base: &Path, ctx: &Context<'_>, out: &mut HostConfig, depth: u8) {
	let mut active = true;
	for (keyword, args) in text.lines().filter_map(directive) {
		match keyword.as_str() {
			"host" => active = host_matches(&args, ctx.host),
			"match" => active = args.len() == 1 && args[0].eq_ignore_ascii_case("all"),
			_ if !active => {},
			"identityagent" if out.agent.is_none() => {
				if let Some(value) = args.first() {
					out.agent = Some(identity_agent(value, ctx));
				}
			},
			"identityfile" => {
				if let Some(value) = args.first() {
					out.identity_files.push(PathBuf::from(expand(value, ctx)));
				}
			},
			"identitiesonly" if out.identities_only.is_none() => {
				out.identities_only = args.first().and_then(|value| flag(value));
			},
			"include" if depth < MAX_INCLUDE_DEPTH => {
				for pattern in &args {
					for path in include(pattern, base, ctx.home) {
						read(&path, base, ctx, out, depth + 1);
					}
				}
			},
			_ => {},
		}
	}
}

/// Whether a `Host` line's patterns take `host`: one matches and no
/// negated one does.
fn host_matches(patterns: &[String], host: &str) -> bool {
	let host = host.to_ascii_lowercase();
	let mut any = false;
	for pattern in patterns {
		let pattern = pattern.to_ascii_lowercase();
		match pattern.strip_prefix('!') {
			Some(negated) if wildcard(negated.as_bytes(), host.as_bytes()) => return false,
			Some(_) => {},
			None => any |= wildcard(pattern.as_bytes(), host.as_bytes()),
		}
	}
	any
}

/// Whether `text` matches `pattern` (`*` any run, `?` any one byte).
fn wildcard(pattern: &[u8], text: &[u8]) -> bool {
	let (mut p, mut t) = (0, 0);
	let mut star: Option<(usize, usize)> = None;
	while t < text.len() {
		match pattern.get(p) {
			Some(b'*') => {
				star = Some((p, t));
				p += 1;
			},
			Some(&c) if c == b'?' || c == text[t] => {
				p += 1;
				t += 1;
			},
			_ => match star {
				Some((sp, st)) => {
					p = sp + 1;
					t = st + 1;
					star = Some((sp, st + 1));
				},
				None => return false,
			},
		}
	}
	pattern[p.min(pattern.len())..].iter().all(|&c| c == b'*')
}

/// A yes-or-no value; `None` for any other, which `ssh` refuses.
fn flag(value: &str) -> Option<bool> {
	match value.to_ascii_lowercase().as_str() {
		"yes" | "true" => Some(true),
		"no" | "false" => Some(false),
		_ => None,
	}
}

/// An `IdentityAgent` value.
fn identity_agent(value: &str, ctx: &Context<'_>) -> IdentityAgent {
	if value.eq_ignore_ascii_case("none") {
		IdentityAgent::Off
	} else if value == "SSH_AUTH_SOCK" {
		IdentityAgent::Env(value.to_owned())
	} else if let Some(name) = value.strip_prefix('$') {
		let name = name.strip_circumfix('{', '}').unwrap_or(name);
		IdentityAgent::Env(name.to_owned())
	} else {
		IdentityAgent::Path(PathBuf::from(expand(value, ctx)))
	}
}

/// `value` with a leading `~` and the `%` tokens expanded (an unknown token
/// is kept as written).
fn expand(value: &str, ctx: &Context<'_>) -> String {
	let home = ctx.home.to_string_lossy();
	let value = match value.strip_prefix('~') {
		Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{home}{rest}"),
		_ => value.to_owned(),
	};
	let mut out = String::with_capacity(value.len());
	let mut chars = value.chars();
	while let Some(c) = chars.next() {
		if c != '%' {
			out.push(c);
			continue;
		}
		match chars.next() {
			Some('d') => out.push_str(&home),
			Some('u') => out.push_str(ctx.local_user),
			Some('h') => out.push_str(ctx.host),
			Some('r') => out.push_str(ctx.remote_user),
			Some('%') => out.push('%'),
			Some(other) => {
				out.push('%');
				out.push(other);
			},
			None => out.push('%'),
		}
	}
	out
}

/// The files an `Include` pattern names: relative to `base`, the file name
/// globbed, sorted.
fn include(pattern: &str, base: &Path, home: &Path) -> Vec<PathBuf> {
	let path = match pattern.strip_prefix("~/") {
		Some(rest) => home.join(rest),
		None => base.join(pattern),
	};
	let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
		return Vec::new();
	};
	if !name.contains(['*', '?']) {
		return vec![path];
	}
	let Some(dir) = path.parent() else {
		return Vec::new();
	};
	let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
		.into_iter()
		.flatten()
		.filter_map(Result::ok)
		.filter(|e| wildcard(name.as_bytes(), e.file_name().as_encoded_bytes()))
		.map(|e| e.path())
		.collect();
	found.sort();
	found
}

/// A value's words: split on whitespace, `"…"` and `'…'` quoting, `\`
/// escaping a quote, backslash or space, a word starting `#` ending the line.
fn words(text: &str) -> Vec<String> {
	let mut out = Vec::new();
	let mut chars = text.chars().peekable();
	loop {
		while chars.next_if(|c| c.is_whitespace()).is_some() {}
		if chars.peek().is_none_or(|&c| c == '#') {
			return out;
		}
		let mut word = String::new();
		let mut quote = None;
		while let Some(c) = chars.next() {
			match (c, quote) {
				('\\', _)
					if chars
						.peek()
						.is_some_and(|&n| matches!(n, '"' | '\'' | '\\' | ' ')) =>
				{
					word.extend(chars.next());
				},
				('"' | '\'', None) => quote = Some(c),
				(c, Some(q)) if c == q => quote = None,
				(c, None) if c.is_whitespace() => break,
				(c, _) => word.push(c),
			}
		}
		out.push(word);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The configuration `text` gives `host`, as `me` acting as `you`.
	fn config(text: &str, host: &str) -> HostConfig {
		let home = Path::new("/home/me");
		let ctx = Context { host, home, local_user: "me", remote_user: "you" };
		let mut out = HostConfig::default();
		apply(text, &home.join(".ssh"), &ctx, &mut out, 0);
		out
	}

	#[test]
	fn first_agent_wins_and_identity_files_add_up_in_order() {
		let text =
			"Host devbox\n  IdentityAgent ~/one.sock\n  IdentityFile ~/.ssh/devbox\nHost *\n  \
			 IdentityAgent /two.sock\n  IdentityFile=\"/keys/%r@%h key\"\n";
		let got = config(text, "devbox");
		assert_eq!(got.agent, Some(IdentityAgent::Path(PathBuf::from("/home/me/one.sock"))));
		assert_eq!(got.identity_files, [
			PathBuf::from("/home/me/.ssh/devbox"),
			PathBuf::from("/keys/you@devbox key")
		]);
		let other = config(text, "elsewhere");
		assert_eq!(other.agent, Some(IdentityAgent::Path(PathBuf::from("/two.sock"))));
		assert_eq!(other.identity_files, [PathBuf::from("/keys/you@elsewhere key")]);
	}

	#[test]
	fn patterns_glob_ignore_case_and_negation_excludes() {
		let text = "Host *.corp !bastion.corp dev?\n  IdentityFile /k\n";
		assert_eq!(config(text, "Build.CORP").identity_files.len(), 1);
		assert_eq!(config(text, "dev1").identity_files.len(), 1);
		assert!(config(text, "bastion.corp").identity_files.is_empty());
		assert!(config(text, "dev10").identity_files.is_empty());
		assert!(
			config("Host !devbox\n  IdentityFile /k\n", "other")
				.identity_files
				.is_empty()
		);
	}

	#[test]
	fn identity_agent_none_and_environment_values() {
		assert_eq!(
			config("IdentityAgent none\nIdentityAgent /x\n", "h").agent,
			Some(IdentityAgent::Off)
		);
		assert_eq!(
			config("Host *\n IdentityAgent SSH_AUTH_SOCK\n", "h").agent,
			Some(IdentityAgent::Env(String::from("SSH_AUTH_SOCK")))
		);
		assert_eq!(
			config("IdentityAgent ${MY_SOCK}\n", "h").agent,
			Some(IdentityAgent::Env(String::from("MY_SOCK")))
		);
	}

	#[test]
	fn identities_only_takes_the_first_value_for_the_host() {
		let text =
			"Host devbox\n  IdentitiesOnly yes\nHost lab\n  identitiesonly=No\nHost *.corp\n  \
			 IdentitiesOnly maybe\nHost * !plain\n  IdentitiesOnly true\n";
		let only = |host| config(text, host).identities_only;
		assert_eq!(only("devbox"), Some(true));
		assert_eq!(only("lab"), Some(false), "a later block does not override it");
		assert_eq!(only("build.corp"), Some(true), "a value ssh refuses sets nothing");
		assert_eq!(only("plain"), None);
	}

	#[test]
	fn match_all_applies_and_other_matches_are_skipped() {
		let text = "Match exec \"true\"\n  IdentityAgent /exec\nMatch all\n  IdentityAgent /all\n";
		assert_eq!(config(text, "h").agent, Some(IdentityAgent::Path(PathBuf::from("/all"))));
	}

	#[test]
	fn includes_glob_relative_to_the_base_in_order() {
		let dir = tempfile::tempdir().expect("tmp");
		std::fs::create_dir(dir.path().join("conf.d")).expect("mkdir");
		std::fs::write(dir.path().join("conf.d/b"), "IdentityFile /b\n").expect("write");
		std::fs::write(
			dir.path().join("conf.d/a"),
			"Host other\nIdentityFile /a-other\nHost *\nIdentityFile /a\n",
		)
		.expect("write");
		let ctx = Context {
			host:        "h",
			home:        dir.path(),
			local_user:  "me",
			remote_user: "me",
		};
		let mut out = HostConfig::default();
		apply("Include conf.d/*\nIdentityFile /after\n", dir.path(), &ctx, &mut out, 0);
		assert_eq!(out.identity_files, [
			PathBuf::from("/a"),
			PathBuf::from("/b"),
			PathBuf::from("/after")
		]);
	}

	#[test]
	fn hosts_skip_patterns_and_negations_and_follow_includes_once_each() {
		let dir = tempfile::tempdir().expect("tmp");
		std::fs::create_dir(dir.path().join("conf.d")).expect("mkdir");
		std::fs::write(dir.path().join("conf.d/work"), "Host build lab spark\n").expect("write");
		let text = "Host spark *.corp !bastion dev?\n  User can\nMatch host x\nHost SPARK pi\n  \
		            Include conf.d/*\nHost *\n";
		let mut out = Vec::new();
		aliases(text, dir.path(), dir.path(), &mut out, 0);
		assert_eq!(out, ["spark", "pi", "build", "lab"]);
	}
}
