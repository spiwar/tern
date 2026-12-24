//! Where a pane running tmux works: the directory of the tmux pane its
//! client shows.
//!
//! tmux keeps the OSC 7 its panes' shells write to itself, so the shell a
//! Tern pane started last reported where tmux was started, and the pane's
//! foreground process is the tmux client, which stays there too. tmux
//! itself knows where each of its panes works (`pane_current_path`): the
//! daemon asks the client's server ([`ask`]), through the client's own
//! executable, socket and `TMUX_TMPDIR` ([`client`]).
//!
//! The same answer names the session the client shows, which the daemon
//! watches through a control-mode client of its own ([`control`]): what
//! that session's windows and panes look like ([`view`]), and the raw
//! output of its panes, where programs speaking TSP are found and mirrored.

pub(super) mod control;
pub(super) mod tsp;
pub(super) mod view;

use std::{
	io::Read as _,
	path::{Path, PathBuf},
	process::{Command, Stdio},
	time::{Duration, Instant},
};

use super::process;

/// How long the server may take to answer before it counts as busy.
const ASK_TIMEOUT: Duration = Duration::from_secs(1);

/// A tmux client in front of a pane, and how to reach its server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Client {
	/// Its process id.
	pub pid:     u32,
	/// The executable it runs (its server speaks that version).
	pub exe:     PathBuf,
	/// The socket it talks to, as its arguments or `$TMUX` name it
	/// (`-S path` or `-L name`; none: the default), a relative `-S` path
	/// taken from the client's directory.
	pub socket:  Option<[String; 2]>,
	/// Its `TMUX_TMPDIR`, where named sockets live.
	pub tmp_dir: Option<String>,
}

impl Client {
	/// The server it talks to.
	pub(super) fn server(&self) -> Server {
		Server {
			exe:     self.exe.clone(),
			socket:  self.socket.clone(),
			tmp_dir: self.tmp_dir.clone(),
		}
	}
}

/// A tmux server, as a client reaches it: one per executable, socket and
/// `TMUX_TMPDIR`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Server {
	/// The executable that speaks its version.
	pub exe:     PathBuf,
	/// Its socket (`-S path` or `-L name`; none: the default).
	pub socket:  Option<[String; 2]>,
	/// The `TMUX_TMPDIR` named sockets live in.
	pub tmp_dir: Option<String>,
}

impl Server {
	/// A command running `exe` against this server: answering in UTF-8
	/// whatever the daemon's locale (`-u`), its socket in front, `TMUX`
	/// removed (not a tmux started inside another) and `TMUX_TMPDIR` as the
	/// client had it; stdio left to the caller.
	pub(super) fn command(&self) -> Command {
		let mut command = Command::new(&self.exe);
		command.arg("-u");
		if let Some(socket) = &self.socket {
			command.args(socket);
		}
		command.env_remove("TMUX");
		match &self.tmp_dir {
			Some(dir) => command.env("TMUX_TMPDIR", dir),
			None => command.env_remove("TMUX_TMPDIR"),
		};
		command
	}
}

/// What a client's server says of it ([`ask`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Answer {
	/// The directory of the tmux pane it shows (`pane_current_path`), when
	/// known.
	pub dir:     Option<String>,
	/// The session it shows (`$N`'s number).
	pub session: u32,
}

/// The tmux client process `pid` runs, if it runs one: its executable is
/// `tmux` (on Linux the client renames itself `tmux: client`).
pub(super) fn client(pid: u32) -> Option<Client> {
	let name = process::name(pid)?;
	if !name.starts_with("tmux") {
		return None;
	}
	let exe = process::exe(pid)?;
	let argv = process::argv(pid).unwrap_or_default();
	let env = process::environ(pid);
	let var = |key: &str| {
		env.iter()
			.find_map(|e| e.strip_prefix(key)?.strip_prefix('='))
			.filter(|v| !v.is_empty())
			.map(str::to_owned)
	};
	let socket = match socket(&argv, var("TMUX").as_deref()) {
		Some(socket) => Some(anchor(socket, || process::cwd(pid))?),
		None => None,
	};
	Some(Client { pid, exe, socket, tmp_dir: var("TMUX_TMPDIR") })
}

/// `socket` with a relative `-S` path joined onto the directory the client
/// works in (`cwd`), where tmux took it from, not the daemon's; `None` when
/// that directory cannot be read.
fn anchor(socket: [String; 2], cwd: impl FnOnce() -> Option<String>) -> Option<[String; 2]> {
	let [flag, path] = socket;
	if flag != "-S" || Path::new(&path).is_absolute() {
		return Some([flag, path]);
	}
	let full = Path::new(&cwd()?).join(&path);
	Some([flag, full.into_string().ok()?])
}

/// The socket a tmux started with `argv` talks to: `-S` over `-L`, as tmux
/// takes them, else the server `$TMUX` (`socket,pid,session`) names for a
/// tmux started inside another.
fn socket(argv: &[String], tmux: Option<&str>) -> Option<[String; 2]> {
	let (mut path, mut label) = (None, None);
	let mut args = argv.iter().skip(1);
	// tmux's `getopt` string: these take a value, attached or next.
	'args: while let Some(arg) = args.next() {
		let Some(flags) = arg.strip_prefix('-').filter(|f| !f.is_empty() && *f != "-") else {
			break;
		};
		for (at, flag) in flags.char_indices() {
			if !"cfLST".contains(flag) {
				continue;
			}
			let attached = &flags[at + flag.len_utf8()..];
			let value = if attached.is_empty() {
				args.next().cloned()
			} else {
				Some(attached.to_owned())
			};
			match flag {
				'S' => path = value,
				'L' => label = value,
				_ => {},
			}
			continue 'args;
		}
	}
	if let Some(path) = path {
		return Some([String::from("-S"), path]);
	}
	if let Some(label) = label {
		return Some([String::from("-L"), label]);
	}
	let outer = tmux?.split(',').next().filter(|s| !s.is_empty())?;
	Some([String::from("-S"), outer.to_owned()])
}

/// The directory of the tmux pane `client` shows (`pane_current_path`) and
/// the session it shows, as its server answers; `None` when it does not
/// (gone, busy, no such client yet).
pub(super) fn ask(client: &Client) -> Option<Answer> {
	let _span = tracing::debug_span!("tmux_dir", pid = client.pid).entered();
	let mut command = client.server().command();
	command
		.args(["list-clients", "-F", view::CLIENT_DIRS])
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::null());
	let mut child = command
		.spawn()
		.inspect_err(|error| tracing::debug!(error = %error, "cannot ask tmux"))
		.ok()?;
	let deadline = Instant::now() + ASK_TIMEOUT;
	let status = loop {
		match child.try_wait() {
			Ok(Some(status)) => break status,
			Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
			Ok(None) | Err(_) => {
				tracing::debug!("tmux did not answer in time");
				let _ = child.kill();
				let _ = child.wait();
				return None;
			},
		}
	};
	// One short line per client fits in the pipe: read after exit.
	let mut out = String::new();
	child.stdout.take()?.read_to_string(&mut out).ok()?;
	if !status.success() {
		tracing::debug!(%status, "tmux did not list its clients");
		return None;
	}
	answer_of(&out, client.pid)
}

/// What `list-clients` output (`pid,$session,path` lines) says of
/// client `pid`.
fn answer_of(listing: &str, pid: u32) -> Option<Answer> {
	listing.lines().find_map(|line| {
		let mut fields = line.splitn(3, view::SEP);
		if fields.next()?.parse() != Ok(pid) {
			return None;
		}
		let session = view::id(fields.next()?, '$')?;
		let dir = fields.next().filter(|d| !d.is_empty()).map(str::to_owned);
		Some(Answer { dir, session })
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	fn argv(args: &[&str]) -> Vec<String> {
		args.iter().map(|&a| a.to_owned()).collect()
	}

	#[test]
	fn a_server_is_asked_in_utf8_whatever_the_locale() {
		let socket = Some([String::from("-L"), String::from("work")]);
		let server = Server { exe: PathBuf::from("tmux"), socket, tmp_dir: None };
		let command = server.command();
		assert_eq!(command.get_args().collect::<Vec<_>>(), ["-u", "-L", "work"]);
	}

	#[test]
	fn the_socket_comes_from_the_arguments_then_tmux() {
		let s = |path: &str| Some([String::from("-S"), path.to_owned()]);
		let l = |name: &str| Some([String::from("-L"), name.to_owned()]);
		assert_eq!(socket(&argv(&["tmux", "attach"]), None), None, "the default");
		assert_eq!(socket(&argv(&["tmux", "-L", "work", "attach"]), None), l("work"));
		assert_eq!(socket(&argv(&["tmux", "-2uLwork"]), None), l("work"), "attached to flags");
		assert_eq!(socket(&argv(&["tmux", "-S", "/s", "-L", "w"]), None), s("/s"), "-S wins");
		assert_eq!(
			socket(&argv(&["tmux", "-f", "/dev/null", "new", "-L", "x"]), None),
			None,
			"a command's own flags are not tmux's"
		);
		assert_eq!(socket(&argv(&["tmux"]), Some("/tmp/tmux-1/outer,42,0")), s("/tmp/tmux-1/outer"));
		assert_eq!(socket(&argv(&["tmux", "-Lin"]), Some("/tmp/tmux-1/outer,42,0")), l("in"));
	}

	#[cfg(unix)]
	#[test]
	fn a_relative_socket_is_found_from_the_clients_directory() {
		let s = |path: &str| [String::from("-S"), path.to_owned()];
		let l = |name: &str| [String::from("-L"), name.to_owned()];
		let client_cwd = || Some(String::from("/home/me/proj"));
		assert_eq!(
			anchor(s("./work.sock"), client_cwd),
			Some(s("/home/me/proj/./work.sock")),
			"not the daemon's directory"
		);
		assert_eq!(anchor(s("work.sock"), client_cwd), Some(s("/home/me/proj/work.sock")));
		assert_eq!(anchor(s("/tmp/s"), || None), Some(s("/tmp/s")), "absolute as given");
		assert_eq!(anchor(l("work"), || None), Some(l("work")), "a name lives in the tmp dir");
		assert_eq!(anchor(s("work.sock"), || None), None, "no directory to take it from");
	}

	#[test]
	fn the_listing_gives_the_clients_pane_directory_and_session() {
		let listing = "17,$0,/home/me\n42,$3,/home/me/src/repo,with comma\n";
		assert_eq!(
			answer_of(listing, 42),
			Some(Answer { dir: Some(String::from("/home/me/src/repo,with comma")), session: 3 })
		);
		assert_eq!(answer_of(listing, 7), None);
		assert_eq!(answer_of("42,$1,\n", 42), Some(Answer { dir: None, session: 1 }), "no dir");
		assert_eq!(answer_of("42,,/x\n", 42), None, "no session");
	}
}
