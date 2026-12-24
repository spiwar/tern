//! `tern remote install [--user] [--prefix DIR] [--state-dir DIR] [--allow
//! USER]…`: sets a machine up for `tern remote serve` and prints how to
//! start it, the fingerprint clients will be asked to trust and the
//! endpoint id clients can reach it by from anywhere (no inbound UDP
//! needed: through the relay).
//!
//! Two kinds of service:
//! - **System** (the default, as root): the launchd daemon (macOS) or systemd
//!   unit (Linux) running `tern remote serve` as root, `/etc/pam.d/tern`, and
//!   in its state directory (`/etc/tern`, or `--state-dir`: somewhere that
//!   survives reboots on hosts that keep only `/home`, owned and writable by
//!   root alone) the access policy `access.toml` and the host key. A login
//!   needs the client's key in the user's `authorized_keys` *and* a policy
//!   rule, so the policy gets an active rule per `--allow USER` (that user's
//!   own authorized keys log in as them). Without `--allow`, run through `sudo`
//!   on a terminal, it asks whether to allow the invoking user; otherwise the
//!   policy allows nobody and it says so loudly, with the rule to add. It never
//!   allows everyone by default.
//! - **User** (`--user`, by any user, root included): a systemd user unit
//!   (`~/.config/systemd/user`, started with the user's manager: at boot with
//!   `loginctl enable-linger`) or a background launch agent (`user/<uid>`,
//!   started by `--start` over SSH or at graphical sign-in by a one-shot login
//!   agent; `--at-boot` starts it now and from the user's crontab before any
//!   login) running `tern remote serve --user`, its host key in Tern's config
//!   directory (or `--state-dir`). It serves only this user, to the keys in
//!   their own `authorized_keys`. On Linux without a systemd user manager
//!   (another init system, such as dinit or runit), Connect from mobile
//!   ([`enable_user`]) runs the unit's command itself, detached, until the next
//!   reboot.
//!
//! A Windows host has the user service alone (`--user` is implied; `--allow`
//! and `--prefix` are refused): a value `so.stencil.tern.remote` under the
//! user's `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` runs `tern
//! remote serve --user --state-dir DIR` at each sign-in, and `tern remote
//! install` (or [`enable_user`]) starts it at once, detached and out of an
//! `ssh` session's job, since Windows has no service manager to ask. The
//! service's pipe (`control`) says whether it runs, and stops it.
//!
//! The service carries the proxy variables (`HTTPS_PROXY`, `NO_PROXY`, …)
//! set when it is installed, which its link to the relay may need: a
//! service manager does not pass the installing shell's environment on
//! (`sudo` drops them too unless told to keep them).
//!
//! The system service runs Tern as root, and starts it as root for every
//! login, so it is installed only to run an executable root alone can change
//! ([`serve::root_only_exe`]; `tern remote doctor` flags a service installed
//! before that runs another, which installing again repairs). An
//! install as root from a Tern another user could change (`~/.local/bin`, an
//! app bundle a user owns) copies it to [`SYSTEM_COPY_DIR`] (on macOS the
//! whole `.app`, signature intact), owned by root and writable by root
//! alone, and points the service there; the service's self-update then
//! updates that copy. Installing again over an older service whose unit or
//! property list names another executable rewrites that file, and over a
//! property list (the system's or the user's) that lacks
//! `MaterializeDatalessFiles` adds that key, keeping the rest.
//!
//! Existing files are left alone (a policy is never overwritten; `--allow`
//! then only says what the kept policy lacks). With `--prefix` everything
//! goes under that directory instead of `/`, to stage a package or look
//! before installing; which PAM profile it gets still follows this host's
//! PAM stacks (in `/etc/pam.d`), not the prefix's.

#[cfg(unix)]
use std::{
	fmt::Write as _,
	io::{self, IsTerminal as _},
	os::unix::fs::MetadataExt as _,
	process::Output,
};
use std::{
	fs,
	path::{Path, PathBuf},
	process::{Command, ExitCode, Stdio},
	thread,
	time::{Duration, Instant},
};

use stencil_net::NodeKey;
#[cfg(unix)]
use stencil_net::policy::{self, Method, Policy, Privilege};
use stencil_os::user::{self, Account};
use stencil_thread::{Builder, Qos};

#[cfg(unix)]
use super::access;
use super::{HOST_KEYS, serve};
#[cfg(target_os = "macos")]
use crate::daemon::process::runs_other_identity;

#[cfg(target_os = "macos")]
mod cron;

/// The system's systemd unit.
#[cfg(unix)]
const UNIT: &str = include_str!("../../../dist/tern-remote.service");
/// The user's systemd unit.
#[cfg(unix)]
const USER_UNIT: &str = include_str!("../../../dist/tern-remote-user.service");
/// The launchd daemon or agent.
#[cfg(unix)]
const PLIST: &str = include_str!("../../../dist/so.stencil.tern.remote.plist");
/// The graphical-login job that loads the user's background job, never another
/// listener.
#[cfg(unix)]
const LOGIN_PLIST: &str = include_str!("../../../dist/so.stencil.tern.remote-login.plist");
/// Without a session type launchd admits the job to Aqua only, not
/// `user/<uid>`.
#[cfg(unix)]
const BACKGROUND: &str = "\t<key>LimitLoadToSessionType</key>\n\t<string>Background</string>\n";
/// The [`PLIST`] entry that lets the service's sessions download cloud-only
/// files they read.
#[cfg(unix)]
const DATALESS: &str = "\t<key>MaterializeDatalessFiles</key>\n\t<true/>\n";
/// `/etc/pam.d/tern` for macOS.
#[cfg(unix)]
const PAM_MACOS: &str = include_str!("../../../dist/pam.d/tern-macos");
/// `/etc/pam.d/tern` for Debian-style Linux (`common-*` stacks).
#[cfg(unix)]
const PAM_DEBIAN: &str = include_str!("../../../dist/pam.d/tern-debian");
/// `/etc/pam.d/tern` for Red Hat-style Linux (`password-auth`).
#[cfg(unix)]
const PAM_REDHAT: &str = include_str!("../../../dist/pam.d/tern-redhat");
/// The policy's explanation and commented examples (allowing nobody).
#[cfg(unix)]
const ACCESS: &str = include_str!("../../../dist/access.toml");
/// The systemd unit's name, system or user (`tern remote update` restarts
/// it).
#[cfg(unix)]
pub(super) const SYSTEMD_UNIT: &str = "tern-remote.service";
/// The launchd job's label, daemon or agent (`tern remote update` restarts
/// it).
pub(super) const LAUNCHD_LABEL: &str = "so.stencil.tern.remote";
/// Where Windows keeps the commands it runs at each sign-in (Task
/// Manager's Startup apps), for people.
#[cfg(windows)]
pub(super) const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
/// The user service's value under [`RUN_KEY`]: the launchd job's label, as
/// Tern's login agent's is `so.stencil.tern.login` there.
#[cfg(windows)]
pub(super) const RUN_VALUE: &str = LAUNCHD_LABEL;
/// The PAM profile, relative to `/`.
#[cfg(unix)]
pub(super) const PAM_PATH: &str = "etc/pam.d/tern";
/// The system's systemd unit, relative to `/`.
#[cfg(unix)]
pub(super) const SYSTEMD_UNIT_PATH: &str = "etc/systemd/system/tern-remote.service";
/// The launchd daemon, relative to `/`.
#[cfg(unix)]
pub(super) const LAUNCHD_PLIST_PATH: &str = "Library/LaunchDaemons/so.stencil.tern.remote.plist";
/// Where `sudo tern remote install` copies Tern for the system service when
/// the running Tern is not root's alone ([`serve::root_only_exe`] names it in
/// its fix).
#[cfg(target_os = "macos")]
pub(super) const SYSTEM_COPY_DIR: &str = "/Library/Application Support/Tern";
/// Where `sudo tern remote install` copies Tern for the system service when
/// the running Tern is not root's alone ([`serve::root_only_exe`] names it in
/// its fix).
#[cfg(all(unix, not(target_os = "macos")))]
pub(super) const SYSTEM_COPY_DIR: &str = "/usr/local/lib/tern-remote";
/// The proxy variables the service gets as they were at install time (and
/// passes on to each login, [`super::login`]).
pub(super) const PROXY_VARS: [&str; 8] = [
	"HTTPS_PROXY",
	"https_proxy",
	"HTTP_PROXY",
	"http_proxy",
	"ALL_PROXY",
	"all_proxy",
	"NO_PROXY",
	"no_proxy",
];
/// The usage line.
fn usage() -> std::borrow::Cow<'static, str> {
	if cfg!(windows) {
		stencil_i18n::tr!("daemon.remote_install.usage_1_1")
	} else if cfg!(target_os = "macos") {
		stencil_i18n::tr!("daemon.remote_install.usage_1_2")
	} else {
		stencil_i18n::tr!("daemon.remote_install.usage_1_3")
	}
}
/// What a user service run detached ([`start_detached`]) printed since it
/// started, in Tern's state directory (where `tern remote setup` logs one).
const DETACHED_LOG: &str = "remote.log";
/// How long a user service run detached gets to fail before it counts as
/// started: it checks sharing and binds its port at once.
const DETACHED_GRACE: Duration = Duration::from_secs(1);
/// How often a user service run detached is looked at within
/// [`DETACHED_GRACE`].
const DETACHED_TICK: Duration = Duration::from_millis(50);

/// One file to install.
#[cfg(unix)]
struct File {
	/// Where (absolute; below the prefix when there is one).
	path: PathBuf,
	/// What.
	text: String,
	/// Its mode.
	mode: u32,
}

/// The service being installed.
#[cfg(unix)]
struct Service<'a> {
	/// The program it runs.
	exe:   &'a Path,
	/// Its state directory (the policy, the host key).
	state: &'a Path,
	/// Whether the service is told `--state-dir` (it would not find `state`
	/// by itself).
	pass:  bool,
	/// The users whose own keys the policy lets in.
	allow: &'a [String],
	/// The variables it runs with.
	env:   &'a [(String, String)],
	/// The account's home and uid, for a user service.
	user:  Option<(&'a Path, libc::uid_t)>,
}

/// Where a user's service is installed: [`SYSTEMD_UNIT`] in
/// `~/.config/systemd/user`, on macOS [`LAUNCHD_LABEL`] (`.plist`) in
/// `~/Library/LaunchAgents`.
#[cfg(unix)]
pub(super) fn user_service_path(home: &Path) -> PathBuf {
	if cfg!(target_os = "macos") {
		home
			.join("Library/LaunchAgents")
			.join(format!("{LAUNCHD_LABEL}.plist"))
	} else {
		home.join(".config/systemd/user").join(SYSTEMD_UNIT)
	}
}

/// An installed service, as its unit or property list says.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Installed {
	/// Whether it runs `tern remote serve --user` (wherever its file is: a
	/// cloud machine's system unit runs one as its user).
	pub(super) user:      bool,
	/// The `--state-dir` it was installed with; `None` when it uses
	/// [`serve::state_dir`]'s default.
	pub(super) state_dir: Option<PathBuf>,
}

/// The installed service: the invoking user's own when `user`, else the
/// system's (`None`: not installed, or unreadable).
#[cfg(unix)]
pub(super) fn installed(user: bool) -> Option<Installed> {
	let path = if user {
		user_service_path(&Account::current()?.home)
	} else {
		system_service_path()
	};
	Some(installed_in(&fs::read_to_string(path).ok()?))
}

/// The program the installed system service runs, as its unit or property
/// list names it (`None`: not installed, unreadable, or naming none): `tern
/// remote doctor` checks root alone can change it.
#[cfg(unix)]
pub(super) fn system_program() -> Option<String> {
	runs(&fs::read_to_string(system_service_path()).ok()?)
}

/// The system service's unit (Linux) or launchd daemon (macOS).
#[cfg(unix)]
fn system_service_path() -> PathBuf {
	Path::new("/").join(if cfg!(target_os = "macos") {
		LAUNCHD_PLIST_PATH
	} else {
		SYSTEMD_UNIT_PATH
	})
}

/// What the system service runs, given the running executable's
/// [`serve::root_only_exe`] verdict.
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum Program {
	/// The running executable, root's alone (resolved).
	Here(PathBuf),
	/// A root-owned copy in [`SYSTEM_COPY_DIR`]; why the original won't do.
	Copy(String),
}

/// [`Program`] for the running executable's `checked` verdict.
#[cfg(unix)]
fn program(checked: Result<PathBuf, String>) -> Program {
	match checked {
		Ok(exe) => Program::Here(exe),
		Err(why) => Program::Copy(why),
	}
}

/// Whether an existing service file `text` must be rewritten to run `exe`:
/// it names another program (an older install's, perhaps one a user can
/// change), or none.
#[cfg(unix)]
fn stale(text: &str, exe: &Path) -> bool {
	runs(text).is_none_or(|program| Path::new(&program) != exe)
}

/// Upgrades Tern's older plists without replacing the installed arguments,
/// proxy or log paths.
#[cfg(unix)]
fn upgrade_plist(text: &str, user: bool) -> Option<String> {
	let end = text.rfind("</dict>")?;
	let dataless = !text.contains("<key>MaterializeDatalessFiles</key>");
	let background = user && !text.contains("<key>LimitLoadToSessionType</key>");
	if !dataless && !background {
		return None;
	}
	let mut out = String::with_capacity(
		text.len()
			+ usize::from(dataless) * DATALESS.len()
			+ usize::from(background) * BACKGROUND.len(),
	);
	// The old template mentioned `--user` in its introductory XML comment.
	// launchd tolerated the double hyphen, but strict plist readers reject the
	// resulting file.
	let dict = &text[..end];
	if let Some((before, tail)) = dict.split_once("<!-- Tern's remote service:")
		&& let Some((comment, body)) = tail.split_once("-->")
		&& comment.contains("--")
	{
		out.push_str(before);
		out.push_str(body);
	} else {
		out.push_str(dict);
	}
	if dataless {
		out.push_str(DATALESS);
	}
	if background {
		out.push_str(BACKGROUND);
	}
	out.push_str(&text[end..]);
	Some(out)
}

/// The program a unit or property list (`text`) runs: the word before its
/// `remote serve` (a property list's label comes first).
#[cfg(unix)]
fn runs(text: &str) -> Option<String> {
	let words = service_words(text);
	let at = words
		.windows(2)
		.position(|w| w[0] == "remote" && w[1] == "serve")?;
	at.checked_sub(1).map(|at| words[at].clone())
}

/// The executable the system service runs: `exe` when root alone can
/// change it, else a root-owned copy of its installation
/// ([`copy_for_service`]). Says which.
///
/// # Errors
/// What to print: the copy failed or does not qualify.
#[cfg(unix)]
fn service_program(exe: &Path) -> Result<PathBuf, String> {
	match program(serve::root_only_exe(exe)) {
		Program::Here(exe) => Ok(exe),
		Program::Copy(why) => {
			tracing::info!(%why, "copying Tern for the system service");
			let copy = copy_for_service(exe)?;
			stencil_trace::outln!(
				"{}",
				stencil_i18n::tr!(
					"daemon.remote_install.copied_service_runs_root_root_s",
					copy = stencil_i18n::Arg::display(&copy.display()),
					exe = stencil_i18n::Arg::display(&exe.display()),
				)
			);
			Ok(copy)
		},
	}
}

/// Copies `exe`'s installation (on macOS its `.app` bundle, with `ditto`
/// to keep the signature; else the executable) into [`SYSTEM_COPY_DIR`],
/// root's alone, staged beside and renamed into place so a copy in use is
/// never half-written; the copied executable, resolved.
///
/// # Errors
/// What to print.
#[cfg(unix)]
fn copy_for_service(exe: &Path) -> Result<PathBuf, String> {
	use std::os::unix::fs::DirBuilderExt as _;
	let dir = serve::root_only_exe(Path::new(SYSTEM_COPY_DIR))?;
	fs::DirBuilder::new()
		.recursive(true)
		.mode(0o755)
		.create(&dir)
		.map_err(|e| format!("{}: {e}", dir.display()))?;
	let bundle = exe
		.parent()
		.filter(|p| cfg!(target_os = "macos") && p.ends_with("Contents/MacOS"))
		.and_then(Path::parent)
		.and_then(Path::parent)
		.filter(|b| b.extension().is_some_and(|e| e == "app"));
	let (source, name) = match bundle {
		Some(bundle) => (bundle, "Tern.app"),
		None => (exe, "tern"),
	};
	let target = dir.join(name);
	let staged = dir.join(format!(".{name}.install-{}", std::process::id()));
	let aside = dir.join(format!(".{name}.old-install-{}", std::process::id()));
	let fail = |at: &Path, e: &dyn std::fmt::Display| format!("{}: {e}", at.display());
	let _ = fs::remove_dir_all(&staged);
	let _ = fs::remove_file(&staged);
	let copied = if bundle.is_some() {
		Command::new("/usr/bin/ditto")
			.arg(source)
			.arg(&staged)
			.stdin(Stdio::null())
			.status()
			.map_err(|e| fail(&staged, &e))
			.and_then(|s| s.success().then_some(()).ok_or_else(|| fail(&staged, &s)))
	} else {
		fs::copy(source, &staged)
			.map(drop)
			.map_err(|e| fail(&staged, &e))
	}
	.and_then(|()| crate::update::make_root_only(&staged).map_err(|e| fail(&staged, &e)));
	if let Err(why) = copied {
		let _ = fs::remove_dir_all(&staged);
		let _ = fs::remove_file(&staged);
		return Err(why);
	}
	// A bundle (a directory) can't be renamed over another: set the old one
	// aside (the updater sweeps `.<name>.old-*` too), then put the new in.
	let set_aside = bundle.is_some() && target.exists();
	if set_aside {
		fs::rename(&target, &aside).map_err(|e| fail(&target, &e))?;
	}
	if let Err(error) = fs::rename(&staged, &target) {
		if set_aside {
			let _ = fs::rename(&aside, &target);
		}
		return Err(fail(&target, &error));
	}
	if set_aside {
		let _ = fs::remove_dir_all(&aside);
	}
	let copied_exe = match bundle {
		Some(_) => target.join("Contents/MacOS").join(
			exe.file_name()
				.ok_or_else(|| stencil_i18n::tr!("daemon.remote_install.s_executable_has_no_name"))?,
		),
		None => target,
	};
	serve::root_only_exe(&copied_exe)
}

/// Rewrites `file` (under `/`) in place of what is there, through a file
/// renamed over it.
#[cfg(unix)]
fn replace(file: &File) -> io::Result<()> {
	use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
	let name = file
		.path
		.file_name()
		.map_or_default(|n| n.to_string_lossy().into_owned());
	let staged = file.path.with_file_name(format!(".{name}.tern-install"));
	let _ = fs::remove_file(&staged);
	let written = fs::OpenOptions::new()
		.write(true)
		.create_new(true)
		.mode(file.mode)
		.open(&staged)
		.and_then(|mut out| out.write_all(file.text.as_bytes()))
		.and_then(|()| fs::rename(&staged, &file.path));
	if written.is_err() {
		let _ = fs::remove_file(&staged);
	}
	written
}

/// The installed service: with `user`, the invoking user's own, as its
/// sign-in entry ([`RUN_VALUE`]) runs it; Windows has no system service
/// (`None`: not installed, or unreadable).
#[cfg(windows)]
pub(super) fn installed(user: bool) -> Option<Installed> {
	user
		.then(sign_in_command)
		.flatten()
		.map(|words| installed_from(&words))
}

/// The words of this user's service's sign-in entry ([`RUN_VALUE`]): its
/// program, then its arguments (`None`: not installed, or unreadable).
#[cfg(windows)]
pub(super) fn sign_in_command() -> Option<Vec<String>> {
	stencil_platform::login_command(RUN_VALUE).ok().flatten()
}

/// The service a unit or property list (`text`, as [`files`] writes them)
/// runs.
#[cfg(unix)]
fn installed_in(text: &str) -> Installed {
	installed_from(&service_words(text))
}

/// The service a command line (`words`: the program, then its arguments)
/// runs.
fn installed_from(words: &[String]) -> Installed {
	let state_dir = words
		.iter()
		.position(|w| w == "--state-dir")
		.and_then(|at| words.get(at + 1))
		.map(PathBuf::from);
	Installed { user: words.iter().any(|w| w == "--user"), state_dir }
}

/// The words of a unit's `ExecStart=`, else a plist's strings (its
/// `ProgramArguments` among them).
#[cfg(unix)]
fn service_words(text: &str) -> Vec<String> {
	if let Some(exec) = text.lines().find_map(|l| l.strip_prefix("ExecStart=")) {
		return systemd_words(exec);
	}
	let options = stencil_xml::ParsingOptions { allow_dtd: true, ..Default::default() };
	let Ok(doc) = stencil_xml::Document::parse_with_options(text, options) else {
		return Vec::new();
	};
	doc.descendants()
		.filter(|node| node.has_tag_name("string"))
		.map(|node| node.child_text().into_owned())
		.collect()
}

/// The files for `service` on this system; `host` is the root of the
/// system whose PAM stacks the profile uses (`/`).
#[cfg(unix)]
fn files(service: &Service<'_>, host: &Path) -> Vec<File> {
	let mut args = Vec::new();
	if service.pass {
		args.push(String::from("--state-dir"));
		args.push(service.state.to_string_lossy().into_owned());
	}
	let restricted = !service.env.is_empty();
	// Proxy URLs may carry credentials.
	let mode = if restricted { 0o600 } else { 0o644 };
	let mut out = Vec::new();
	if service.user.is_none() {
		out.push(File {
			path: service.state.join(policy::POLICY_FILE),
			text: policy_text(service.allow),
			mode: 0o644,
		});
		let pam = if cfg!(target_os = "macos") {
			PAM_MACOS
		} else {
			linux_pam(host)
		};
		out.push(File { path: Path::new("/").join(PAM_PATH), text: String::from(pam), mode: 0o644 });
	}
	if cfg!(target_os = "macos") {
		let (path, log) = match service.user {
			Some((home, _)) => (user_service_path(home), home.join("Library/Logs/tern-remote.log")),
			None => {
				(Path::new("/").join(LAUNCHD_PLIST_PATH), PathBuf::from("/var/log/tern-remote.log"))
			},
		};
		let login = service.user.map(|(_, uid)| {
			args.insert(0, String::from("--user"));
			File {
				path: path.with_file_name("so.stencil.tern.remote-login.plist"),
				text: LOGIN_PLIST.replace("@UID@", &uid.to_string()).replace(
					"@AGENT@",
					&stencil_xml::value(&path.to_string_lossy(), stencil_xml::Escape::Text),
				),
				mode: 0o644,
			}
		});
		out.push(File { path, text: plist(service, &args, &log), mode });
		out.extend(login);
	} else {
		let (path, template) = match service.user {
			Some((home, _)) => (user_service_path(home), USER_UNIT),
			None => (Path::new("/").join(SYSTEMD_UNIT_PATH), UNIT),
		};
		out.push(File { path, text: unit(template, service, &args), mode });
	}
	out
}

/// `template` (a systemd unit) for `service`, run with `args`.
#[cfg(unix)]
fn unit(template: &str, service: &Service<'_>, args: &[String]) -> String {
	let args = args.iter().fold(String::new(), |mut out, a| {
		let _ = write!(out, " {}", systemd_quote(a, true));
		out
	});
	let env = service.env.iter().fold(String::new(), |mut out, (k, v)| {
		let _ = writeln!(out, "Environment={}", systemd_quote(&format!("{k}={v}"), false));
		out
	});
	template
		.replace("@TERN@", &systemd_quote(&service.exe.to_string_lossy(), true))
		.replace("@ARGS@", &args)
		.replace("@ENV@\n", &env)
}

/// The launchd plist for `service`, run with `args`, logging to `log`.
#[cfg(unix)]
fn plist(service: &Service<'_>, args: &[String], log: &Path) -> String {
	let string =
		|s: &str| format!("<string>{}</string>", stencil_xml::value(s, stencil_xml::Escape::Text));
	let args = args.iter().fold(String::new(), |mut out, a| {
		let _ = writeln!(out, "\t\t{}", string(a));
		out
	});
	let env = if service.env.is_empty() {
		String::new()
	} else {
		let vars = service.env.iter().fold(String::new(), |mut out, (k, v)| {
			let _ = writeln!(
				out,
				"\t\t<key>{}</key>\n\t\t{}",
				stencil_xml::value(k, stencil_xml::Escape::Text),
				string(v)
			);
			out
		});
		format!("\t<key>EnvironmentVariables</key>\n\t<dict>\n{vars}\t</dict>\n")
	};
	PLIST
		.replace(
			"@SESSION@\n",
			if service.user.is_some() {
				BACKGROUND
			} else {
				""
			},
		)
		.replace(
			"@TERN@",
			&stencil_xml::value(&service.exe.to_string_lossy(), stencil_xml::Escape::Text),
		)
		.replace("@ARGS@\n", &args)
		.replace("@ENV@\n", &env)
		.replace("@LOG@", &stencil_xml::value(&log.to_string_lossy(), stencil_xml::Escape::Text))
}

/// The policy to install: [`ACCESS`] and an active rule per user in
/// `allow`.
#[cfg(unix)]
fn policy_text(allow: &[String]) -> String {
	let mut text = String::from(ACCESS);
	for user in allow {
		text.push('\n');
		text.push_str(&rule(user, true));
	}
	text
}

/// The rule letting the keys in `user`'s own `authorized_keys` log in as
/// them; `ours` says `tern remote install` wrote it.
#[cfg(unix)]
fn rule(user: &str, ours: bool) -> String {
	let what = if user == "*" {
		stencil_i18n::tr!("daemon.remote_install.keys_user_s_own_ssh_authorized").into_owned()
	} else {
		format!("Keys in {user}'s ~/.ssh/authorized_keys log in as {user}.")
	};
	let by = if ours {
		format!(" (tern remote install --allow {user})")
	} else {
		String::new()
	};
	format!(
		"# {what}{by}\n[[allow]]\nmethod = \"ssh-key\"\nidentity = \"*\"\nusers = [{}]\n",
		toml_string(user)
	)
}

/// `s` as a TOML basic string.
#[cfg(unix)]
fn toml_string(s: &str) -> String {
	let mut out = String::from("\"");
	for c in s.chars() {
		if matches!(c, '"' | '\\') {
			out.push('\\');
		}
		out.push(c);
	}
	out.push('"');
	out
}

/// `s` as one word of a systemd command line (`exec`) or an `Environment=`
/// assignment: quoted when it has to be, with `%` doubled (no specifiers)
/// and on a command line `$` (no variables).
#[cfg(unix)]
fn systemd_quote(s: &str, exec: bool) -> String {
	let escaped = s
		.replace('\\', "\\\\")
		.replace('"', "\\\"")
		.replace('%', "%%");
	// Only command lines expand variables.
	let escaped = if exec {
		escaped.replace('$', "$$")
	} else {
		escaped
	};
	if s.is_empty()
		|| s
			.chars()
			.any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | ';'))
	{
		format!("\"{escaped}\"")
	} else {
		escaped
	}
}

/// The words of a command line [`systemd_quote`] wrote.
#[cfg(unix)]
fn systemd_words(line: &str) -> Vec<String> {
	let mut words = Vec::new();
	let mut chars = line.chars().peekable();
	loop {
		while chars.next_if(|c| c.is_whitespace()).is_some() {}
		let Some(&first) = chars.peek() else {
			return words;
		};
		let quoted = first == '"';
		if quoted {
			chars.next();
		}
		let mut word = String::new();
		while let Some(c) = chars.next() {
			match c {
				'"' if quoted => break,
				c if c.is_whitespace() && !quoted => break,
				'\\' => word.extend(chars.next()),
				'%' | '$' if chars.peek() == Some(&c) => {
					chars.next();
					word.push(c);
				},
				c => word.push(c),
			}
		}
		words.push(word);
	}
}

/// The Linux PAM profile for the system rooted at `host`: Debian's
/// `common-*` stacks where it has them, else Red Hat's `password-auth`.
#[cfg(unix)]
fn linux_pam(host: &Path) -> &'static str {
	if host.join("etc/pam.d/common-account").exists() {
		PAM_DEBIAN
	} else {
		PAM_REDHAT
	}
}

/// `path` below `prefix`.
#[cfg(unix)]
fn under(prefix: &Path, path: &Path) -> PathBuf {
	prefix.join(path.strip_prefix("/").unwrap_or(path))
}

/// Writes `file` under `prefix` unless it exists; whether it wrote it.
#[cfg(unix)]
fn install(prefix: &Path, file: &File) -> io::Result<bool> {
	use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
	let path = under(prefix, &file.path);
	if let Some(dir) = path.parent() {
		fs::create_dir_all(dir)?;
	}
	match fs::OpenOptions::new()
		.write(true)
		.create_new(true)
		.mode(file.mode)
		.open(&path)
	{
		Ok(mut out) => out.write_all(file.text.as_bytes()).map(|()| true),
		Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
		Err(error) => Err(error),
	}
}

/// Upgrades an existing launchd plist without discarding local settings.
/// The system service must also move if its executable isn't the root-only one
/// anymore.
#[cfg(unix)]
fn refresh(file: &mut File, service: &Service<'_>) -> io::Result<bool> {
	if !cfg!(target_os = "macos") && service.user.is_some() {
		return Ok(false);
	}
	let old = match fs::read_to_string(&file.path) {
		Ok(text) => text,
		Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
		Err(error) => return Err(error),
	};
	if service.user.is_none() && stale(&old, service.exe) {
		tracing::info!(path = %file.path.display(), exe = %service.exe.display(), "updated system service program");
	} else if cfg!(target_os = "macos")
		&& let Some(text) = upgrade_plist(&old, service.user.is_some())
	{
		file.mode = fs::metadata(&file.path)?.mode() & 0o7777;
		file.text = text;
	} else {
		return Ok(false);
	}
	replace(file)?;
	Ok(true)
}

/// Parsed `tern remote install` arguments.
#[derive(Debug, Default, PartialEq, Eq)]
struct Args {
	/// `--user`.
	user:    bool,
	/// `--start`: start this user's live service, never a staged or system one.
	start:   bool,
	/// `--at-boot`: also start the macOS user agent after an unattended reboot.
	at_boot: bool,
	/// `--prefix`.
	prefix:  Option<PathBuf>,
	/// `--state-dir`.
	state:   Option<PathBuf>,
	/// `--allow`, in order.
	allow:   Vec<String>,
}

/// Parses the arguments.
fn parse(args: &[String]) -> Result<Args, String> {
	let mut out = Args::default();
	let mut it = args.iter();
	while let Some(arg) = it.next() {
		let mut value = || {
			it.next().ok_or_else(|| {
				stencil_i18n::tr!(
					"daemon.remote_install.needs_value",
					arg = stencil_i18n::Arg::display(&arg),
				)
			})
		};
		match arg.as_str() {
			"--user" => out.user = true,
			"--start" if cfg!(unix) => out.start = true,
			"--at-boot" if cfg!(target_os = "macos") => {
				out.at_boot = true;
				out.start = true;
			},
			"--prefix" => out.prefix = Some(PathBuf::from(value()?)),
			"--state-dir" => {
				let dir = PathBuf::from(value()?);
				if !dir.is_absolute() {
					return Err(stencil_i18n::tr!(
						"daemon.remote_install.state_dir_give_absolute_path",
						dir = stencil_i18n::Arg::display(&dir.display()),
					));
				}
				out.state = Some(dir);
			},
			"--allow" => {
				let user = value()?;
				if user.is_empty() || user.chars().any(char::is_control) {
					return Err(stencil_i18n::tr!(
						"daemon.remote_install.allow_user_name",
						user = format!("{:?}", user),
					));
				}
				out.allow.push(user.clone());
			},
			other => {
				return Err(stencil_i18n::tr!(
					"daemon.remote_install.unknown_argument",
					other = stencil_i18n::Arg::display(&other),
				));
			},
		}
	}
	// Windows hosts have the user service alone, registered rather than
	// written to files.
	if cfg!(windows) {
		out.user = true;
		if out.prefix.is_some() {
			return Err(String::from(
				"--prefix stages the files of a service; on Windows the service is a sign-in entry in \
				 the registry, with no files to stage",
			));
		}
	}
	if out.start && (!out.user || out.prefix.is_some()) {
		let flag = if out.at_boot { "--at-boot" } else { "--start" };
		return Err(stencil_i18n::tr!(
			"daemon.remote_install.needs_user_start_staged_prefix_service",
			flag = stencil_i18n::Arg::display(&flag),
		));
	}
	if out.user && !out.allow.is_empty() {
		return Err(String::from(if cfg!(windows) {
			"--allow is for the system service, which Windows hosts don't have: the service serves \
			 only you, to the keys in your own %USERPROFILE%\\.ssh\\authorized_keys"
		} else {
			"--allow is for the system service; --user serves only you, to the keys in your own \
			 ~/.ssh/authorized_keys"
		}));
	}
	Ok(out)
}

/// The user who ran `sudo`, unless it was root.
#[cfg(unix)]
fn sudo_user() -> Option<String> {
	std::env::var("SUDO_USER")
		.ok()
		.filter(|u| !u.is_empty() && u != "root")
}

/// Asks on the terminal whether `user`'s own keys may log in as them
/// (the answer defaults to yes).
#[cfg(unix)]
fn ask(user: &str) -> bool {
	use std::io::Write as _;
	// A closed terminal must not panic the prompt: nobody can answer, so it
	// reads as "no".
	if write!(
		std::io::stderr().lock(),
		"Tern logins need a rule in access.toml as well as the key in authorized_keys.\nLet the \
		 keys in {user}'s ~/.ssh/authorized_keys log in as {user}? [Y/n] "
	)
	.is_err()
	{
		return false;
	}
	let mut answer = String::new();
	if std::io::stdin().read_line(&mut answer).is_err() {
		return false;
	}
	matches!(answer.trim().to_ascii_lowercase().as_str(), "" | "y" | "yes")
}

/// Whether `policy` lets some key act as `user` (any key in their
/// `authorized_keys`, as `--allow` means).
#[cfg(unix)]
fn admits(policy: &Policy, user: &str) -> bool {
	let privilege = Account::lookup(user).map_or_else(
		|| {
			if user == "root" {
				Privilege::Root
			} else {
				Privilege::User
			}
		},
		|a| Privilege::of(a.uid),
	);
	policy.allows(Method::SshKey, "SHA256:tern-install", user, privilege)
}

/// The loud note that `access` lets nobody in, with the rule letting
/// `example`'s keys in.
#[cfg(unix)]
fn nobody_warning(access: &Path, example: &str) -> String {
	format!(
		"\nWARNING: {} allows nobody: every login will be refused, even with the client's key in \
		 the user's ~/.ssh/authorized_keys. To let {example}'s keys log in as {example}, \
		 add\n\n{}\nto it. It is read afresh for each login.\n",
		access.display(),
		indent(&rule(example, false))
	)
}

/// `text` indented two spaces.
#[cfg(unix)]
fn indent(text: &str) -> String {
	text.lines().fold(String::new(), |mut out, l| {
		let _ = writeln!(out, "  {l}");
		out
	})
}

/// The proxy variables set here.
fn proxy_env() -> Vec<(String, String)> {
	PROXY_VARS
		.iter()
		.filter_map(|&k| {
			let v = std::env::var(k).ok().filter(|v| !v.is_empty())?;
			Some((k.to_owned(), v))
		})
		.collect()
}

/// Makes the host key in `keys` unless there is one, and prints its
/// fingerprint and the endpoint id clients reach the host by.
///
/// # Errors
/// The key could not be read or made.
fn show_host_key(keys: &Path) -> Result<(), String> {
	let host = NodeKey::load_or_create(keys, HOST_KEYS).map_err(|e| {
		stencil_i18n::tr!("daemon.remote_install.host_key", e = stencil_i18n::Arg::display(&e),)
	})?;
	stencil_trace::outln!(
		"{}",
		stencil_i18n::tr!(
			"daemon.remote_install.host_key_2",
			fingerprint = stencil_i18n::Arg::display(&host.fingerprint()),
			value_2 = stencil_i18n::Arg::display(&(keys.join("host_key").display())),
		)
	);
	stencil_trace::outln!(
		"{}",
		stencil_i18n::tr!(
			"daemon.remote_install.endpoint_id_clients_reach_user_endpoint",
			id = stencil_i18n::Arg::display(&host.id()),
		)
	);
	Ok(())
}

/// `tern remote install [--user] [--prefix DIR] [--state-dir DIR] [--allow
/// USER]…`.
#[cfg(unix)]
pub(super) fn main(args: &[String]) -> ExitCode {
	let _span = tracing::debug_span!("remote_install").entered();
	let fail = |message: &str| {
		stencil_trace::errln!(
			"{}",
			stencil_i18n::tr!(
				"daemon.remote_install.install",
				message = stencil_i18n::Arg::display(&message),
			)
		);
		ExitCode::FAILURE
	};
	let args = match parse(args) {
		Ok(args) => args,
		Err(error) => {
			stencil_trace::errln!(
				"{}",
				stencil_i18n::tr!(
					"daemon.remote_install.install_2",
					error = stencil_i18n::Arg::display(&error),
					USAGE = stencil_i18n::Arg::display(&usage()),
				)
			);
			return ExitCode::from(2);
		},
	};
	let prefix = args.prefix.clone().unwrap_or_else(|| PathBuf::from("/"));
	let staging = args.prefix.is_some();
	let exe = match std::env::current_exe().and_then(|e| e.canonicalize()) {
		Ok(exe) => exe,
		Err(error) => return fail(&error.to_string()),
	};
	let root = stencil_os::user::is_root();
	// The system service proper (not staged, not a user's): it runs as root.
	let system = !args.user && !staging && root;
	let exe = if system {
		match service_program(&exe) {
			Ok(exe) => exe,
			Err(why) => return fail(&why),
		}
	} else {
		exe
	};
	let account = if args.user {
		match Account::current() {
			Some(account) => Some(account),
			None => return fail("this user has no password database entry"),
		}
	} else {
		None
	};
	let Some(state) = serve::state_dir(args.user, args.state.as_deref()) else {
		return fail("no config directory for the host key; pass --state-dir DIR");
	};
	if !state.is_absolute() {
		return fail(&stencil_i18n::tr!(
			"daemon.remote_install.state_directory_give_absolute_path",
			state = stencil_i18n::Arg::display(&state.display()),
		));
	}
	if !args.user
		&& !staging
		&& root
		&& let Err(why) = serve::root_only(&state)
	{
		return fail(&why);
	}
	let access = state.join(policy::POLICY_FILE);
	let existing = under(&prefix, &access).exists();
	let mut allow = args.allow.clone();
	if !args.user
		&& allow.is_empty()
		&& !existing
		&& let Some(user) = sudo_user()
		&& std::io::stdin().is_terminal()
		&& std::io::stderr().is_terminal()
		&& ask(&user)
	{
		allow.push(user);
	}
	let env = proxy_env();
	let service = Service {
		exe:   &exe,
		state: &state,
		pass:  args.user || state != Path::new(serve::SYSTEM_STATE_DIR),
		allow: &allow,
		env:   &env,
		user:  account.as_ref().map(|a| (a.home.as_path(), a.uid)),
	};
	let service_file = match &account {
		Some(account) => user_service_path(&account.home),
		None => system_service_path(),
	};
	// Whether the service file in place may be rewritten: the system's, or
	// the user's own, never a staged one.
	let rewrites = system || (args.user && !staging);
	let mut rewrote = false;
	for mut file in files(&service, Path::new("/")) {
		let path = under(&prefix, &file.path);
		if rewrites && file.path == service_file {
			match refresh(&mut file, &service) {
				Ok(true) => {
					stencil_trace::outln!(
						"{}",
						stencil_i18n::tr!(
							"daemon.remote_install.rewrote",
							path = stencil_i18n::Arg::display(&path.display()),
						)
					);
					rewrote = true;
					continue;
				},
				Ok(false) => {},
				Err(error) => return fail(&format!("{}: {error}", path.display())),
			}
		}
		match install(&prefix, &file) {
			Ok(true) => stencil_trace::outln!(
				"{}",
				stencil_i18n::tr!(
					"daemon.remote_install.wrote",
					path = stencil_i18n::Arg::display(&path.display()),
				)
			),
			Ok(false) => stencil_trace::outln!(
				"{}",
				stencil_i18n::tr!(
					"daemon.remote_install.kept",
					path = stencil_i18n::Arg::display(&path.display()),
				)
			),
			Err(error) => return fail(&format!("{}: {error}", path.display())),
		}
	}
	if let Err(why) = show_host_key(&under(&prefix, &state)) {
		return fail(&why);
	}
	if !env.is_empty() {
		let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
		stencil_trace::outln!(
			"{}",
			stencil_i18n::tr!(
				"daemon.remote_install.service_gets_shell_s_relay",
				names = stencil_i18n::Arg::display(&names.join(", ")),
			)
		);
	}
	if let Some(account) = &account {
		if args.start {
			if let Err(why) = super::ensure_sharing_on() {
				return fail(why);
			}
			if let Err(why) = start_user(account) {
				return fail(&why);
			}
			stencil_trace::outln!(
				"{}",
				stencil_i18n::tr!(
					"daemon.remote_install.started_service",
					name = stencil_i18n::Arg::display(&account.name),
				)
			);
			#[cfg(target_os = "macos")]
			if args.at_boot {
				if let Err(error) = cron::register() {
					return fail(&stencil_i18n::tr!(
						"daemon.remote_install.service_started_but_unattended_startup_confirmed",
						error = stencil_i18n::Arg::display(&error),
					));
				}
				stencil_trace::outln!(
					"{}",
					stencil_i18n::tr!("daemon.remote_install.installed_boot_job_crontab_no_desktop",)
				);
			}
		} else {
			user_next(account);
		}
	} else {
		system_next(&under(&prefix, &access), existing, &allow);
	}
	if rewrote && !args.start {
		stencil_trace::outln!(
			"{}",
			stencil_i18n::tr!("daemon.remote_install.restart_running_service_change_apply",)
		);
		if let Some(account) = &account {
			let (job, _) = match launchd_service(Some(account.uid)) {
				Ok(state) => state,
				Err(error) => return fail(&format!("launchctl print: {error}")),
			};
			stencil_trace::outln!("  launchctl bootout {job}; tern remote install --user --start");
		} else if cfg!(target_os = "macos") {
			stencil_trace::outln!(
				"  sudo launchctl bootout system/{LAUNCHD_LABEL}; sudo launchctl bootstrap system \
				 /{LAUNCHD_PLIST_PATH}"
			);
		} else {
			stencil_trace::outln!(
				"  sudo systemctl daemon-reload && sudo systemctl restart {SYSTEMD_UNIT}"
			);
		}
	}
	ExitCode::SUCCESS
}

/// `tern remote install [--user] [--state-dir DIR]` on Windows: registers
/// this user's service to start at sign-in ([`register`]), makes its host
/// key and starts it now ([`start_detached`]) unless sharing is off.
#[cfg(windows)]
pub(super) fn main(args: &[String]) -> ExitCode {
	let _span = tracing::debug_span!("remote_install").entered();
	let fail = |message: &str| {
		stencil_trace::errln!(
			"{}",
			stencil_i18n::tr!(
				"daemon.remote_install.install",
				message = stencil_i18n::Arg::display(&message),
			)
		);
		ExitCode::FAILURE
	};
	let args = match parse(args) {
		Ok(args) => args,
		Err(error) => {
			stencil_trace::errln!(
				"{}",
				stencil_i18n::tr!(
					"daemon.remote_install.install_2",
					error = stencil_i18n::Arg::display(&error),
					USAGE = stencil_i18n::Arg::display(&usage()),
				)
			);
			return ExitCode::from(2);
		},
	};
	let Some(account) = Account::current() else {
		return fail("this user has no name or profile folder");
	};
	let exe = match std::env::current_exe().and_then(|e| e.canonicalize()) {
		Ok(exe) => exe,
		Err(error) => return fail(&error.to_string()),
	};
	let Some(state) = serve::state_dir(true, args.state.as_deref()) else {
		return fail("no config directory for the host key; pass --state-dir DIR");
	};
	if !state.is_absolute() {
		return fail(&stencil_i18n::tr!(
			"daemon.remote_install.state_directory_give_absolute_path",
			state = stencil_i18n::Arg::display(&state.display()),
		));
	}
	match register(&exe, &state) {
		Ok(true) => stencil_trace::outln!(
			"{}",
			stencil_i18n::tr!(
				"daemon.remote_install.wrote_2",
				RUN_KEY = stencil_i18n::Arg::display(&RUN_KEY),
				RUN_VALUE = stencil_i18n::Arg::display(&RUN_VALUE),
			)
		),
		Ok(false) => stencil_trace::outln!(
			"{}",
			stencil_i18n::tr!(
				"daemon.remote_install.kept_2",
				RUN_KEY = stencil_i18n::Arg::display(&RUN_KEY),
				RUN_VALUE = stencil_i18n::Arg::display(&RUN_VALUE),
			)
		),
		Err(why) => return fail(&why),
	}
	if let Err(why) = show_host_key(&state) {
		return fail(&why);
	}
	if let Err(why) = super::ensure_sharing_on() {
		stencil_trace::errln!(
			"{}",
			stencil_i18n::tr!(
				"daemon.remote_install.warning_service_will_refuse_start",
				why = stencil_i18n::Arg::display(&why),
			)
		);
	} else if let Err(why) = start_detached() {
		return fail(&stencil_i18n::tr!(
			"daemon.remote_install.service_did_start",
			why = stencil_i18n::Arg::display(&why),
		));
	} else {
		stencil_trace::outln!("{}", stencil_i18n::tr!("daemon.remote_install.service_runs"));
	}
	let env = proxy_env();
	if !env.is_empty() {
		let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
		stencil_trace::outln!(
			"{}",
			stencil_i18n::tr!(
				"daemon.remote_install.runs_now_shell_s_started_sign",
				names = stencil_i18n::Arg::display(&names.join(", ")),
			)
		);
	}
	user_next(&account);
	ExitCode::SUCCESS
}

/// The arguments the sign-in entry runs Tern with: this user's service on
/// `state`.
#[cfg(windows)]
const fn service_args(state: &str) -> [&str; 5] {
	["remote", "serve", "--user", "--state-dir", state]
}

/// Registers this user's service to start at each sign-in ([`RUN_VALUE`]),
/// running `exe` on `state`; an entry already there is kept, as service
/// files are elsewhere. Whether it wrote one.
///
/// # Errors
/// `state` is no Unicode path, or the registry refused.
#[cfg(windows)]
fn register(exe: &Path, state: &Path) -> Result<bool, String> {
	if sign_in_command().is_some() {
		return Ok(false);
	}
	let state = state.to_str().ok_or_else(|| {
		stencil_i18n::tr!(
			"daemon.remote_install.state_directory_unicode",
			state = stencil_i18n::Arg::display(&state.display()),
		)
	})?;
	stencil_platform::register_login_command(RUN_VALUE, exe, &service_args(state))
		.map(|()| true)
		.map_err(|e| format!(r"{RUN_KEY}\{RUN_VALUE}: {e}"))
}

/// What to do after installing the system service: who may log in, and
/// how to start it.
#[cfg(unix)]
fn system_next(access: &Path, existing: bool, allow: &[String]) {
	let policy = access::load(access).map(|(policy, _)| policy);
	if existing {
		match &policy {
			Ok(policy) => {
				for user in allow.iter().filter(|u| !admits(policy, u)) {
					stencil_trace::errln!(
						"{}",
						stencil_i18n::tr!(
							"daemon.remote_install.note_kept_does_let_s_keys",
							access = stencil_i18n::Arg::display(&access.display()),
							user = stencil_i18n::Arg::display(&user),
							value_2 = stencil_i18n::Arg::display(&(indent(&rule(user, false)))),
						)
					);
				}
			},
			Err(error) => stencil_trace::errln!(
				"{}",
				stencil_i18n::tr!(
					"daemon.remote_install.warning_kept_policy_does_load",
					error = stencil_i18n::Arg::display(&error),
				)
			),
		}
	}
	for user in allow.iter().filter(|u| *u != "*") {
		if Account::lookup(user).is_none() {
			stencil_trace::errln!(
				"{}",
				stencil_i18n::tr!(
					"daemon.remote_install.note_there_no_user_host_rule",
					user = stencil_i18n::Arg::display(&user),
				)
			);
		}
	}
	let nobody = matches!(&policy, Ok(p) if p.is_empty());
	if nobody {
		let example = sudo_user()
			.or_else(|| {
				std::env::var("USER")
					.ok()
					.filter(|u| !u.is_empty() && u != "root")
			})
			.unwrap_or_else(|| String::from("alice"));
		stencil_trace::errln!("{}", nobody_warning(access, &example));
	} else {
		stencil_trace::outln!(
			"{}",
			stencil_i18n::tr!(
				"daemon.remote_install.who_may_log_login_needs_client",
				access = stencil_i18n::Arg::display(&access.display()),
			)
		);
	}
	stencil_trace::outln!("{}", stencil_i18n::tr!("daemon.remote_install.start_service"));
	if cfg!(target_os = "macos") {
		stencil_trace::outln!("  sudo launchctl bootstrap system /{LAUNCHD_PLIST_PATH}");
	} else {
		stencil_trace::outln!(
			"  sudo systemctl daemon-reload && sudo systemctl enable --now {SYSTEMD_UNIT}"
		);
	}
	stencil_trace::outln!(
		"{}",
		stencil_i18n::tr!("daemon.remote_install.later_update_connected_s_settings_hosts",)
	);
}

/// Installs this user's own service as `tern remote install --user` does
/// (files already there are kept) and starts it: "Connect from mobile"'s
/// "Allow connections from your devices" ([`super::pair`]). Blocks.
///
/// # Errors
/// What failed, for people.
#[cfg(unix)]
pub(super) fn enable_user() -> Result<(), String> {
	let _span = tracing::debug_span!("remote_enable_user").entered();
	let exe = std::env::current_exe()
		.and_then(|e| e.canonicalize())
		.map_err(|e| {
			stencil_i18n::tr!(
				"daemon.remote_install.s_own_program",
				e = stencil_i18n::Arg::display(&e),
			)
		})?;
	let account = Account::current().ok_or_else(|| {
		stencil_i18n::tr!("daemon.remote_install.user_has_no_password_database_entry")
	})?;
	let state = serve::state_dir(true, None)
		.ok_or_else(|| stencil_i18n::tr!("daemon.remote_install.no_config_directory_host_key"))?;
	let env = proxy_env();
	let service = Service {
		exe:   &exe,
		state: &state,
		pass:  true,
		allow: &[],
		env:   &env,
		user:  Some((&account.home, account.uid)),
	};
	let root = Path::new("/");
	let service_file = user_service_path(&account.home);
	for mut file in files(&service, root) {
		if file.path == service_file
			&& refresh(&mut file, &service).map_err(|e| format!("{}: {e}", file.path.display()))?
		{
			continue;
		}
		match install(root, &file) {
			Ok(true) => tracing::info!(path = %file.path.display(), "remote service file written"),
			Ok(false) => {},
			Err(error) => return Err(format!("{}: {error}", file.path.display())),
		}
	}
	NodeKey::load_or_create(&state, HOST_KEYS).map_err(|e| {
		stencil_i18n::tr!("daemon.remote_install.host_key", e = stencil_i18n::Arg::display(&e),)
	})?;
	start_user(&account)
}

/// Registers this user's own service to start at sign-in as `tern remote
/// install` does (an entry already there is kept), makes its host key and
/// starts it ([`start_detached`]): "Connect from mobile"'s "Allow
/// connections from your devices" ([`super::pair`]). Blocks.
///
/// # Errors
/// What failed, for people.
#[cfg(windows)]
pub(super) fn enable_user() -> Result<(), String> {
	let _span = tracing::debug_span!("remote_enable_user").entered();
	let exe = std::env::current_exe()
		.and_then(|e| e.canonicalize())
		.map_err(|e| {
			stencil_i18n::tr!(
				"daemon.remote_install.s_own_program",
				e = stencil_i18n::Arg::display(&e),
			)
		})?;
	let state = serve::state_dir(true, None)
		.ok_or_else(|| stencil_i18n::tr!("daemon.remote_install.no_config_directory_host_key"))?;
	if register(&exe, &state)? {
		tracing::info!(value = RUN_VALUE, "remote service sign-in entry written");
	}
	NodeKey::load_or_create(&state, HOST_KEYS).map_err(|e| {
		stencil_i18n::tr!("daemon.remote_install.host_key", e = stencil_i18n::Arg::display(&e),)
	})?;
	start_detached()
}

/// Starts `account`'s installed user service with its service manager
/// (one already running is left so); on Linux without a systemd user
/// manager, runs it detached ([`start_detached`]).
#[cfg(unix)]
fn start_user(account: &Account) -> Result<(), String> {
	let run = |program: &str, args: &[&str]| {
		Command::new(program)
			.args(args)
			.stdin(Stdio::null())
			.stdout(Stdio::null())
			.stderr(Stdio::piped())
			.output()
			.map_err(|e| format!("{program}: {e}"))
	};
	let failed = |output: &Output, what: &str| {
		let said = String::from_utf8_lossy(&output.stderr).trim().to_owned();
		if said.is_empty() {
			format!("{what} failed ({})", output.status)
		} else {
			format!("{what}: {said}")
		}
	};
	if cfg!(target_os = "macos") {
		// A home that has never had a desktop login may have no log directory
		// yet.
		let logs = account.home.join("Library/Logs");
		fs::create_dir_all(&logs).map_err(|e| format!("{}: {e}", logs.display()))?;
		let domain = format!("user/{}", account.uid);
		let old = format!("gui/{}/{LAUNCHD_LABEL}", account.uid);
		if succeeds("/bin/launchctl", &["print", &old]) {
			// Leave only one listener when moving an older install out of Aqua.
			let stopped = run("/bin/launchctl", &["bootout", &old])?;
			if !stopped.status.success() {
				return Err(failed(&stopped, "launchctl bootout"));
			}
		}
		let plist = user_service_path(&account.home);
		let loaded = run("/bin/launchctl", &["bootstrap", &domain, &plist.to_string_lossy()])?;
		if !loaded.status.success() {
			let job = format!("{domain}/{LAUNCHD_LABEL}");
			if !succeeds("/bin/launchctl", &["print", &job]) {
				return Err(failed(&loaded, "launchctl bootstrap"));
			}
			// Already loaded (possibly by the login job). Without -k a running
			// service stays up.
			let started = run("/bin/launchctl", &["kickstart", &job])?;
			if !started.status.success() {
				return Err(failed(&started, "launchctl kickstart"));
			}
		}
	} else if succeeds("systemctl", &["--user", "show-environment"]) {
		let reloaded = run("systemctl", &["--user", "daemon-reload"])?;
		if !reloaded.status.success() {
			return Err(failed(&reloaded, "systemctl --user daemon-reload"));
		}
		let started = run("systemctl", &["--user", "enable", "--now", SYSTEMD_UNIT])?;
		if !started.status.success() {
			return Err(failed(&started, "systemctl --user enable --now"));
		}
	} else {
		start_detached(account)?;
	}
	Ok(())
}

/// At login ([`crate::daemon::LOGIN`]) on Linux, starts this user's
/// installed service detached ([`start_detached`]) when no systemd user
/// manager runs it: under runit, dinit or s6 nothing else would start it
/// after a reboot (tern-sdk#478).
#[cfg(target_os = "linux")]
pub(super) fn start_at_login() {
	let Some(account) = Account::current() else {
		return;
	};
	if !user_service_path(&account.home).is_file() {
		return;
	}
	let managed = Command::new("systemctl")
		.args(["--user", "show-environment"])
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::null())
		.status()
		.is_ok_and(|s| s.success());
	if managed {
		return;
	}
	match start_detached(&account) {
		Ok(()) => tracing::info!("remote user service started at login"),
		Err(why) => tracing::warn!(%why, "cannot start the remote user service at login"),
	}
}

/// Runs `account`'s installed user service as its unit's `ExecStart=` says,
/// for an init system Tern has no unit for (dinit, runit, s6) or a login
/// the systemd user manager does not run for: in a session of its own, its
/// output in [`DETACHED_LOG`], until it stops or the machine restarts. One
/// already running is left so. Blocks for [`DETACHED_GRACE`].
///
/// # Errors
/// The unit cannot be read or names no program, the log cannot be created,
/// the program cannot start, or it stopped within [`DETACHED_GRACE`] (the
/// last line it printed says why).
#[cfg(unix)]
fn start_detached(account: &Account) -> Result<(), String> {
	if serving(account.uid) {
		return Ok(());
	}
	let unit = user_service_path(&account.home);
	let text = fs::read_to_string(&unit).map_err(|e| format!("{}: {e}", unit.display()))?;
	let words = service_words(&text);
	let (program, args) = words.split_first().ok_or_else(|| {
		stencil_i18n::tr!(
			"daemon.remote_install.names_no_program",
			unit = stencil_i18n::Arg::display(&unit.display()),
		)
	})?;
	run_detached(program, args)
}

/// Runs this user's service as its sign-in entry ([`RUN_VALUE`]) says,
/// now rather than at the next sign-in: without a console, out of an `ssh`
/// session's job (so it outlives the session that set it up), its output
/// in [`DETACHED_LOG`], until it stops or Windows ends it (signing out,
/// restarting). One already running, elevated ones included, is left so.
/// Blocks for [`DETACHED_GRACE`].
///
/// # Errors
/// There is no entry or it names no program, the log cannot be created,
/// the program cannot start, or it stopped within [`DETACHED_GRACE`] (the
/// last line it printed says why).
#[cfg(windows)]
pub(super) fn start_detached() -> Result<(), String> {
	if super::control::find() != super::control::Found::Nothing {
		return Ok(());
	}
	let words = sign_in_command().ok_or_else(|| {
		stencil_i18n::tr!(
			"daemon.remote_install.missing_run_install",
			RUN_KEY = stencil_i18n::Arg::display(&RUN_KEY),
			RUN_VALUE = stencil_i18n::Arg::display(&RUN_VALUE),
		)
	})?;
	let (program, args) = words.split_first().ok_or_else(|| {
		stencil_i18n::tr!(
			"daemon.remote_install.names_no_program_2",
			RUN_KEY = stencil_i18n::Arg::display(&RUN_KEY),
			RUN_VALUE = stencil_i18n::Arg::display(&RUN_VALUE),
		)
	})?;
	run_detached(program, args)
}

/// Runs `program` with `args` detached
/// ([`stencil_os::process::spawn_detached`]), its output in
/// [`DETACHED_LOG`]; reaped once it stops. Blocks for [`DETACHED_GRACE`].
///
/// # Errors
/// The log cannot be created, the program cannot start, or it stopped
/// within [`DETACHED_GRACE`] (the last line it printed says why).
fn run_detached(program: &str, args: &[String]) -> Result<(), String> {
	let dir = user::Env::current()
		.state_dir("Tern")
		.ok_or_else(|| stencil_i18n::tr!("daemon.remote_install.no_state_directory_service_s_log"))?;
	let log = dir.join(DETACHED_LOG);
	let output = fs::create_dir_all(&dir)
		.and_then(|()| fs::File::create(&log))
		.map_err(|e| format!("{}: {e}", log.display()))?;
	let stderr = output
		.try_clone()
		.map_err(|e| format!("{}: {e}", log.display()))?;
	let mut command = Command::new(program);
	command
		.args(args)
		.stdin(Stdio::null())
		.stdout(output)
		.stderr(stderr);
	let mut child =
		stencil_os::process::spawn_detached(&mut command).map_err(|e| format!("{program}: {e}"))?;
	tracing::info!(pid = child.id(), "remote service started detached");
	let deadline = Instant::now() + DETACHED_GRACE;
	while Instant::now() < deadline {
		match child.try_wait() {
			Ok(None) => thread::sleep(DETACHED_TICK),
			Ok(Some(status)) => {
				let said = fs::read_to_string(&log).unwrap_or_default();
				let last = said.lines().rev().map(str::trim).find(|l| !l.is_empty());
				return Err(last.map_or_else(
					|| format!("Tern's remote service stopped ({status})"),
					str::to_owned,
				));
			},
			Err(error) => return Err(format!("{program}: {error}")),
		}
	}
	// Reaped once it stops; if this process leaves first, init takes it over.
	Builder::new("tern-remote-reap", Qos::Background)
		.spawn(move || {
			let _ = child.wait();
		})
		.map_err(|e| {
			stencil_i18n::tr!(
				"daemon.remote_install.s_service_runs_but",
				e = stencil_i18n::Arg::display(&e),
			)
		})?;
	Ok(())
}

/// Whether a `tern remote serve --user` of user `uid` runs, as `/proc`
/// lists it: one [`start_detached`] started, or one started by hand.
#[cfg(unix)]
fn serving(uid: libc::uid_t) -> bool {
	let Ok(procs) = fs::read_dir("/proc") else {
		return false;
	};
	procs.flatten().any(|entry| {
		entry
			.file_name()
			.to_str()
			.is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
			&& entry.metadata().is_ok_and(|m| m.uid() == uid)
			&& fs::read(entry.path().join("cmdline")).is_ok_and(|cmdline| serves_user(&cmdline))
	})
}

/// Whether `cmdline` (`/proc/PID/cmdline`: its arguments, each ended by a
/// NUL) runs `tern remote serve --user`, whatever the program's path.
#[cfg(unix)]
fn serves_user(cmdline: &[u8]) -> bool {
	let mut args = cmdline.split(|&b| b == 0).skip(1);
	args.next() == Some(b"remote".as_slice())
		&& args.next() == Some(b"serve".as_slice())
		&& args.any(|arg| arg == b"--user")
}

/// Whether `program args…` runs and succeeds, its input and output
/// discarded. Blocks.
#[cfg(unix)]
fn succeeds(program: &str, args: &[&str]) -> bool {
	Command::new(program)
		.args(args)
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::null())
		.status()
		.is_ok_and(|s| s.success())
}

/// The launchd job and its `print` response: the system's when `uid` is absent,
/// otherwise the user's background job. An installation not yet moved from Aqua
/// is still manageable.
#[cfg(unix)]
pub(super) fn launchd_service(uid: Option<libc::uid_t>) -> io::Result<(String, Output)> {
	let print = |job: String| {
		let output = Command::new("/bin/launchctl")
			.args(["print", &job])
			.stdin(Stdio::null())
			.output()?;
		Ok((job, output))
	};
	let Some(uid) = uid else {
		return print(format!("system/{LAUNCHD_LABEL}"));
	};
	let background = print(format!("user/{uid}/{LAUNCHD_LABEL}"))?;
	if !background.1.status.success() {
		let aqua = print(format!("gui/{uid}/{LAUNCHD_LABEL}"))?;
		if aqua.1.status.success() {
			return Ok(aqua);
		}
	}
	Ok(background)
}

/// Whether this user's own service runs now, as its service manager says;
/// on Linux, also one outside systemd ([`serving`]). Blocks.
#[cfg(unix)]
pub(super) fn user_running() -> bool {
	let Some(account) = Account::current() else {
		return false;
	};
	if cfg!(target_os = "macos") {
		launchd_service(Some(account.uid)).is_ok_and(|(_, out)| {
			out.status.success()
				&& String::from_utf8_lossy(&out.stdout)
					.lines()
					.any(|l| l == "\tstate = running")
		})
	} else {
		succeeds("systemctl", &["--user", "is-active", "--quiet", SYSTEMD_UNIT])
			|| serving(account.uid)
	}
}

/// Whether this user's own service runs now, as its pipe says
/// ([`super::control::find`]): elevated ones too. Blocks.
#[cfg(windows)]
pub(super) fn user_running() -> bool {
	super::control::find() != super::control::Found::Nothing
}

/// Restarts this user's own service when the process serving it runs a
/// build an update has replaced since it started: a service started at
/// sign-in runs as long as the session (an always-on PC keeps it for
/// weeks) while updates swap the program under it, so it lacks what came
/// since. Whether it restarted. Blocks.
///
/// # Errors
/// It could not be stopped ([`super::control::stop`]) or started again.
#[cfg(windows)]
pub(super) fn restart_replaced_user() -> Result<bool, String> {
	let Some(program) = sign_in_command().and_then(|words| words.into_iter().next()) else {
		return Ok(false);
	};
	let program = PathBuf::from(program);
	let super::control::Found::Serving(pid) = super::control::find() else {
		return Ok(false);
	};
	if !runs_replaced(pid, &program) {
		return Ok(false);
	}
	tracing::info!(pid, program = %program.display(), "the remote service runs a replaced build");
	super::update::restart(true).map(|()| true)
}

/// Restarts this user's own service when the process serving it runs a
/// build an update has replaced since it started: the service manager
/// keeps the process it started (an always-on Mac runs it for weeks) while
/// updates swap the program under it, so it lacks what came since (one
/// from before Connect from mobile ignores the code a phone brings and
/// refuses the phone), and on macOS it holds another code identity than
/// the build installed (`runs_other_identity`), which Local Network
/// privacy refuses once the update is approved in its stead. Whether it
/// restarted. Blocks.
///
/// # Errors
/// The service manager could not be asked to restart it, or failed.
#[cfg(unix)]
pub(super) fn restart_replaced_user() -> Result<bool, String> {
	let Some(account) = Account::current() else {
		return Ok(false);
	};
	let Ok(text) = fs::read_to_string(user_service_path(&account.home)) else {
		return Ok(false);
	};
	let words = service_words(&text);
	let Some(program) = words
		.array_windows()
		.find(|[_, verb, mode]| verb == "remote" && mode == "serve")
		.map(|[program, _, _]| PathBuf::from(program))
	else {
		return Ok(false);
	};
	let Some(pid) = user_pid(&account) else {
		return Ok(false);
	};
	#[cfg(target_os = "macos")]
	let replaced = runs_other_identity(pid, &program);
	#[cfg(not(target_os = "macos"))]
	let replaced = runs_replaced(pid, &program);
	if !replaced {
		return Ok(false);
	}
	tracing::info!(pid, program = %program.display(), "the remote service runs a replaced build");
	super::update::restart(true).map(|()| true)
}

/// The main process of this user's own service, as its service manager
/// says (`None`: none runs, or one outside systemd).
#[cfg(unix)]
fn user_pid(account: &Account) -> Option<u32> {
	let (output, key) = if cfg!(target_os = "macos") {
		(launchd_service(Some(account.uid)).ok()?.1, "pid = ")
	} else {
		let output = Command::new("systemctl")
			.args(["--user", "show", "-p", "MainPID", SYSTEMD_UNIT])
			.stdin(Stdio::null())
			.stderr(Stdio::null())
			.output()
			.ok()?;
		(output, "MainPID=")
	};
	if !output.status.success() {
		return None;
	}
	String::from_utf8_lossy(&output.stdout)
		.lines()
		.find_map(|line| line.trim().strip_prefix(key))
		.and_then(|pid| pid.trim().parse().ok())
		.filter(|&pid| pid != 0)
}

/// Whether process `pid` runs an older build than the program: the file it
/// started from was renamed aside by an update ([`crate::update::replaced`])
/// or deleted since (`/proc/PID/exe` follows it).
#[cfg(all(unix, not(target_os = "macos")))]
fn runs_replaced(pid: u32, _program: &Path) -> bool {
	fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|exe| {
		crate::update::replaced(&exe) || exe.to_string_lossy().ends_with(" (deleted)")
	})
}

/// Whether process `pid` runs an older build than `program` holds now: it
/// started before the program file last changed (an update renames a new
/// one into place: [`stencil_os::fs::changed`]).
#[cfg(windows)]
fn runs_replaced(pid: u32, program: &Path) -> bool {
	match (stencil_os::process::started(pid), stencil_os::fs::changed(program)) {
		(Some(started), Some(changed)) => started < changed,
		_ => false,
	}
}

/// What to do after installing `account`'s user service, which
/// [`start_detached`] started.
#[cfg(windows)]
fn user_next(account: &Account) {
	stencil_trace::outln!(
		"{}",
		stencil_i18n::tr!(
			"daemon.remote_install.who_may_log_keys_only",
			value_1 =
				stencil_i18n::Arg::display(&(account.home.join(r".ssh\authorized_keys").display())),
			name = stencil_i18n::Arg::display(&account.name),
		)
	);
	stencil_trace::outln!(
		"{}",
		stencil_i18n::tr!("daemon.remote_install.starts_each_time_you_sign_windows",)
	);
	stencil_trace::outln!(
		"{}",
		stencil_i18n::tr!(
			"daemon.remote_install.windows_firewall_may_block_inbound_udp",
			port = stencil_i18n::Arg::display(&super::DEFAULT_PORT),
		)
	);
	stencil_trace::outln!(
		"{}",
		stencil_i18n::tr!("daemon.remote_install.later_update_brings_newest_build",)
	);
}

/// What to do after installing `account`'s user service.
#[cfg(unix)]
fn user_next(account: &Account) {
	if let Err(why) = super::ensure_sharing_on() {
		stencil_trace::errln!(
			"{}",
			stencil_i18n::tr!(
				"daemon.remote_install.warning_service_will_refuse_start",
				why = stencil_i18n::Arg::display(&why),
			)
		);
	}
	stencil_trace::outln!(
		"{}",
		stencil_i18n::tr!(
			"daemon.remote_install.who_may_log_keys_only",
			value_1 =
				stencil_i18n::Arg::display(&(account.home.join(".ssh/authorized_keys").display())),
			name = stencil_i18n::Arg::display(&account.name),
		)
	);
	stencil_trace::outln!("{}", stencil_i18n::tr!("daemon.remote_install.start"));
	if cfg!(target_os = "macos") {
		stencil_trace::outln!("  tern remote install --user --start");
		stencil_trace::outln!(
			"{}",
			stencil_i18n::tr!("daemon.remote_install.start_now_boot_without_sudo_install",)
		);
	} else {
		stencil_trace::outln!(
			"  systemctl --user daemon-reload && systemctl --user enable --now {SYSTEMD_UNIT}"
		);
		stencil_trace::outln!(
			"{}",
			stencil_i18n::tr!(
				"daemon.remote_install.have_start_boot_without_logging_loginctl",
				name = stencil_i18n::Arg::display(&account.name),
			)
		);
	}
	stencil_trace::outln!(
		"{}",
		stencil_i18n::tr!("daemon.remote_install.later_update_brings_newest_build",)
	);
}

#[cfg(test)]
mod tests {
	use super::*;

	#[cfg(unix)]
	#[test]
	fn the_system_service_runs_a_root_only_tern_else_a_copy() {
		let exe = PathBuf::from("/usr/bin/tern");
		assert_eq!(program(Ok(exe.clone())), Program::Here(exe));
		let why = String::from("/home/a/.local/bin/tern: /home/a is owned by uid 501");
		assert_eq!(program(Err(why.clone())), Program::Copy(why));
	}

	#[cfg(unix)]
	#[test]
	fn a_service_file_naming_another_program_is_rewritten() {
		let files = files(&system(&[], &[]), Path::new("/"));
		let unit = files
			.iter()
			.find(|f| f.path == system_service_path())
			.expect("the service file");
		assert!(!stale(&unit.text, Path::new("/usr/local/bin/tern")), "{}", unit.text);
		assert!(stale(&unit.text, Path::new("/usr/local/lib/tern-remote/tern")));
		assert!(stale("garbage", Path::new("/usr/local/bin/tern")), "names no program");
	}

	#[cfg(unix)]
	#[test]
	fn a_property_list_from_before_gains_materialize_dataless_files_and_keeps_the_rest() {
		let current = plist(&system(&[], &[]), &[], Path::new("/var/log/tern-remote.log"));
		assert_eq!(upgrade_plist(&current, false), None, "a new install has the key");
		let before = current.replace(DATALESS, "");
		let added = upgrade_plist(&before, false).expect("an older plist lacks it");
		assert_eq!(added.matches("<key>MaterializeDatalessFiles</key>").count(), 1);
		assert!(added.trim_end().ends_with("<true/>\n</dict>\n</plist>"), "{added}");
		assert_eq!(runs(&added), runs(&before), "it runs the same program");
		assert_eq!(installed_in(&added), installed_in(&before));
		assert_eq!(upgrade_plist(&added, false), None, "a second install changes nothing");
		let off = current.replace(
			"<key>MaterializeDatalessFiles</key>\n\t<true/>",
			"<key>MaterializeDatalessFiles</key>\n\t<false/>",
		);
		assert_eq!(upgrade_plist(&off, false), None, "a choice to turn it off stays");
		assert_eq!(upgrade_plist(UNIT, true), None, "a systemd unit is no property list");
	}

	/// A system service for `/usr/local/bin/tern` in `/etc/tern`.
	#[cfg(unix)]
	fn system<'a>(allow: &'a [String], env: &'a [(String, String)]) -> Service<'a> {
		Service {
			exe: Path::new("/usr/local/bin/tern"),
			state: Path::new(serve::SYSTEM_STATE_DIR),
			pass: false,
			allow,
			env,
			user: None,
		}
	}

	/// Whether `text` has no placeholder left.
	#[cfg(unix)]
	fn filled(text: &str) -> bool {
		!["@TERN@", "@ARGS@", "@ENV@", "@LOG@", "@SESSION@", "@UID@", "@AGENT@"]
			.iter()
			.any(|p| text.contains(p))
	}

	/// The service file among `files`.
	#[cfg(unix)]
	fn service_file(files: &[File]) -> &File {
		files
			.iter()
			.find(|f| {
				let p = f.path.to_string_lossy();
				p.contains("Launch") || p.contains("systemd")
			})
			.expect("a service")
	}

	#[cfg(unix)]
	#[test]
	fn install_writes_each_file_once_and_keeps_existing_ones() {
		let dir = tempfile::tempdir().expect("tmp");
		let files = files(&system(&[], &[]), Path::new("/"));
		let service = service_file(&files);
		assert!(service.text.contains("/usr/local/bin/tern") && filled(&service.text));
		assert!(!service.text.contains("--state-dir"), "the default needs no flag");
		std::fs::create_dir_all(dir.path().join("etc/tern")).expect("mkdir");
		std::fs::write(dir.path().join("etc/tern/access.toml"), "# mine\n").expect("policy");
		for file in &files {
			let wrote = install(dir.path(), file).expect("installs");
			assert_eq!(wrote, !file.path.ends_with("access.toml"), "{}", file.path.display());
		}
		assert_eq!(
			std::fs::read_to_string(dir.path().join("etc/tern/access.toml")).expect("read"),
			"# mine\n",
			"a policy is never overwritten"
		);
		assert!(
			files
				.iter()
				.all(|f| !install(dir.path(), f).expect("again")),
			"a second run changes nothing"
		);
		// Without --allow the policy allows nobody.
		let (policy, _) = access::parse(&policy_text(&[])).expect("parses");
		assert!(policy.is_empty());
	}

	#[cfg(unix)]
	#[test]
	fn allow_writes_a_rule_letting_that_users_keys_act_as_them_only() {
		let dir = tempfile::tempdir().expect("tmp");
		let prefix = dir.path().join("root");
		let state = dir.path().join("state");
		let args = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
		let parsed = parse(&args(&["--state-dir", &state.to_string_lossy(), "--allow", "alice"]))
			.expect("parses");
		assert_eq!(parsed.allow, ["alice"]);
		let service = Service { state: &state, pass: true, ..system(&parsed.allow, &[]) };
		for file in files(&service, Path::new("/")) {
			assert!(install(&prefix, &file).expect("installs"));
		}
		let access = under(&prefix, &state.join(policy::POLICY_FILE));
		let (policy, _) = access::load(&access).expect("the loader accepts it");
		assert!(policy.allows(Method::SshKey, "SHA256:alices-key", "alice", Privilege::User));
		assert!(
			!policy.allows(Method::SshKey, "SHA256:alices-key", "bob", Privilege::User),
			"only alice"
		);
		assert!(
			!policy.allows(Method::Tailscale, "alice@github", "alice", Privilege::User),
			"only keys"
		);
		assert!(!policy.allows(Method::SshKey, "SHA256:alices-key", "root", Privilege::Root));
		assert_eq!(policy.default_user(Method::SshKey, "SHA256:alices-key"), Some("alice"));
		// The service is told where its state is.
		let unit = if cfg!(target_os = "macos") {
			prefix.join(LAUNCHD_PLIST_PATH)
		} else {
			prefix.join(SYSTEMD_UNIT_PATH)
		};
		let text = std::fs::read_to_string(unit).expect("the service");
		assert_eq!(installed_in(&text), Installed { user: false, state_dir: Some(state) });
		assert!(parse(&args(&["--state-dir", "relative"])).is_err(), "the unit needs a full path");
		assert!(parse(&args(&["--user", "--allow", "alice"])).is_err(), "user mode serves only you");
		assert!(parse(&args(&["--start"])).is_err(), "never start a system service");
		assert!(parse(&args(&["--at-boot"])).is_err(), "never schedule a system service");
		assert!(
			parse(&args(&["--user", "--at-boot", "--prefix", "/tmp/stage"])).is_err(),
			"never schedule a staged job"
		);
		assert!(
			parse(&args(&["--user", "--start", "--prefix", "/tmp/stage"])).is_err(),
			"never start a staged job"
		);
	}

	#[cfg(unix)]
	#[test]
	fn without_a_choice_the_policy_allows_nobody_and_the_warning_says_how_to_fix_it() {
		let (policy, _) = access::parse(&policy_text(&[])).expect("parses");
		assert!(policy.is_empty(), "never allow-all by default");
		let warning = nobody_warning(Path::new("/etc/tern/access.toml"), "carol");
		assert!(warning.contains("allows nobody"), "{warning}");
		// Rerunning would keep the policy as it is: the only fix is the edit.
		assert!(!warning.contains("--allow"), "{warning}");
		// The rule it prints is one the loader accepts and that lets carol in.
		let printed = warning
			.lines()
			.skip_while(|l| !l.contains("Keys in carol's"))
			.take_while(|l| !l.trim().is_empty())
			.map(str::trim)
			.collect::<Vec<_>>()
			.join("\n");
		let (fixed, _) = access::parse(&printed).expect("a valid rule");
		assert!(fixed.allows(Method::SshKey, "SHA256:k", "carol", Privilege::User), "{printed}");
		assert!(!fixed.allows(Method::SshKey, "SHA256:k", "dave", Privilege::User), "{printed}");
		assert!(!admits(&policy, "carol") && admits(&fixed, "carol"));
	}

	#[cfg(unix)]
	#[test]
	fn a_user_service_starts_with_the_users_manager_without_sudo() {
		let home = Path::new("/home/alice");
		let env = [(String::from("HTTPS_PROXY"), String::from("http://u:p@proxy:3128"))];
		let service = Service {
			exe:   Path::new("/home/alice/.local/bin/tern"),
			state: Path::new("/home/alice/.config/tern"),
			pass:  true,
			allow: &[],
			env:   &env,
			user:  Some((home, 501)),
		};
		let files = files(&service, Path::new("/"));
		assert!(files.iter().all(|f| f.path.starts_with(home)), "no PAM profile or system policy");
		let file = files
			.iter()
			.find(|f| f.path == user_service_path(home))
			.expect("user service");
		assert_eq!(file.mode, 0o600, "proxy credentials stay private");
		assert!(filled(&file.text));
		assert_eq!(installed_in(&file.text), Installed {
			user:      true,
			state_dir: Some(PathBuf::from("/home/alice/.config/tern")),
		});
		if cfg!(target_os = "macos") {
			// An installed Aqua job is moved without changing its key, command or
			// proxy.
			let old = file.text.replace(BACKGROUND, "");
			let upgraded = upgrade_plist(&old, true).expect("older user agent");
			assert!(upgraded.contains(BACKGROUND));
			assert_eq!(installed_in(&upgraded), installed_in(&old));
			assert_eq!(upgraded.replace(BACKGROUND, ""), old);
			assert_eq!(upgrade_plist(&upgraded, true), None);
		}
		// The systemd user unit (what Linux installs), whatever this OS.
		let text = unit(USER_UNIT, &service, &[
			String::from("--state-dir"),
			String::from("/home/alice/.config/tern"),
		]);
		assert!(filled(&text));
		let exec = text
			.lines()
			.find_map(|l| l.strip_prefix("ExecStart="))
			.expect("ExecStart");
		assert_eq!(systemd_words(exec), [
			"/home/alice/.local/bin/tern",
			"remote",
			"serve",
			"--user",
			"--state-dir",
			"/home/alice/.config/tern"
		]);
		let wanted: Vec<&str> = text
			.lines()
			.filter(|l| l.starts_with("WantedBy="))
			.collect();
		assert_eq!(wanted, ["WantedBy=default.target"], "user managers never start multi-user");
		assert!(text.contains("\nKillMode=process\n"), "the session daemon outlives a stop");
		assert!(text.contains("\nEnvironment=HTTPS_PROXY=http://u:p@proxy:3128\n"));
	}

	/// The values of `key` in `section` of the systemd unit `text`.
	#[cfg(all(unix, not(target_os = "macos")))]
	fn settings<'a>(text: &'a str, section: &str, key: &str) -> Vec<&'a str> {
		text
			.lines()
			.skip_while(|l| *l != section)
			.skip(1)
			.take_while(|l| !l.starts_with('['))
			.filter_map(|l| l.split_once('='))
			.filter_map(|(k, value)| (k == key).then_some(value))
			.collect()
	}

	#[cfg(all(unix, not(target_os = "macos")))]
	#[test]
	fn an_oom_kill_in_a_shell_stops_neither_installed_service() {
		let system = system(&[], &[]);
		let user = Service { user: Some((Path::new("/home/alice"), 501)), ..system };
		for service in [system, user] {
			let files = files(&service, Path::new("/"));
			let unit = service_file(&files);
			assert_eq!(
				settings(&unit.text, "[Service]", "OOMPolicy"),
				["continue"],
				"{}",
				unit.path.display()
			);
		}
	}

	#[cfg(unix)]
	#[test]
	fn state_directories_with_awkward_names_survive_the_service_file() {
		for dir in ["/home/me/tern state", "/srv/100%/$HOME/\"x\"", "/a&b<c>"] {
			let service = Service { state: Path::new(dir), pass: true, ..system(&[], &[]) };
			let files = files(&service, Path::new("/"));
			let installed = installed_in(&service_file(&files).text);
			assert_eq!(installed.state_dir, Some(PathBuf::from(dir)));
			// The systemd unit too, whatever this OS installs.
			let text = unit(UNIT, &service, &[String::from("--state-dir"), String::from(dir)]);
			assert_eq!(installed_in(&text).state_dir, Some(PathBuf::from(dir)), "{text}");
		}
	}

	#[test]
	fn a_sign_in_entry_says_which_service_it_runs() {
		let words = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
		let state = r"C:\Users\a b\AppData\Roaming\tern";
		let program = r"C:\Users\a b\AppData\Local\Programs\Tern\tern.exe";
		assert_eq!(
			installed_from(&words(&[program, "remote", "serve", "--user", "--state-dir", state])),
			Installed { user: true, state_dir: Some(PathBuf::from(state)) }
		);
		// One edited by hand to the default state directory.
		assert_eq!(installed_from(&words(&[program, "remote", "serve", "--user"])), Installed {
			user:      true,
			state_dir: None,
		});
	}

	/// The sign-in entry runs this user's service on the state directory it
	/// names, whatever its name.
	#[cfg(windows)]
	#[test]
	fn the_sign_in_entry_runs_the_user_service_on_its_state_directory() {
		let state = r"C:\Users\a b\AppData\Roaming\tern\";
		let mut words = vec![String::from(r"C:\tern.exe")];
		words.extend(service_args(state).map(String::from));
		assert_eq!(installed_from(&words), Installed {
			user:      true,
			state_dir: Some(PathBuf::from(state)),
		});
		assert_eq!(parse(&[]).map(|args| args.user), Ok(true), "--user is implied");
		assert!(parse(&[String::from("--allow"), String::from("alice")]).is_err());
		assert!(parse(&[String::from("--prefix"), String::from(r"C:\stage")]).is_err());
	}

	#[cfg(unix)]
	#[test]
	fn only_a_user_service_counts_as_one_running_outside_systemd() {
		assert!(serves_user(b"/home/me/.local/bin/tern\0remote\0serve\0--user\0"));
		assert!(serves_user(b"tern\0remote\0serve\0--state-dir\0/home/me/s\0--user\0"));
		// The system service, other remote commands and stray words don't.
		assert!(!serves_user(b"/usr/bin/tern\0remote\0serve\0"));
		assert!(!serves_user(b"tern\0remote\0install\0--user\0"));
		assert!(!serves_user(b"tern\0--user\0remote\0serve\0"));
		// A zombie's command line is empty.
		assert!(!serves_user(b""));
	}

	#[cfg(unix)]
	#[test]
	fn the_pam_profile_follows_the_host_not_the_staging_prefix() {
		let debian = tempfile::tempdir().expect("tmp");
		std::fs::create_dir_all(debian.path().join("etc/pam.d")).expect("mkdir");
		std::fs::write(debian.path().join("etc/pam.d/common-account"), "").expect("stack");
		assert_eq!(linux_pam(debian.path()), PAM_DEBIAN);
		let redhat = tempfile::tempdir().expect("tmp");
		assert_eq!(linux_pam(redhat.path()), PAM_REDHAT);
		// Staging into an empty prefix on a Debian host still stages the
		// Debian profile.
		if !cfg!(target_os = "macos") {
			let staged = files(&system(&[], &[]), debian.path());
			let pam = staged
				.iter()
				.find(|f| f.path == Path::new("/").join(PAM_PATH))
				.expect("a PAM profile");
			assert_eq!(pam.text, PAM_DEBIAN);
		}
		// Every profile carries the credential stack pam_setcred needs and
		// the account checks.
		for profile in [PAM_DEBIAN, PAM_REDHAT, PAM_MACOS] {
			let has = |kind: &str| {
				profile.lines().any(|l| {
					l.split_whitespace().next() == Some(kind)
						|| l.starts_with(&format!("@include common-{kind}"))
				})
			};
			assert!(has("auth") && has("account") && has("session"), "{profile}");
		}
	}

	/// A service process that started before its program file was made
	/// (an update made it since) runs a replaced build; one started after
	/// it runs the installed one.
	#[cfg(target_os = "macos")]
	#[test]
	fn a_service_started_before_its_program_was_made_runs_a_replaced_build() {
		use crate::daemon::process::runs_replaced;
		let dir = tempfile::tempdir().expect("tmp");
		let before = dir.path().join("before");
		fs::write(&before, "old").expect("write");
		thread::sleep(Duration::from_millis(20));
		let mut child = Command::new("/bin/sleep").arg("5").spawn().expect("sleep");
		thread::sleep(Duration::from_millis(20));
		let after = dir.path().join("after");
		fs::write(&after, "new").expect("write");
		let (old, new) = (runs_replaced(child.id(), &before), runs_replaced(child.id(), &after));
		let _ = child.kill();
		let _ = child.wait();
		assert!(!old, "it started after its program was made");
		assert!(new, "its program was made after it started");
	}

	/// A service process whose program an update renamed aside runs a
	/// replaced build.
	#[cfg(target_os = "linux")]
	#[test]
	fn a_service_whose_program_was_set_aside_runs_a_replaced_build() {
		use std::io::{Read as _, Write as _};

		let dir = tempfile::tempdir().expect("tmp");
		let program = dir.path().join("cat");
		fs::copy("/bin/cat", &program).expect("copy");
		let mut child = Command::new(&program)
			.stdin(Stdio::piped())
			.stdout(Stdio::piped())
			.spawn()
			.expect("cat");
		// `spawn` can return before `/proc/PID/exe` names the new program: its
		// echo shows that it runs.
		let mut echo = [0];
		child
			.stdin
			.as_mut()
			.expect("stdin")
			.write_all(b"x")
			.expect("write");
		child
			.stdout
			.as_mut()
			.expect("stdout")
			.read_exact(&mut echo)
			.expect("echo");
		let current = runs_replaced(child.id(), &program);
		fs::rename(&program, dir.path().join(".cat.old-1")).expect("set aside");
		let aside = runs_replaced(child.id(), &program);
		let exe = fs::read_link(format!("/proc/{}/exe", child.id()));
		let _ = child.kill();
		let _ = child.wait();
		assert!(!current, "it runs the program as installed");
		assert!(aside, "its program was set aside, but it runs {exe:?}");
	}
}
