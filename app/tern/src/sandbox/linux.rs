//! The Linux sandbox: a systemd user scope per tab (`<name>.scope`), whose
//! cgroup holds the tab's programs to its ceilings (`CPUQuota`,
//! `MemoryMax`, no swap).
//!
//! The first launcher of a sandbox makes the scope with `systemd-run --user
//! --scope`, which moves it into the new cgroup and runs this executable
//! again as `tern sandbox --joined FD …`; that run checks its cgroup
//! enforces the ceilings, lets go of the lock (`FD`, kept open across the
//! `exec`s so the next launcher waits until the scope exists) and becomes
//! the program. Later launchers set the scope's ceilings again (the tab's
//! may have changed), move themselves into its cgroup and become the
//! program. A ceiling a systemd too old to delegate its controller to the
//! user can't enforce is said on the pane; no user manager is an error.

use std::{
	ffi::OsStr,
	fs, io,
	os::{
		fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
		unix::process::CommandExt as _,
	},
	path::{Path, PathBuf},
	process::{Command, ExitCode, Stdio},
};

use stencil_trace::errln;

use super::Args;
use crate::limits::Limits;

/// Why the sandbox couldn't be made or the program run in it.
#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
	/// No `systemctl` or `systemd-run`.
	#[error("{}", stencil_i18n::tr!("cli.sandbox_linux.error_no_systemd", detail = *_0))]
	NoSystemd(&'static str),
	/// The user's service manager can't be reached.
	#[error("{}", stencil_i18n::tr!("cli.sandbox_linux.error_no_manager", detail = _0.as_str()))]
	NoManager(String),
	/// A `systemctl` or `systemd-run` step failed.
	#[error("{what}: {why}")]
	Step {
		/// What was being done.
		what: &'static str,
		/// What it said.
		why:  String,
	},
	/// No cache directory for the sandbox's lock.
	#[error("{}", stencil_i18n::tr!("cli.sandbox_linux.error_no_cache"))]
	NoCache,
	/// A system call or file operation failed.
	#[error("{what}: {source}")]
	Io {
		/// What was being done.
		what:   &'static str,
		/// Why it failed.
		#[source]
		source: io::Error,
	},
	/// This run isn't in the sandbox's scope.
	#[error("{}", stencil_i18n::tr!("cli.sandbox_linux.error_not_in_scope", detail = _0.as_str()))]
	NotInScope(String),
}

impl Error {
	/// The launcher's exit code: 127 without systemd's tools, else 1.
	pub(super) const fn code(&self) -> u8 {
		match self {
			Self::NoSystemd(_) => 127,
			_ => 1,
		}
	}
}

/// `what` failed with `source`.
const fn io(what: &'static str) -> impl FnOnce(io::Error) -> Error {
	move |source| Error::Io { what, source }
}

/// Runs `args`' program in its tab's scope, made first when there is none;
/// returns only when it can't.
pub(super) fn run(args: Args) -> Result<ExitCode, Error> {
	if let Some(fd) = args.joined {
		// SAFETY: the launcher that ran this one left its lock open at `fd`
		// for this run alone, which owns it from here.
		let lock = unsafe { OwnedFd::from_raw_fd(fd) };
		check(&args.name, args.limits)?;
		drop(lock);
		return Err(exec(Command::new(&args.program).args(&args.arguments)));
	}
	let unit = format!("{}.scope", args.name);
	let lock = super::lock(&super::state_dir(&args.name).ok_or(Error::NoCache)?)
		.map_err(io("can't lock the sandbox's state"))?;
	let state = systemctl(&["show", "--property=ActiveState", "--value", &unit])?;
	if state.trim() != "active" {
		// Kept open across `systemd-run`'s exec into the joined run, which
		// lets it go once the scope exists.
		stencil_os::fd::set_on_exec(&lock, stencil_os::fd::OnExec::Inherit)
			.map_err(io("can't pass the sandbox's lock on"))?;
		let exe = std::env::current_exe().map_err(io("can't find this tern executable"))?;
		let mut command = Command::new(tool("systemd-run")?);
		with_runtime_dir(&mut command);
		command
			.args(["--user", "--scope", "--quiet", "--collect"])
			.arg(format!("--unit={unit}"))
			.args(
				properties(args.limits, false)
					.iter()
					.map(|property| format!("--property={property}")),
			)
			.arg("--")
			.arg(exe)
			.args(["sandbox", "--joined"])
			.arg(lock.as_raw_fd().to_string())
			.args(launcher_options(&args))
			.arg("--")
			.arg(&args.program)
			.args(&args.arguments);
		return Err(io("systemd-run didn't start")(command.exec()));
	}
	let mut set = vec![String::from("set-property"), String::from("--runtime"), unit.clone()];
	set.extend(properties(args.limits, true));
	systemctl(&set.iter().map(String::as_str).collect::<Vec<_>>())?;
	let cgroup = systemctl(&["show", "--property=ControlGroup", "--value", &unit])?;
	let procs = cgroup_dir(cgroup.trim()).join("cgroup.procs");
	fs::write(&procs, std::process::id().to_string())
		.map_err(io("can't move this pane into the sandbox's scope"))?;
	drop(lock);
	check(&args.name, args.limits)?;
	Err(exec(Command::new(&args.program).args(&args.arguments)))
}

/// The options that carry `args`' sandbox to the joined run.
fn launcher_options(args: &Args) -> Vec<String> {
	let mut options = vec![String::from("--name"), args.name.clone()];
	if let Some(cpus) = args.limits.cpus {
		options.extend([String::from("--cpus"), cpus.to_string()]);
	}
	if let Some(memory) = args.limits.memory_mib {
		options.extend([String::from("--memory"), memory.to_string()]);
	}
	options
}

/// The scope properties for `limits`; with `reset`, an unset ceiling is
/// cleared (a running scope's may have been set before).
fn properties(limits: Limits, reset: bool) -> Vec<String> {
	let mut properties = Vec::new();
	match limits.cpus {
		Some(cpus) => properties.push(format!("CPUQuota={}%", u32::from(cpus.get()) * 100)),
		None if reset => properties.push(String::from("CPUQuota=")),
		None => {},
	}
	match limits.memory_mib {
		Some(memory) => {
			properties.push(format!("MemoryMax={memory}M"));
			properties.push(String::from("MemorySwapMax=0"));
		},
		None if reset => {
			properties.push(String::from("MemoryMax=infinity"));
			properties.push(String::from("MemorySwapMax=infinity"));
		},
		None => {},
	}
	properties
}

/// Where systemd's `name` is: on this process's `PATH`, else in the
/// directories programs get before the login shell answers. A login shell's
/// pane starts with the system's default `PATH`, which holds no programs on
/// NixOS.
fn tool(name: &'static str) -> Result<PathBuf, Error> {
	let path = std::env::var_os("PATH").unwrap_or_default();
	find(name, &path, OsStr::new(stencil_login::env::fallback_path())).ok_or(Error::NoSystemd(name))
}

/// The executable `name` in the directories of `path`, else of `fallback`.
fn find(name: &str, path: &OsStr, fallback: &OsStr) -> Option<PathBuf> {
	[path, fallback]
		.into_iter()
		.find_map(|dirs| stencil_os::path::which(name, dirs, None))
}

/// Runs `systemctl --user ARGS…` and returns what it printed.
fn systemctl(args: &[&str]) -> Result<String, Error> {
	let mut command = Command::new(tool("systemctl")?);
	with_runtime_dir(&mut command);
	let output = command
		.arg("--user")
		.args(args)
		.stdin(Stdio::null())
		.output()
		.map_err(io("systemctl didn't start"))?;
	let said = || String::from_utf8_lossy(&output.stderr).trim().to_owned();
	if output.status.success() {
		return Ok(String::from_utf8_lossy_owned(output.stdout));
	}
	if args.first() == Some(&"show") {
		// `show` answers for any unit, known or not: failing, it couldn't
		// reach the manager.
		return Err(Error::NoManager(said()));
	}
	Err(Error::Step { what: "the sandbox's limits couldn't be set", why: said() })
}

/// Points `command` at the user's runtime directory (where the user
/// manager's bus is), also when this process's environment names none.
fn with_runtime_dir(command: &mut Command) {
	command.env("XDG_RUNTIME_DIR", stencil_os::user::runtime_dir());
}

/// The cgroup v2 directory of `cgroup` (a path below the hierarchy's root).
fn cgroup_dir(cgroup: &str) -> PathBuf {
	Path::new("/sys/fs/cgroup").join(cgroup.trim_start_matches('/'))
}

/// Checks this process is in sandbox `name`'s scope, whose cgroup enforces
/// `limits`; a ceiling the cgroup can't enforce (its controller not
/// delegated to the user) is said on the pane.
fn check(name: &str, limits: Limits) -> Result<(), Error> {
	let cgroups =
		fs::read_to_string("/proc/self/cgroup").map_err(io("can't read this pane's cgroup"))?;
	let cgroup = cgroups
		.lines()
		.find_map(|line| line.strip_prefix("0::"))
		.unwrap_or_default();
	if !cgroup.ends_with(&format!("/{name}.scope")) {
		return Err(Error::NotInScope(cgroup.to_owned()));
	}
	let dir = cgroup_dir(cgroup);
	if let Some(cpus) = limits.cpus {
		let enforced = fs::read_to_string(dir.join("cpu.max"))
			.ok()
			.and_then(|max| {
				let mut fields = max.split_whitespace();
				let quota = fields.next()?.parse::<u64>().ok()?;
				let period = fields.next()?.parse::<u64>().ok()?;
				Some(quota == u64::from(cpus.get()) * period)
			});
		if enforced != Some(true) {
			errln!(
				"{}",
				stencil_i18n::tr!(
					"cli.sandbox_linux.tern_sandbox_this_system_doesn_t_let",
					cpus = stencil_i18n::Arg::display(&cpus),
				)
			);
		}
	}
	if let Some(memory) = limits.memory_mib {
		let enforced = fs::read_to_string(dir.join("memory.max"))
			.ok()
			.and_then(|max| max.trim().parse::<u64>().ok())
			== Some(u64::from(memory.get()) << 20);
		if !enforced {
			errln!(
				"{}",
				stencil_i18n::tr!(
					"cli.sandbox_linux.tern_sandbox_this_system_doesn_t_let_2",
					memory = stencil_i18n::Arg::display(&memory),
				)
			);
		}
	}
	Ok(())
}

/// Replaces this process with `command`; returns only why it couldn't.
fn exec(command: &mut Command) -> Error {
	let error = command.exec();
	Error::Step {
		what: "the program didn't start",
		why:  format!("{}: {error}", command.get_program().display()),
	}
}

#[cfg(test)]
mod tests {
	use std::os::unix::fs::PermissionsExt as _;

	use super::*;

	/// A pane whose `PATH` lacks systemd's tools finds them in the fallback
	/// directories; one on its `PATH` goes first.
	#[test]
	fn systemd_is_found_past_a_path_without_it() {
		let dir = tempfile::tempdir().expect("tmp");
		let bin = |name: &str| {
			let bin = dir.path().join(name);
			fs::create_dir(&bin).expect("bin");
			bin
		};
		let install = |bin: &Path| {
			let file = bin.join("systemctl");
			fs::write(&file, "").expect("write");
			fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).expect("executable");
			file
		};
		let (path, fallback) = (bin("path"), bin("fallback"));
		let look = || find("systemctl", path.as_os_str(), fallback.as_os_str());
		assert_eq!(look(), None);
		let theirs = install(&fallback);
		assert_eq!(look(), Some(theirs));
		let own = install(&path);
		assert_eq!(look(), Some(own));
	}
}
