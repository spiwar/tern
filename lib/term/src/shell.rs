//! Shell integration: what makes zsh, bash, fish, PowerShell, xonsh and nushell
//! tell the terminal where their prompts and commands begin and end, which
//! directory they are in, and what the window title should be, and what makes
//! their `ssh` carry the terminal's terminfo entry to the host
//! (`shell/ssh/ssh.sh`).
//!
//! The scripts live in `lib/term/shell` and are embedded here. [`install`]
//! writes them out, and [`inject`] rewrites one shell's spawn so that it reads
//! them: zsh through `ZDOTDIR`, bash through `ENV` plus `--posix`, fish through
//! `XDG_DATA_DIRS` (plus `-C` when it resumes a program), PowerShell through
//! `-NoExit -Command` after its profiles, xonsh through `--rc` (the integration
//! reads the user's own run control files first), nushell through `-e` (which
//! nu runs once it has read the user's files). wsl.exe starts the user's login
//! shell in WSL through [`WSL_START`], which integrates a bash, a zsh or a fish
//! as on Linux. Every script puts the user's own startup files back in charge
//! and clears the variables it was started with, so integration applies to the
//! shell the terminal started and to no other. Once those files have run, each
//! puts the directories [`crate::PATH_PREPEND_ENV`] names first on `PATH`
//! again.

use std::{
	fs, io,
	path::{Path, PathBuf},
};

use crate::{pty::env::Env, resume::RESUME_FILE_ENV};

/// The zsh shim, installed as `$ZDOTDIR/.zshenv`.
const ZSH_ZSHENV: &str = include_str!("../shell/zsh/.zshenv");
/// The zsh integration, sourced by the shim.
const ZSH_INTEGRATION: &str = include_str!("../shell/zsh/kitty-integration");
/// zsh's native prompt, sourced by the integration when the flags ask for it:
/// a preset's facts, or the user's powerlevel10k configuration drawn as a bar.
const ZSH_NATIVE_PROMPT: &str = include_str!("../shell/zsh/native-prompt");
/// powerlevel10k's icon table and color names, which the native prompt reads.
const ZSH_NATIVE_PROMPT_ICONS: &str = include_str!("../shell/zsh/native-prompt-icons");
/// The native prompt's powerlevel10k segments (the `imported` style).
const ZSH_NATIVE_PROMPT_SEGMENTS: &str = include_str!("../shell/zsh/native-prompt-segments");
/// The bash integration, sourced through `ENV`.
const BASH: &str = include_str!("../shell/bash/kitty.bash");
/// The fish integration, picked up through `XDG_DATA_DIRS`.
const FISH: &str = include_str!("../shell/fish/vendor_conf.d/kitty-shell-integration.fish");
/// The PowerShell integration, run by [`POWERSHELL_COMMAND`].
const POWERSHELL: &str = include_str!("../shell/powershell/kitty-integration.ps1");
/// The xonsh integration, xonsh's run control file (`--rc`).
const XONSH: &str = include_str!("../shell/xonsh/tern-integration.xsh");
/// The nushell integration, which nu sources through `-e` ([`nu_command`]).
const NU: &str = include_str!("../shell/nu/tern-integration.nu");

/// The variable naming the PowerShell integration's file for
/// [`POWERSHELL_COMMAND`].
const POWERSHELL_SCRIPT: &str = "KITTY_POWERSHELL_SCRIPT";

/// The command PowerShell runs after its profiles: the integration, read as
/// text and run as a script block, which the execution policy (`Restricted` by
/// default for Windows PowerShell) does not apply to as it would to a script
/// file. It runs in a scope of its own, where the strict mode and error
/// preference the profiles set don't stop it halfway. The path travels in
/// [`POWERSHELL_SCRIPT`], so no quoting is needed.
const POWERSHELL_COMMAND: &str =
	"& ([scriptblock]::Create([IO.File]::ReadAllText($env:KITTY_POWERSHELL_SCRIPT)))";

/// The PowerShell options a spawn may carry and still be integrated, lowercase:
/// the ones that leave an interactive session behind (`-NoLogo`, `-Login`,
/// `-NoProfile` and their short forms). Anything else may name a command or a
/// script, or clash with the `-NoExit -Command` added after them.
const POWERSHELL_OPTIONS: &[&str] = &["-nologo", "-nol", "-login", "-l", "-noprofile", "-nop"];

/// The xonsh options a spawn may carry and still be integrated: the ones that
/// leave an interactive session behind, besides `-i` and `-l` together (`-il`),
/// and [`XONSH_VALUED`]. Anything else may run a command or a script, or keep
/// the integration from being read (`--rc`, `--no-rc`) or from knowing it was
/// asked for (`--no-env`, `--load-origin-env`).
const XONSH_OPTIONS: &[&str] = &[
	"-i",
	"--interactive",
	"-l",
	"--login",
	"--no-script-cache",
	"--cache-everything",
	"--timings",
];

/// The xonsh options that take a value, as the next argument or after `=`
/// (`--shell-type=readline`; `-D` also as `-DNAME=VALUE`).
const XONSH_VALUED: &[&str] = &["-D", "-st", "--shell-type"];

/// The nushell options a spawn may carry and still be integrated: the ones
/// that leave an interactive session behind, besides `-i` and `-l` together
/// (`-il`), and [`NU_VALUED`]. Anything else may run a command or a script
/// (`-c`, `-e`, a file) or start no prompt at all (`--lsp`, `--mcp`).
const NU_OPTIONS: &[&str] = &[
	"-i",
	"--interactive",
	"-l",
	"--login",
	"-n",
	"--no-config-file",
	"--no-history",
	"--no-std-lib",
];

/// The nushell options that take a value, as the next argument or after `=`
/// (`--config=my.nu`).
const NU_VALUED: &[&str] = &[
	"-m",
	"--table-mode",
	"--error-style",
	"-I",
	"--include-path",
	"--config",
	"--env-config",
	"--config-home",
	"--plugin-config",
	"--log-level",
	"--log-target",
	"--log-file",
];

/// The wsl.exe options a spawn may carry and still be integrated, each with
/// its value as the next argument: the distribution, the user and the start
/// directory. Anything else runs a command (`--`, `--exec`, `--shell-type`)
/// or manages WSL. A leading `~` (start at home) is taken too.
const WSL_VALUED: &[&str] = &["-d", "--distribution", "-u", "--user", "--cd"];

/// The variable handing the integration's directory to [`WSL_START`]:
/// written as Windows names it, it reaches WSL as the Linux path to it
/// (`/mnt/c/…`) through [`WSL_SHARED`]'s `p`.
const WSL_DIR: &str = "TERN_WSL_INTEGRATION";

/// The flag a WSL shell's integration runs with besides the caller's: Tern
/// runs on Windows, so the bash, zsh and fish scripts report the directory
/// as Windows names it (OSC 7 `file:///C:/x` for `/mnt/c/x`, else
/// `file:////wsl.localhost/<distribution>/home/me`).
const WSL_FLAG: &str = "wsl";

/// The variables WSL hands a shell from Windows (`WSLENV`): `u` only into
/// WSL, `p` a path, translated. Absent ones are skipped.
const WSL_SHARED: &[&str] = &[
	"KITTY_SHELL_INTEGRATION/u",
	"TERN_WSL_INTEGRATION/up",
	"TERN_PROMPT_COLUMNS/u",
	"TERN_PROMPT_ENV/u",
	"TERN_PROMPT_FILE/up",
];

/// The terminal's identity ([`crate::pty`]'s `child_env`), which WSL hands
/// every program it starts from a pane, with or without the integration.
#[cfg(any(windows, test))]
const WSL_IDENTITY: &[&str] =
	&["COLORTERM/u", "TERM_PROGRAM/u", "TERM_PROGRAM_VERSION/u", "KITTY_WINDOW_ID/u"];

/// Lists the terminal's identity ([`WSL_IDENTITY`]) in `WSLENV`, after any
/// variables the environment lists, so that a program in WSL detects Tern and
/// its kitty graphics as one in a native pane does: a login shell, an agent
/// block (`--shell-type login -- codex`), `wsl -e …`, a pane without the
/// integration, or `wsl` typed in another shell. A variable already listed
/// keeps its entry.
#[cfg(any(windows, test))]
pub(crate) fn share_identity_with_wsl(env: &mut Env) {
	let listed = env.text("WSLENV").unwrap_or_default().to_owned();
	let named = |entry: &str| entry.split('/').next().unwrap_or(entry).to_owned();
	let present: Vec<String> = listed.split(':').map(named).collect();
	let entries: Vec<&str> = listed
		.split(':')
		.filter(|entry| !entry.is_empty())
		.chain(
			WSL_IDENTITY
				.iter()
				.copied()
				.filter(|entry| !present.contains(&named(entry))),
		)
		.collect();
	env.set("WSLENV", entries.join(":"));
}

/// What wsl.exe runs (`--exec /bin/sh -c`) in place of the user's login
/// shell: a POSIX `sh` script that starts that shell (its `/etc/passwd`
/// entry, else `$SHELL`) as [`inject`] would on Linux. A wrapper the passwd
/// entry names (NixOS-WSL's `…-wrapped-zsh/wrapper`) is still exec'd, but
/// the integration follows the `shell` symlink beside it. A bash reads the
/// integration through `ENV` and `--posix` as a login shell, a zsh through
/// `ZDOTDIR` when it has startup files, a fish through `XDG_DATA_DIRS` as a
/// login shell. Any other shell, and a bash, zsh or fish whose integration
/// is unreadable (WSL may not mount the drive), starts as wsl.exe starts
/// it: a login shell (`-l` where the shell takes it), without the
/// integration's variables.
///
/// It runs with no field splitting and no globbing (`IFS=`, `set -f`), so it
/// needs no quotes: it holds no `"`, `\` or line break, which wsl.exe's
/// command line could change.
const WSL_START: &str = concat!(
	"IFS=; set -f; ",
	"d=${TERN_WSL_INTEGRATION-}; unset TERN_WSL_INTEGRATION; ",
	"s=$(getent passwd $(id -un) 2>/dev/null); s=${s##*:}; ",
	"case $s in /*) ;; *) s=${SHELL:-/bin/sh} ;; esac; ",
	"[ -x $s ] || s=/bin/sh; ",
	"n=${s##*/}; ",
	"case $n in bash|zsh|fish) ;; *) [ -L ${s%/*}/shell ] && t=$(readlink -f ${s%/*}/shell) && \
	 n=${t##*/} ;; esac; ",
	"case $n in ",
	"bash) if [ -r $d/bash/kitty.bash ]; then export ENV=$d/bash/kitty.bash; ",
	"case ${HISTFILE+x} in x) ;; ",
	"*) export HISTFILE=$HOME/.bash_history KITTY_BASH_UNEXPORT_HISTFILE=1 ;; esac; ",
	"exec $s --posix --login; fi ;; ",
	"zsh) h=; for f in .zshrc .zshenv .zprofile .zlogin; ",
	"do [ -e ${ZDOTDIR:-$HOME}/$f ] && h=1; done; ",
	"case $h in 1) if [ -r $d/zsh/.zshenv ]; then ",
	"case ${ZDOTDIR+x} in x) export KITTY_ORIG_ZDOTDIR=$ZDOTDIR ;; esac; ",
	"export ZDOTDIR=$d/zsh; exec $s --login; fi ;; esac ;; ",
	"fish) if [ -r $d/fish/vendor_conf.d/kitty-shell-integration.fish ]; then ",
	"export KITTY_FISH_XDG_DATA_DIR=$d XDG_DATA_DIRS=$d${XDG_DATA_DIRS:+:$XDG_DATA_DIRS}; ",
	"exec $s -l; fi ;; ",
	"esac; ",
	"unset KITTY_SHELL_INTEGRATION TERN_PROMPT_COLUMNS TERN_PROMPT_ENV TERN_PROMPT_FILE; ",
	"case $n in sh|bash|zsh|dash|ksh|mksh|ash|yash|fish|nu|xonsh|csh|tcsh) exec $s -l ;; esac; ",
	"exec $s",
);

/// What fish runs through `-C`, once it has read the user's files, to resume a
/// program: the integration's own hooks are event handlers, whose commands
/// fish gives no foreground process group. A fish that read no integration
/// (`--no-config`, or not interactive) has no such function.
const FISH_RESUME: &str = "functions -q __ksi_resume; and __ksi_resume";

/// What an integrated cmd's `PROMPT` starts with: its directory as OSC 9;9
/// (`$e` is ESC, `$P` the current drive and path), which cmd has no other
/// way to report.
const CMD_PROMPT_CWD: &str = "$e]9;9;$P$e\\";

/// cmd's own prompt, when `PROMPT` sets none.
const CMD_PROMPT: &str = "$P$G";

/// The environment variable holding the integration flags.
const FLAGS: &str = "KITTY_SHELL_INTEGRATION";

/// The integration flags used when the caller has not chosen any.
const DEFAULT_FLAGS: &str = "enabled";

/// The scripts to install, relative to the integration directory.
const SCRIPTS: &[(&str, &str)] = &[
	("zsh/.zshenv", ZSH_ZSHENV),
	("zsh/kitty-integration", ZSH_INTEGRATION),
	("zsh/native-prompt", ZSH_NATIVE_PROMPT),
	("zsh/native-prompt-icons", ZSH_NATIVE_PROMPT_ICONS),
	("zsh/native-prompt-segments", ZSH_NATIVE_PROMPT_SEGMENTS),
	("zsh/tern-complete", include_str!("../shell/zsh/tern-complete")),
	("zsh/tern-ask", include_str!("../shell/zsh/tern-ask")),
	("zsh/tern-acp", include_str!("../shell/zsh/tern-acp")),
	("bash/kitty.bash", BASH),
	("bash/tern-complete.bash", include_str!("../shell/bash/tern-complete.bash")),
	("bash/tern-ask.bash", include_str!("../shell/bash/tern-ask.bash")),
	("bash/tern-acp.bash", include_str!("../shell/bash/tern-acp.bash")),
	// Read by kitty.bash when the flags ask for a preset's native prompt.
	("bash/native-prompt.bash", include_str!("../shell/bash/native-prompt.bash")),
	("fish/vendor_conf.d/kitty-shell-integration.fish", FISH),
	// Outside vendor_conf.d, which fish would read on its own: the integration
	// reads it at the first prompt, when the pane asks for native completion.
	("fish/tern-complete.fish", include_str!("../shell/fish/tern-complete.fish")),
	// Outside vendor_conf.d too: the integration reads it when the pane names
	// Tern's executable.
	("fish/tern-ask.fish", include_str!("../shell/fish/tern-ask.fish")),
	// Outside vendor_conf.d too: the integration reads it when `TERN_ACP` is
	// set.
	("fish/tern-acp.fish", include_str!("../shell/fish/tern-acp.fish")),
	// Outside vendor_conf.d too: the integration reads it when the pane asks
	// for a native prompt preset.
	("fish/native-prompt.fish", include_str!("../shell/fish/native-prompt.fish")),
	// fish autoloads it from the integration's data directory to complete
	// `tern` (`TERN_EXE`).
	(
		"fish/vendor_completions.d/tern.fish",
		include_str!("../shell/fish/vendor_completions.d/tern.fish"),
	),
	("powershell/kitty-integration.ps1", POWERSHELL),
	// Run by the integration when the pane asks for a native prompt preset.
	("powershell/native-prompt.ps1", include_str!("../shell/powershell/native-prompt.ps1")),
	// Run by the integration when `TERN_ACP` is set.
	("powershell/tern-acp.ps1", include_str!("../shell/powershell/tern-acp.ps1")),
	("xonsh/tern-integration.xsh", XONSH),
	("nu/tern-integration.nu", NU),
	// Sourced after the integration when they apply ([`nu_command`]).
	("nu/ssh.nu", include_str!("../shell/nu/ssh.nu")),
	("nu/acp.nu", include_str!("../shell/nu/acp.nu")),
	// Read by the zsh and bash integrations.
	("git/aliases.sh", include_str!("../shell/git/aliases.sh")),
	// Run by every shell's `ssh` function; it keeps what each host got next to
	// itself, in `ssh/hosts`.
	("ssh/ssh.sh", include_str!("../shell/ssh/ssh.sh")),
];

/// The shells integration can be injected into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shell {
	/// `zsh`, through `ZDOTDIR`.
	Zsh,
	/// `bash`, through `ENV` and `--posix`.
	Bash,
	/// `fish`, through `XDG_DATA_DIRS`.
	Fish,
	/// `pwsh` (PowerShell 7) or `powershell` (Windows PowerShell 5.1), through
	/// `-NoExit -Command`.
	Pwsh,
	/// `xonsh`, through `--rc`.
	Xonsh,
	/// `nu`, through `-e`.
	Nu,
	/// `cmd`, through `PROMPT`: its directory only.
	Cmd,
	/// `wsl.exe`, through [`WSL_START`]: the bash, zsh or fish it starts.
	Wsl,
}

/// Writes the integration scripts below `dir`, which is also the directory
/// [`inject`] tells each shell to read them from.
///
/// The same directory can hold the terminfo entry: nothing collides. Each
/// script is written through a temporary file and renamed into place, so a
/// shell never reads a half-written script, and a script that is already there
/// and correct is left untouched.
///
/// # Errors
/// When the directories cannot be created or a script cannot be written.
pub(crate) fn install(dir: &Path) -> io::Result<()> {
	let _span = tracing::debug_span!("shell_install", path = %dir.display()).entered();
	for (relative, body) in SCRIPTS {
		write_atomic(&dir.join(relative), body.as_bytes())?;
	}
	Ok(())
}

/// Whether every script [`install`] writes is in `dir`.
pub(crate) fn installed(dir: &Path) -> bool {
	SCRIPTS
		.iter()
		.all(|(relative, _)| dir.join(relative).is_file())
}

/// Rewrites the spawn of `program` so that it reads the integration scripts in
/// `dir`, and reports whether integration applies.
///
/// `args` are the program's arguments, without the program itself; `env` is the
/// environment the program is to be started with, as key/value pairs. Both are
/// modified in place. The caller keeps ownership of the rest of the spawn: it
/// must still start `program` with `args` and `env`, and it must leave the
/// terminal name (`TERM`) and the integration flags alone apart from what is
/// written here.
///
/// Returns `false`, having changed nothing, when the program is not one of the
/// shells, when `KITTY_SHELL_INTEGRATION` is empty or contains `disabled`, or
/// when the shell would not source the integration (a shell reading a script or
/// a command string, a PowerShell with options other than
/// [`POWERSHELL_OPTIONS`], a xonsh with options other than [`XONSH_OPTIONS`]
/// and [`XONSH_VALUED`], a nu with options other than [`NU_OPTIONS`] and
/// [`NU_VALUED`], a cmd with any argument or `no-cwd`, a wsl.exe with
/// options other than [`WSL_VALUED`], or a zsh whose startup files do not
/// exist, which would lose `zsh-newuser-install`).
///
/// The flags in `KITTY_SHELL_INTEGRATION` are the caller's to choose: when the
/// variable is absent it is set to `enabled`. `invalid` means the caller meant
/// the default. The scripts honor `no-prompt-mark`, `no-cwd`, `no-title`,
/// `no-cursor`, `no-ssh` and `native-prompt=<style>` ([`crate::PromptStyle`]):
/// a preset (with `TERN_PROMPT_COLUMNS`) makes every shell's prompt native
/// but xonsh's; `imported` does so only in a zsh running powerlevel10k. xonsh
/// keeps its own title; nu gets `ssh` and the ACP agent CLIs only when they
/// apply ([`nu_command`]); cmd only reports its directory ([`CMD_PROMPT_CWD`]).
/// A wsl.exe's shell gets [`WSL_FLAG`] too.
pub(crate) fn inject(program: &str, args: &mut Vec<String>, env: &mut Env, dir: &Path) -> bool {
	let Some(shell) = shell_name(program) else {
		return false;
	};
	let Some(mut flags) = effective_flags(env) else {
		return false;
	};
	let applied = match shell {
		Shell::Zsh => inject_zsh(env, dir),
		Shell::Bash => inject_bash(args, env, dir, program.starts_with('-')),
		Shell::Fish => inject_fish(args, env, dir),
		Shell::Pwsh => inject_powershell(args, env, dir),
		Shell::Xonsh => inject_xonsh(args, dir),
		Shell::Nu => inject_nu(args, env, dir, &flags),
		Shell::Cmd => inject_cmd(args, env, &flags),
		Shell::Wsl => {
			flags.push(' ');
			flags.push_str(WSL_FLAG);
			inject_wsl(args, env, dir)
		},
	};
	if applied {
		env.set(FLAGS, &flags);
	}
	applied
}

/// The shell `program` names, understood as the systems name their shells:
/// the file name, without a leading `-` that marks a login shell.
fn shell_name(program: &str) -> Option<Shell> {
	let name = Path::new(program)
		.file_name()?
		.to_string_lossy()
		.to_ascii_lowercase();
	let name = name.strip_suffix(".exe").unwrap_or(&name);
	let name = name.strip_prefix('-').unwrap_or(name);
	match name {
		"zsh" => Some(Shell::Zsh),
		"bash" => Some(Shell::Bash),
		"fish" => Some(Shell::Fish),
		"pwsh" | "powershell" => Some(Shell::Pwsh),
		"xonsh" => Some(Shell::Xonsh),
		"nu" => Some(Shell::Nu),
		"cmd" => Some(Shell::Cmd),
		"wsl" => Some(Shell::Wsl),
		_ => None,
	}
}

/// The flags the integration should run with, or `None` when it should not run
/// at all.
fn effective_flags(env: &Env) -> Option<String> {
	let Some(value) = env.text(FLAGS) else {
		return Some(DEFAULT_FLAGS.to_owned());
	};
	if value.split_whitespace().any(|flag| flag == "disabled") {
		return None;
	}
	if value.trim().is_empty() {
		return None;
	}
	if value.split_whitespace().any(|flag| flag == "invalid") {
		return Some(DEFAULT_FLAGS.to_owned());
	}
	Some(value.to_owned())
}

/// Points zsh at the shim, keeping the directory zsh would have read.
///
/// zsh is redirected by `ZDOTDIR`, which decides where every startup file is
/// read from, so the original value has to be handed to the shim for it to put
/// back. A zsh with no startup files at all is left alone: redirecting it would
/// suppress the first-run prompt that offers to create them.
fn inject_zsh(env: &mut Env, dir: &Path) -> bool {
	let original = env.text("ZDOTDIR").map(str::to_owned);
	let startup_dir = match &original {
		Some(value) if !value.is_empty() => PathBuf::from(value),
		_ => match env.text("HOME") {
			Some(home) if !home.is_empty() => PathBuf::from(home),
			_ => return false,
		},
	};
	if !has_zsh_startup(&startup_dir) {
		return false;
	}
	if let Some(value) = original {
		env.set("KITTY_ORIG_ZDOTDIR", &value);
	}
	env.set("ZDOTDIR", dir.join("zsh"));
	true
}

/// Whether `dir` holds any of the files zsh reads at startup.
fn has_zsh_startup(dir: &Path) -> bool {
	[".zshrc", ".zshenv", ".zprofile", ".zlogin"]
		.iter()
		.any(|name| dir.join(name).exists())
}

/// Makes bash read the integration instead of its own startup files, and reads
/// those files from the integration.
///
/// Which way in depends on whether bash reads a startup file at all. An
/// interactive non-login bash reads one rc file, so `--rcfile` points at the
/// integration. A login bash reads no rc file, and the only hook left is `ENV`,
/// which bash consults in POSIX mode: `--posix` is inserted to reach it and the
/// integration undoes it again.
///
/// The options that decide which startup files bash would have read are taken
/// off the command line and passed on in the environment, since the integration
/// reads those files itself.
fn inject_bash(args: &mut Vec<String>, env: &mut Env, dir: &Path, program_login: bool) -> bool {
	let mut flags: Vec<String> = Vec::new();
	let mut rcfile: Option<String> = None;
	let mut posix_env: Option<String> = None;
	let mut remove: Vec<usize> = Vec::new();
	let mut interactive = false;
	let mut login = program_login;
	let mut posix = false;
	let mut options_left = true;
	let mut expecting_value = false;
	let mut reading_file = false;
	let mut file_given = false;

	for (i, arg) in args.iter().enumerate() {
		if reading_file {
			file_given = true;
			break;
		}
		if expecting_value {
			expecting_value = false;
			continue;
		}
		if arg == "-" || arg == "--" {
			reading_file = true;
		} else if arg.len() > 1
			&& !arg.starts_with("--")
			&& (arg.starts_with('-') || arg.starts_with("+O"))
		{
			options_left = false;
			let mut letters = arg.trim_start_matches(['-', '+']).to_owned();
			if let Some(rest) = letters.strip_prefix('O') {
				if rest.is_empty() {
					expecting_value = true;
				}
				letters = rest.to_owned();
			} else if let Some((before, after)) = letters.split_once('O') {
				if after.is_empty() {
					expecting_value = true;
				}
				letters = before.to_owned();
			}
			// A command string runs a non-interactive shell, and `-s` reads one
			// from standard input; neither gets a prompt to integrate with.
			if letters.contains('c') {
				return false;
			}
			if letters.contains('s') {
				break;
			}
			interactive |= letters.contains('i');
			login |= letters.contains('l');
		} else if arg.starts_with("--") && options_left {
			match arg.as_str() {
				"--posix" => {
					posix = true;
					posix_env = env.text("ENV").map(str::to_owned);
					remove.push(i);
				},
				"--login" => login = true,
				"--norc" => {
					flags.push("no-rc".to_owned());
					remove.push(i);
				},
				"--noprofile" => {
					flags.push("no-profile".to_owned());
					remove.push(i);
				},
				"--rcfile" | "--init-file" if i + 1 < args.len() => {
					expecting_value = true;
					rcfile = args.get(i + 1).cloned();
					remove.push(i);
					remove.push(i + 1);
				},
				_ => {},
			}
		} else {
			file_given = true;
			break;
		}
	}
	if file_given && !interactive {
		return false;
	}

	remove.sort_unstable();
	for index in remove.into_iter().rev() {
		args.remove(index);
	}
	if posix {
		// The user asked for POSIX mode, in which bash reads `ENV` instead of
		// its startup files: keep the mode and put back the file we displace.
		flags.push("posix".to_owned());
		if let Some(value) = posix_env
			&& !value.is_empty()
		{
			env.set("KITTY_BASH_POSIX_ENV", &value);
		}
		env.set("ENV", dir.join("bash").join("kitty.bash"));
		args.insert(0, "--posix".to_owned());
	} else if login {
		// A login shell reads no rc file, so `ENV` in POSIX mode is the only
		// hook there is; `--posix` reaches it and the integration leaves POSIX
		// mode again. In POSIX mode bash keeps its history in `~/.sh_history`,
		// so the usual file is remembered for the integration to put back.
		env.set("ENV", dir.join("bash").join("kitty.bash"));
		args.insert(0, "--posix".to_owned());
		if env.text("HISTFILE").is_none()
			&& let Some(home) = env.text("HOME")
		{
			env.set("HISTFILE", format!("{home}/.bash_history"));
			env.set("KITTY_BASH_UNEXPORT_HISTFILE", "1");
		}
	} else {
		let script = dir
			.join("bash")
			.join("kitty.bash")
			.to_string_lossy()
			.into_owned();
		args.insert(0, script);
		args.insert(0, "--rcfile".to_owned());
	}
	env.set("KITTY_BASH_INJECT", flags.join(" "));
	if let Some(value) = rcfile {
		env.set("KITTY_BASH_RCFILE", &value);
	}
	true
}

/// Puts the integration on fish's data path, where fish reads
/// `fish/vendor_conf.d` from. With a program to resume
/// ([`RESUME_FILE_ENV`]), fish runs [`FISH_RESUME`] too.
fn inject_fish(args: &mut Vec<String>, env: &mut Env, dir: &Path) -> bool {
	if env.text(RESUME_FILE_ENV).is_some() {
		args.splice(0..0, ["-C", FISH_RESUME].map(str::to_owned));
	}
	let root = dir.to_string_lossy().into_owned();
	let existing = env.text("XDG_DATA_DIRS").unwrap_or("").to_owned();
	let mut dirs: Vec<&str> = existing
		.split(':')
		.filter(|part| !part.is_empty())
		.collect();
	dirs.insert(0, &root);
	let data_dirs = dirs.join(":");
	env.set("KITTY_FISH_XDG_DATA_DIR", &root);
	env.set("XDG_DATA_DIRS", &data_dirs);
	true
}

/// Has PowerShell run the integration once its profiles have been read, by
/// adding `-NoExit -Command` after the options it was given. Only a spawn whose
/// options are all [`POWERSHELL_OPTIONS`] is touched: any other may run a
/// command or a script instead of a prompt.
fn inject_powershell(args: &mut Vec<String>, env: &mut Env, dir: &Path) -> bool {
	if !args
		.iter()
		.all(|arg| POWERSHELL_OPTIONS.contains(&arg.to_ascii_lowercase().as_str()))
	{
		return false;
	}
	let script = dir.join("powershell").join("kitty-integration.ps1");
	env.set(POWERSHELL_SCRIPT, script);
	args.extend(["-NoExit".to_owned(), "-Command".to_owned(), POWERSHELL_COMMAND.to_owned()]);
	true
}

/// Has xonsh read the integration as its run control file, by adding
/// `--rc <script>` after the options it was given: xonsh then reads no other,
/// and the integration reads the user's own (`$XONSHRC`, `$XONSHRC_DIR`).
/// Only a spawn whose options are all [`XONSH_OPTIONS`] and [`XONSH_VALUED`]
/// is touched: any other may run a command or a script instead of a prompt.
fn inject_xonsh(args: &mut Vec<String>, dir: &Path) -> bool {
	let mut given = args.iter().map(String::as_str);
	while let Some(arg) = given.next() {
		let flags = arg.strip_prefix('-').filter(|rest| !rest.starts_with('-'));
		let known = XONSH_OPTIONS.contains(&arg)
			|| flags
				.is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b == b'i' || b == b'l'))
			|| (arg.starts_with("-D") && arg.len() > 2)
			|| arg.starts_with("--shell-type=")
			|| (XONSH_VALUED.contains(&arg) && given.next().is_some());
		if !known {
			return false;
		}
	}
	let script = dir.join("xonsh").join("tern-integration.xsh");
	args.extend(["--rc".to_owned(), script.to_string_lossy().into_owned()]);
	true
}

/// Has nu source the integration once it has read the user's files, by
/// adding `-e <command>` ([`nu_command`]) after the options it was given.
/// Only a spawn whose options are all [`NU_OPTIONS`] and [`NU_VALUED`] is
/// touched: any other may run a command or a script instead of a prompt.
fn inject_nu(args: &mut Vec<String>, env: &Env, dir: &Path, flags: &str) -> bool {
	let mut given = args.iter().map(String::as_str);
	while let Some(arg) = given.next() {
		let letters = arg.strip_prefix('-').filter(|rest| !rest.starts_with('-'));
		let known = NU_OPTIONS.contains(&arg)
			|| letters
				.is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b == b'i' || b == b'l'))
			|| arg
				.split_once('=')
				.is_some_and(|(option, _)| option.starts_with("--") && NU_VALUED.contains(&option))
			|| (NU_VALUED.contains(&arg) && given.next().is_some());
		if !known {
			return false;
		}
	}
	let acp = env.text("TERN_ACP").is_some_and(|exe| !exe.is_empty());
	args.extend(["-e".to_owned(), nu_command(dir, flags, acp)]);
	true
}

/// What nu runs through `-e`: `source` the integration, then `ssh.nu`
/// unless the flags have `no-ssh`, then `acp.nu` when `acp` (the pane
/// has `TERN_ACP`). nu defines a command whatever the code around it says,
/// so the ones that may not apply are files of their own, sourced or not.
fn nu_command(dir: &Path, flags: &str, acp: bool) -> String {
	let ssh = !flags.split_whitespace().any(|flag| flag == "no-ssh");
	let files = [("tern-integration.nu", true), ("ssh.nu", ssh), ("acp.nu", acp)];
	let sources: Vec<String> = files
		.iter()
		.filter(|(_, wanted)| *wanted)
		.map(|(file, _)| {
			let path = dir.join("nu").join(file);
			format!("source {}", nu_raw_string(&path.to_string_lossy()))
		})
		.collect();
	sources.join("; ")
}

/// `text` as a nu raw string (`r#'…'#`), with a `#` more than any run of
/// them after a `'` in it, so nothing in it can end the string.
fn nu_raw_string(text: &str) -> String {
	let longest = text
		.split('\'')
		.skip(1)
		.map(|after| after.bytes().take_while(|&b| b == b'#').count())
		.max()
		.unwrap_or(0);
	let hashes = "#".repeat(longest + 1);
	format!("r{hashes}'{text}'{hashes}")
}

/// Has cmd report its directory before each prompt by putting
/// [`CMD_PROMPT_CWD`] ahead of `PROMPT` ([`CMD_PROMPT`] when it sets none).
/// cmd has no hooks for the rest (marks, titles, the cursor), so `no-cwd`
/// leaves it alone, as does any argument: `/c` and `/k` run a command.
fn inject_cmd(args: &[String], env: &mut Env, flags: &str) -> bool {
	if !args.is_empty() || flags.split_whitespace().any(|flag| flag == "no-cwd") {
		return false;
	}
	let prompt = env
		.text("PROMPT")
		.filter(|prompt| !prompt.is_empty())
		.unwrap_or(CMD_PROMPT);
	let prompt = format!("{CMD_PROMPT_CWD}{prompt}");
	env.set("PROMPT", &prompt);
	true
}

/// Has wsl.exe run [`WSL_START`] in place of the user's login shell, which
/// then starts that shell integrated, and hands it the integration's
/// variables and directory through `WSLENV` ([`WSL_SHARED`], after any the
/// environment lists). Only a spawn whose options are all [`WSL_VALUED`],
/// after a leading `~`, is touched: any other runs a command or manages WSL.
fn inject_wsl(args: &mut Vec<String>, env: &mut Env, dir: &Path) -> bool {
	let mut given = args.iter().peekable();
	let mut options: Vec<String> = Vec::with_capacity(args.len() + 5);
	// `~` (start at home) must come first, and goes with no `--exec`.
	if given.next_if(|arg| *arg == "~").is_some() {
		options.extend(["--cd".to_owned(), "~".to_owned()]);
	}
	while let Some(option) = given.next() {
		if !WSL_VALUED.contains(&option.as_str()) {
			return false;
		}
		let Some(value) = given.next() else {
			return false;
		};
		options.extend([option.clone(), value.clone()]);
	}
	let dir = dir.to_string_lossy();
	let dir = stencil_os::path::legacy_windows(&dir).unwrap_or_else(|| dir.into_owned());
	env.set(WSL_DIR, dir.as_str());
	let shared = WSL_SHARED.join(":");
	let listed = match env.text("WSLENV").filter(|listed| !listed.is_empty()) {
		Some(listed) => format!("{listed}:{shared}"),
		None => shared,
	};
	env.set("WSLENV", &listed);
	options.extend(["--exec", "/bin/sh", "-c", WSL_START].map(str::to_owned));
	*args = options;
	true
}

/// Writes `data` to `path` through a temporary file in the same directory.
fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
	if let Ok(current) = fs::read(path)
		&& current == data
	{
		return Ok(());
	}
	let Some(dir) = path.parent() else {
		return Err(io::Error::new(io::ErrorKind::InvalidInput, "path has no directory"));
	};
	fs::create_dir_all(dir)?;
	let name = path
		.file_name()
		.unwrap_or_default()
		.to_string_lossy()
		.into_owned();
	let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
	let result = fs::write(&tmp, data).and_then(|()| fs::rename(&tmp, path));
	if result.is_err() {
		let _ = fs::remove_file(&tmp);
	}
	result
}

#[cfg(test)]
mod tests {
	use std::{
		io::{Read, Write},
		time::Duration,
	};

	use stencil_thread::{Builder, Qos};

	use super::*;

	/// A shell a test started on a pseudoterminal: its pid.
	#[cfg(unix)]
	struct Shell(libc::pid_t);

	#[cfg(unix)]
	impl Shell {
		/// Kills it.
		fn kill(&self) -> std::io::Result<()> {
			stencil_os::process::signal(self.0.cast_unsigned(), stencil_os::process::Signal::Kill)
		}

		/// Waits for it to exit (`flags` as `waitpid` takes them); its raw
		/// status once it did.
		fn reap(&mut self, flags: libc::c_int) -> std::io::Result<Option<libc::c_int>> {
			let mut status = 0;
			// SAFETY: waits on the test's own child; `status` outlives the
			// call.
			match unsafe { libc::waitpid(self.0, &raw mut status, flags) } {
				0 => Ok(None),
				-1 => Err(std::io::Error::last_os_error()),
				_ => Ok(Some(status)),
			}
		}

		/// Waits for it to exit.
		fn wait(&mut self) -> std::io::Result<Option<libc::c_int>> {
			self.reap(0)
		}

		/// Its status once it exited.
		fn try_wait(&mut self) -> std::io::Result<Option<libc::c_int>> {
			self.reap(libc::WNOHANG)
		}
	}

	/// A shell a test started on a pseudoconsole, and the pseudoconsole,
	/// closed once the shell exited so its output ends, as a pseudoterminal's
	/// does.
	#[cfg(windows)]
	struct Shell {
		process: crate::pty::conpty::Process,
		console: Option<crate::pty::conpty::Console>,
	}

	#[cfg(windows)]
	impl Shell {
		/// Kills it.
		fn kill(&self) -> std::io::Result<()> {
			self.process.kill()
		}

		/// Waits for it to exit.
		fn wait(&mut self) -> std::io::Result<Option<u32>> {
			let code = self.process.wait()?;
			self.console = None;
			Ok(Some(code))
		}

		/// Its exit code once it exited.
		fn try_wait(&mut self) -> std::io::Result<Option<u32>> {
			let code = self.process.exit_code()?;
			if code.is_some() {
				self.console = None;
			}
			Ok(code)
		}
	}

	/// A pseudoterminal master's writer that ends the shell's input when it
	/// drops (a newline, then the end-of-file character).
	#[cfg(unix)]
	struct Eof(std::fs::File);

	#[cfg(unix)]
	impl Write for Eof {
		fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
			self.0.write(buf)
		}

		fn flush(&mut self) -> std::io::Result<()> {
			self.0.flush()
		}
	}

	#[cfg(unix)]
	impl Drop for Eof {
		fn drop(&mut self) {
			let _ = self.0.write_all(b"\n\x04");
		}
	}

	/// A fresh directory, named after the test using it.
	fn scratch(tag: &str) -> PathBuf {
		let dir = std::env::temp_dir().join(format!("stencil-shell-{tag}-{}", std::process::id()));
		let _ = fs::remove_dir_all(&dir);
		dir
	}

	/// A home directory with the startup files `shell` reads, each printing
	/// `MARKER_FROM_RC`, so that a test can tell they were read.
	fn home(tag: &str, rc: &str) -> PathBuf {
		let home = scratch(tag);
		fs::create_dir_all(&home).expect("create home");
		for name in [rc, ".zshenv", ".zprofile", ".zlogin"] {
			fs::write(home.join(name), "echo MARKER_FROM_RC\n").expect("write rc");
		}
		home
	}

	/// An environment for a shell the terminal starts.
	fn base_env(home: &Path) -> Env {
		let mut env = Env::new(Some(&[]));
		env.set("PATH", std::env::var_os("PATH").unwrap_or_default());
		// On macOS, .NET needs TMPDIR to open PSReadLine's history mutex.
		#[cfg(target_os = "macos")]
		env.set("TMPDIR", home);
		env.set("HOME", home);
		env.set("TERM", "xterm-kitty");
		env
	}

	/// Runs `shell` on a pseudoterminal with the integration injected, in `cwd`,
	/// and returns everything it wrote.
	fn run_shell(
		shell: &str,
		initial: &[&str],
		home: &Path,
		cwd: &Path,
		integration: &Path,
		input: &str,
		flags: &str,
	) -> String {
		let (mut child, mut reader, mut writer) =
			spawn_integrated(shell, initial, home, cwd, integration, flags);
		writer.write_all(input.as_bytes()).expect("write input");
		drop(writer);

		let (send, receive) = flume::unbounded();
		Builder::new("shell-test-read", Qos::User)
			.spawn(move || {
				let mut out = Vec::new();
				let _ = reader.read_to_end(&mut out);
				let _ = send.send(out);
			})
			.expect("start the reader");
		let Ok(out) = receive.recv_timeout(Duration::from_secs(30)) else {
			let _ = child.kill();
			panic!("{shell} did not exit");
		};
		let _ = child.wait();
		String::from_utf8_lossy(&out).into_owned()
	}

	/// Starts `shell` on a pseudoterminal with the integration injected, in
	/// `cwd`, and returns it with the pseudoterminal's two ends.
	fn spawn_integrated(
		shell: &str,
		initial: &[&str],
		home: &Path,
		cwd: &Path,
		integration: &Path,
		flags: &str,
	) -> (Shell, Box<dyn Read + Send>, Box<dyn Write + Send>) {
		let mut args: Vec<String> = initial.iter().map(|arg| (*arg).to_owned()).collect();
		let mut env = base_env(home);
		env.set(FLAGS, flags);
		assert!(inject(shell, &mut args, &mut env, integration), "{shell} is integrated");
		let command = crate::pty::Spawn {
			program: shell,
			args: &args,
			cwd,
			env: env.entries(),
			cols: 120,
			rows: 40,
		};
		#[cfg(unix)]
		{
			let started = crate::pty::spawn::start(&command).expect("spawn shell");
			let reader = started.master.try_clone().expect("reader");
			(Shell(started.pid), Box::new(reader), Box::new(Eof(started.master)))
		}
		#[cfg(windows)]
		{
			let started = crate::pty::conpty::start(&command).expect("spawn shell");
			let shell = Shell { process: started.process, console: Some(started.console) };
			(shell, Box::new(started.output), Box::new(started.input))
		}
	}

	/// Runs `shell` with `initial` like [`run_shell`], but as a terminal would
	/// have to: `PSReadLine` and `prompt_toolkit` (xonsh) ask where the cursor
	/// is and drop what was typed before their first prompt, and fish waits
	/// on its device attributes query, so each line is typed once a prompt
	/// has ended and every cursor and device attributes query is answered.
	fn run_prompted(
		shell: &str,
		initial: &[&str],
		home: &Path,
		cwd: &Path,
		integration: &Path,
		lines: &[&str],
	) -> String {
		run_prompted_at(shell, initial, home, cwd, integration, lines, "\x1b]133;B\x07")
	}

	/// [`run_prompted`], typing each line once the shell has written `ready`
	/// once more: nu's line editor redraws its prompt, with its marks, at
	/// every key, but turns bracketed paste on once a prompt.
	fn run_prompted_at(
		shell: &str,
		initial: &[&str],
		home: &Path,
		cwd: &Path,
		integration: &Path,
		lines: &[&str],
		ready: &str,
	) -> String {
		let (mut child, mut reader, mut writer) =
			spawn_integrated(shell, initial, home, cwd, integration, "enabled");
		let (send, receive) = flume::unbounded::<Vec<u8>>();
		Builder::new("shell-test-read", Qos::User)
			.spawn(move || {
				let mut buf = [0u8; 4096];
				while let Ok(n) = reader.read(&mut buf)
					&& n > 0
				{
					let _ = send.send(buf[..n].to_vec());
				}
			})
			.expect("start the reader");
		let mut out = Vec::new();
		let mut lines = lines.iter();
		let (mut queries, mut answered, mut prompts) = (0, 0, 0);
		let deadline = std::time::Instant::now() + Duration::from_secs(60);
		loop {
			let left = deadline.saturating_duration_since(std::time::Instant::now());
			let Ok(chunk) = receive.recv_timeout(left) else {
				// Before the deadline the pseudoterminal closed: the shell is gone.
				if std::time::Instant::now() < deadline {
					let _ = child.wait();
					break;
				}
				let _ = child.kill();
				let text = String::from_utf8_lossy(&out);
				panic!("{shell} did not exit:\n{text:?}");
			};
			out.extend_from_slice(&chunk);
			let text = String::from_utf8_lossy(&out);
			let asked = text.matches("\x1b[6n").count();
			for _ in queries..asked {
				writer.write_all(b"\x1b[1;1R").expect("answer");
			}
			queries = asked;
			let attributes = text.matches("\x1b[0c").count();
			for _ in answered..attributes {
				writer.write_all(b"\x1b[?62;22c").expect("answer");
			}
			answered = attributes;
			let ended = text.matches(ready).count();
			for _ in prompts..ended {
				if let Some(line) = lines.next() {
					writer
						.write_all(format!("{line}\r").as_bytes())
						.expect("type");
				}
			}
			prompts = ended;
			if child.try_wait().ok().flatten().is_some() {
				break;
			}
		}
		String::from_utf8_lossy(&out).into_owned()
	}

	/// The OSC 7 a shell writes for `dir`. The shell reports the directory it
	/// got from the system, not the name it was started under, which may go
	/// through a symbolic link.
	fn osc7(dir: &Path) -> String {
		let host = std::process::Command::new("hostname")
			.output()
			.map_or_default(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
		format!("\x1b]7;file://{host}{}\x07", url_path(dir))
	}

	/// `dir` as a shell writes it in its OSC 7 URL: the directory it got from
	/// the system, percent-encoded.
	fn url_path(dir: &Path) -> String {
		let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
		dir.display()
			.to_string()
			.bytes()
			.map(|byte| {
				if byte.is_ascii_alphanumeric() || b"/._~-".contains(&byte) {
					(byte as char).to_string()
				} else {
					format!("%{byte:02X}")
				}
			})
			.collect::<String>()
	}

	/// Asserts the shell wrote the whole mark vocabulary and reported `cwd`.
	fn assert_marks(shell: &str, output: &str, cwd: &Path, marker: &str, command: &str) {
		for (mark, what) in [
			("\x1b]133;A", "the start of the prompt"),
			("\x1b]133;B\x07", "the end of the prompt"),
			(command, "the start of a command's output, with the command line"),
			("\x1b]133;D;1\x07", "the end of a command that failed"),
		] {
			assert!(output.contains(mark), "{shell} did not report {what}:\n{output:?}");
		}
		let expected = osc7(cwd);
		assert!(output.contains(&expected), "{shell} did not report {expected:?}:\n{output:?}");
		assert!(output.contains(marker), "{shell} did not read the user's {marker}");
		assert!(output.contains("\x1b]2;"), "{shell} did not set the title");
		assert!(output.contains("\x1b[5 q"), "{shell} did not use the bar cursor");
	}

	#[test]
	fn inject_recognizes_the_shells_and_nothing_else() {
		let dir = scratch("recognize");
		let home = home("recognize-home", ".zshrc");
		let mut env = base_env(&home);
		let mut args = Vec::new();
		assert!(inject("/bin/zsh", &mut args, &mut env, &dir));
		assert!(env.text("ZDOTDIR").is_some(), "zsh is pointed at ZDOTDIR");
		let mut env = base_env(&home);
		assert!(inject("-/bin/bash", &mut args, &mut env, &dir));
		let mut env = base_env(&home);
		assert!(inject("fish", &mut args, &mut env, &dir));
		let mut env = base_env(&home);
		assert!(inject("/usr/local/bin/ZSH.EXE", &mut args, &mut env, &dir));
		for program in [
			"/usr/local/bin/pwsh",
			"pwsh.exe",
			"PowerShell.EXE",
			"-pwsh",
			"/usr/local/bin/xonsh",
			"XONSH.EXE",
			"/opt/homebrew/bin/nu",
			"NU.EXE",
			"wsl.exe",
			"WSL",
		] {
			let mut env = base_env(&home);
			let mut args = Vec::new();
			assert!(inject(program, &mut args, &mut env, &dir), "{program}");
		}
		for program in [
			"/bin/sh",
			"dash",
			"python3",
			"",
			"zshenv",
			"pwsh-preview",
			"powershell_ise",
			"wslhost.exe",
			"xonsh-cat",
			"nuxt",
		] {
			let mut env = base_env(&home);
			assert!(!inject(program, &mut args, &mut env, &dir), "{program}");
		}
		let _ = fs::remove_dir_all(&home);
	}

	#[test]
	fn inject_leaves_bash_that_reads_a_script_alone() {
		let dir = scratch("script");
		let home = home("script-home", ".bashrc");
		let env0 = base_env(&home);
		for args in [
			vec!["-c".to_owned(), "echo hi".to_owned()],
			vec!["/tmp/script.sh".to_owned()],
			vec!["-l".to_owned(), "/tmp/script.sh".to_owned()],
		] {
			let mut env = env0.clone();
			let mut arguments = args.clone();
			assert!(!inject("/bin/bash", &mut arguments, &mut env, &dir), "{args:?}");
			assert_eq!(arguments, args);
			assert_eq!(env, env0, "{args:?}");
		}
		// A shell asked for a script but marked interactive still integrates.
		let mut env = env0;
		let mut args = vec!["-i".to_owned(), "/tmp/script.sh".to_owned()];
		assert!(inject("/bin/bash", &mut args, &mut env, &dir));
		let _ = fs::remove_dir_all(&home);
	}

	#[test]
	fn every_wsl_spawn_gets_the_terminals_identity() {
		let identity = WSL_IDENTITY.join(":");
		let dir = scratch("wsl-identity");

		// An agent block: the integration leaves the command alone, the
		// identity still goes into WSL.
		let mut env = Env::new(Some(&[]));
		share_identity_with_wsl(&mut env);
		let mut args: Vec<String> = ["--shell-type", "login", "--", "codex"]
			.map(str::to_owned)
			.to_vec();
		assert!(!inject("wsl.exe", &mut args, &mut env, &dir));
		assert_eq!(env.text("WSLENV"), Some(identity.as_str()));

		// A login shell: the identity, then the integration's variables.
		let mut args = Vec::new();
		assert!(inject("wsl.exe", &mut args, &mut env, &dir));
		let shared = format!("{identity}:{}", WSL_SHARED.join(":"));
		assert_eq!(env.text("WSLENV"), Some(shared.as_str()));

		// The caller's entries come first and keep their flags.
		let mut env = Env::new(Some(&[("WSLENV".into(), "GOPATH/l:TERM_PROGRAM".into())]));
		share_identity_with_wsl(&mut env);
		assert_eq!(
			env.text("WSLENV"),
			Some("GOPATH/l:TERM_PROGRAM:COLORTERM/u:TERM_PROGRAM_VERSION/u:KITTY_WINDOW_ID/u"),
		);
		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_wsl_spawn_starts_the_login_shell_through_the_integration() {
		let dir = scratch("wsl");
		let start = ["--exec", "/bin/sh", "-c", WSL_START].map(str::to_owned);
		let shared = WSL_SHARED.join(":");
		assert_eq!(
			shared,
			concat!(
				"KITTY_SHELL_INTEGRATION/u:TERN_WSL_INTEGRATION/up:",
				"TERN_PROMPT_COLUMNS/u:TERN_PROMPT_ENV/u:TERN_PROMPT_FILE/up",
			),
			"the flags and prompt variables go into WSL, the paths translated",
		);
		// wsl.exe's command line carries the script unchanged.
		assert!(!WSL_START.contains(['"', '\\', '\n']), "{WSL_START}");

		// A plain wsl.exe: the script, the caller's flags and `wsl`, and the
		// integration's directory, as Windows names it.
		let mut env = Env::new(Some(&[(FLAGS.into(), "no-title".into())]));
		let mut args = Vec::new();
		assert!(inject("wsl.exe", &mut args, &mut env, &dir));
		assert_eq!(args, start);
		assert_eq!(env.text(FLAGS), Some("no-title wsl"));
		let written = dir.display().to_string();
		assert_eq!(env.text(WSL_DIR), Some(written.as_str()));
		assert_eq!(env.text("WSLENV"), Some(shared.as_str()));

		// The distribution, user and start directory stay, `~` as `--cd ~`;
		// the variables WSLENV already lists come first.
		let mut env = Env::new(Some(&[("WSLENV".into(), "GOPATH/l".into())]));
		let mut args: Vec<String> = ["~", "-d", "Debian", "--user", "root"]
			.map(str::to_owned)
			.to_vec();
		assert!(inject("C:/Windows/System32/WSL.EXE", &mut args, &mut env, &dir));
		let want: Vec<String> = ["--cd", "~", "-d", "Debian", "--user", "root"]
			.into_iter()
			.map(str::to_owned)
			.chain(start.iter().cloned())
			.collect();
		assert_eq!(args, want);
		assert_eq!(env.text(FLAGS), Some("enabled wsl"));
		let listed = format!("GOPATH/l:{shared}");
		assert_eq!(env.text("WSLENV"), Some(listed.as_str()));

		// A command (an agent block's `--shell-type login --`), WSL's own
		// management, a missing value or a late `~`: left alone.
		for given in [
			vec!["--shell-type", "login", "--", "claude", "--yolo"],
			vec!["--", "ls"],
			vec!["-e", "bash"],
			vec!["--exec", "bash"],
			vec!["--list"],
			vec!["-d"],
			vec!["--cd", "~", "~"],
			vec!["~", "~"],
		] {
			let given: Vec<String> = given.into_iter().map(str::to_owned).collect();
			let env0 = Env::new(Some(&[("WSLENV".into(), "GOPATH/l".into())]));
			let (mut args, mut env) = (given.clone(), env0.clone());
			assert!(!inject("wsl.exe", &mut args, &mut env, &dir), "{given:?}");
			assert_eq!((args, env), (given, env0));
		}
	}

	#[cfg(unix)]
	#[test]
	fn a_shell_in_wsl_reports_its_directory_as_windows_names_it() {
		let bash = ["/opt/homebrew/bin/bash", "/usr/local/bin/bash", "/bin/bash", "/usr/bin/bash"]
			.into_iter()
			.find(|path| Path::new(path).exists() && bash_is_new_enough(path));
		let zsh = ["/bin/zsh", "/usr/bin/zsh"]
			.into_iter()
			.find(|path| Path::new(path).exists());
		// What each shell's `_ksi_wsl_url` makes of a few directories, and
		// whether the variables that started it reached what it runs.
		let paths = "for P in '/mnt/d/a b' /mnt/C /home/me; do";
		let left = "echo \"[${TERN_WSL_INTEGRATION-gone}${KITTY_SHELL_INTEGRATION-gone}]\"";
		let cases = [
			(bash, ".bash_profile", format!("{paths} echo \"<$(_ksi_wsl_url \"$P\")>\"; done")),
			(zsh, ".zshrc", format!("{paths} _ksi_wsl_url \"$P\"; echo \"<$REPLY>\"; done")),
		];
		for (shell, rc, probe) in cases {
			let Some(shell) = shell else {
				continue;
			};
			let name = shell.rsplit('/').next().unwrap_or(shell);
			let integration = scratch(&format!("wsl-{name}"));
			install(&integration).expect("install");
			let home = home(&format!("wsl-{name}-home"), rc);
			let cwd = scratch(&format!("wsl-{name}-cwd"));
			fs::create_dir_all(&cwd).expect("create cwd");
			let input = format!("{probe}\n{left}\nexit\n");
			let output = run_in_wsl(shell, &home, &cwd, &integration, &input);
			assert!(output.contains("MARKER_FROM_RC"), "{shell} did not read {rc}:\n{output:?}");
			assert!(output.contains("\x1b]133;A\x07"), "{shell} did not mark:\n{output:?}");
			let share = format!("\x1b]7;file:////wsl.localhost/Tern-Test{}\x07", url_path(&cwd));
			assert!(output.contains(&share), "{shell} did not report {share:?}:\n{output:?}");
			for want in ["</D:/a%20b>", "</C:/>", "<//wsl.localhost/Tern-Test/home/me>", "[gonegone]"]
			{
				assert!(output.contains(want), "{shell} did not print {want}:\n{output:?}");
			}

			// With its integration out of reach (no drive mounted) it starts
			// as wsl.exe starts it, a login shell, without the integration.
			let missing = scratch(&format!("wsl-{name}-missing"));
			let output = run_in_wsl(shell, &home, &cwd, &missing, &format!("{left}\nexit\n"));
			assert!(output.contains("MARKER_FROM_RC"), "{shell} did not read {rc}:\n{output:?}");
			assert!(!output.contains("\x1b]133;A"), "{shell} was integrated:\n{output:?}");
			assert!(output.contains("[gonegone]"), "{shell} kept the variables:\n{output:?}");

			let _ = fs::remove_dir_all(&home);
			let _ = fs::remove_dir_all(&cwd);
			let _ = fs::remove_dir_all(&integration);
		}
	}

	#[cfg(unix)]
	#[test]
	fn fish_in_wsl_reports_its_directory_as_windows_names_it() {
		let Some(fish) = which_fish() else {
			return;
		};
		let integration = scratch("wsl-fish");
		install(&integration).expect("install");
		let home = scratch("wsl-fish-home");
		fs::create_dir_all(home.join(".config/fish")).expect("create config");
		fs::write(home.join(".config/fish/config.fish"), "echo MARKER_FROM_RC\n").expect("rc");
		let cwd = scratch("wsl-fish-cwd");
		fs::create_dir_all(&cwd).expect("create cwd");
		let input = concat!(
			"for P in '/mnt/d/a b' /mnt/C /home/me /mnt/data; echo \"<\"(__ksi_wsl_url $P)\">\"; \
			 end\n",
			"echo [(set -q TERN_WSL_INTEGRATION; or echo gone)(set -q KITTY_SHELL_INTEGRATION; or \
			 echo gone)]\n",
			"exit\n",
		);
		let output = run_in_wsl(&fish, &home, &cwd, &integration, input);
		assert!(output.contains("MARKER_FROM_RC"), "fish did not read its config:\n{output:?}");
		let share = format!("\x1b]7;file:////wsl.localhost/Tern-Test{}\x07", url_path(&cwd));
		assert!(output.contains(&share), "fish did not report {share:?}:\n{output:?}");
		for want in [
			"</D:/a%20b>",
			"</C:/>",
			"<//wsl.localhost/Tern-Test/home/me>",
			"<//wsl.localhost/Tern-Test/mnt/data>",
			"[gonegone]",
		] {
			assert!(output.contains(want), "fish did not print {want}:\n{output:?}");
		}

		// With its integration out of reach it starts plain, as a login shell.
		let missing = scratch("wsl-fish-missing");
		let output = run_in_wsl(&fish, &home, &cwd, &missing, "exit\n");
		assert!(output.contains("MARKER_FROM_RC"), "fish did not read its config:\n{output:?}");
		// fish 4 marks its prompts itself; only the integration names the share.
		assert!(!output.contains("wsl.localhost"), "fish was integrated:\n{output:?}");

		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&cwd);
		let _ = fs::remove_dir_all(&integration);
	}

	#[cfg(unix)]
	#[test]
	fn a_wsl_login_shell_that_is_neither_bash_nor_zsh_starts_plain() {
		let integration = scratch("wsl-sh");
		install(&integration).expect("install");
		let home = home("wsl-sh-home", ".profile");
		let cwd = scratch("wsl-sh-cwd");
		fs::create_dir_all(&cwd).expect("create cwd");
		let left = "echo \"[${TERN_WSL_INTEGRATION-gone}${KITTY_SHELL_INTEGRATION-gone}]\"";
		let output = run_in_wsl("/bin/sh", &home, &cwd, &integration, &format!("{left}\nexit\n"));
		assert!(output.contains("[gonegone]"), "sh kept the variables:\n{output:?}");
		assert!(!output.contains("\x1b]133;A"), "sh was integrated:\n{output:?}");
		assert!(!output.contains("\x1b]7;"), "sh reported a directory:\n{output:?}");
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&cwd);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	fn inject_leaves_zsh_reading_a_command_string_alone() {
		// zsh reads .zshenv whatever it was asked to do, and the integration
		// itself stays out of the way of a shell with no prompt, so redirecting
		// ZDOTDIR is right even for `zsh -c`.
		let dir = scratch("zsh-command");
		let home = home("zsh-command-home", ".zshrc");
		let mut env = base_env(&home);
		let mut args = vec!["-c".to_owned(), "echo hi".to_owned()];
		assert!(inject("/bin/zsh", &mut args, &mut env, &dir));
		assert_eq!(args, ["-c", "echo hi"], "zsh needs no argument of its own");
		assert_eq!(env.text("ZDOTDIR"), Some(dir.join("zsh").to_str().expect("utf-8")));
		let _ = fs::remove_dir_all(&home);
	}

	#[test]
	fn inject_leaves_zsh_without_startup_files_alone() {
		let dir = scratch("bare-zsh");
		let empty = scratch("bare-home");
		fs::create_dir_all(&empty).expect("create");
		let mut env = base_env(&empty);
		let before = env.clone();
		assert!(!inject("/bin/zsh", &mut Vec::new(), &mut env, &dir));
		assert_eq!(env, before, "nothing is injected for a shell with no rc files");
		let _ = fs::remove_dir_all(&empty);
	}

	#[test]
	fn inject_keeps_the_zsh_directory_it_replaced() {
		let dir = scratch("zdotdir");
		let home_dir = home("zdotdir-home", ".zshrc");
		let mut env = base_env(&home_dir);
		let mut args = Vec::new();
		assert!(inject("/bin/zsh", &mut args, &mut env, &dir));
		assert_eq!(env.text("ZDOTDIR"), Some(dir.join("zsh").to_str().expect("utf-8")));
		// zsh had no ZDOTDIR of its own, so the shim has none to put back.
		assert_eq!(env.text("KITTY_ORIG_ZDOTDIR"), None);
		assert_eq!(env.text(FLAGS), Some("enabled"));

		// With a ZDOTDIR of its own, zsh reads its startup files from there, so
		// that is the directory the shim has to give back.
		let other = home("zdotdir-other", ".zshrc");
		let mut env = base_env(&home_dir);
		env.set("ZDOTDIR", &other);
		assert!(inject("/bin/zsh", &mut args, &mut env, &dir));
		assert_eq!(env.text("KITTY_ORIG_ZDOTDIR"), other.to_str());
		let _ = fs::remove_dir_all(&home_dir);
		let _ = fs::remove_dir_all(&other);
	}

	#[test]
	fn inject_bash_takes_the_startup_options_off_the_command_line() {
		let dir = scratch("bash-args");
		let home = home("bash-args-home", ".bashrc");
		let script = dir
			.join("bash")
			.join("kitty.bash")
			.to_str()
			.expect("utf-8")
			.to_owned();
		let mut env = base_env(&home);
		let mut args = vec!["--norc".to_owned(), "--noprofile".to_owned()];
		assert!(inject("/bin/bash", &mut args, &mut env, &dir));
		assert_eq!(args, ["--rcfile", &script], "bash reads the integration as its rc file");
		assert_eq!(env.text("KITTY_BASH_INJECT"), Some("no-rc no-profile"));
		assert!(env.text("ENV").is_none(), "bash needs ENV only in POSIX mode");

		let mut env = base_env(&home);
		let mut args = vec!["--rcfile".to_owned(), "/tmp/other".to_owned(), "-i".to_owned()];
		assert!(inject("/bin/bash", &mut args, &mut env, &dir));
		assert_eq!(args, ["--rcfile", &script, "-i"]);
		assert_eq!(env.text("KITTY_BASH_RCFILE"), Some("/tmp/other"));
		let _ = fs::remove_dir_all(&home);
	}

	#[test]
	fn inject_bash_uses_posix_mode_for_a_login_shell() {
		let dir = scratch("bash-login");
		let home = home("bash-login-home", ".bashrc");
		let script = dir
			.join("bash")
			.join("kitty.bash")
			.to_str()
			.expect("utf-8")
			.to_owned();
		for program in ["/bin/bash", "-bash"] {
			let mut env = base_env(&home);
			let mut args = vec!["-l".to_owned()];
			assert!(inject(program, &mut args, &mut env, &dir));
			assert_eq!(args, ["--posix", "-l"], "{program}");
			assert_eq!(env.text("ENV"), Some(&script[..]));
			// The integration leaves POSIX mode again, so it must not think the
			// user asked for it.
			assert_eq!(env.text("KITTY_BASH_INJECT"), Some(""));
			assert_eq!(env.text("KITTY_BASH_UNEXPORT_HISTFILE"), Some("1"));
		}
		let mut env = base_env(&home);
		let mut args = vec!["--posix".to_owned(), "-l".to_owned()];
		assert!(inject("/bin/bash", &mut args, &mut env, &dir));
		assert_eq!(args, ["--posix", "-l"]);
		assert_eq!(env.text("KITTY_BASH_INJECT"), Some("posix"), "the user asked for it");
		assert!(env.text("KITTY_BASH_UNEXPORT_HISTFILE").is_none(), "not our doing");
		let _ = fs::remove_dir_all(&home);
	}

	#[test]
	fn inject_honors_the_feature_flags() {
		let dir = scratch("flags");
		let home = home("flags-home", ".bashrc");
		let mut env = base_env(&home);
		env.set(FLAGS, "enabled no-title no-cursor");
		let mut args = Vec::new();
		assert!(inject("/bin/bash", &mut args, &mut env, &dir));
		assert_eq!(env.text(FLAGS), Some("enabled no-title no-cursor"));
		for setting in ["disabled", "enabled disabled", ""] {
			let mut env = base_env(&home);
			env.set(FLAGS, setting);
			let mut args = Vec::new();
			assert!(!inject("/bin/bash", &mut args, &mut env, &dir), "{setting:?}");
			assert!(args.is_empty());
		}
		let mut env = base_env(&home);
		env.set(FLAGS, "invalid");
		let mut args = Vec::new();
		assert!(inject("/bin/bash", &mut args, &mut env, &dir));
		assert_eq!(env.text(FLAGS), Some(DEFAULT_FLAGS));
		let _ = fs::remove_dir_all(&home);
	}

	#[test]
	fn inject_fish_prepends_the_integration_to_the_data_path() {
		let dir = scratch("fish");
		let mut env = base_env(Path::new("/tmp"));
		env.set("XDG_DATA_DIRS", "/usr/share:/usr/local/share");
		let mut args = Vec::new();
		assert!(inject("/usr/bin/fish", &mut args, &mut env, &dir));
		let root = dir.to_str().expect("utf-8");
		assert_eq!(
			env.text("XDG_DATA_DIRS"),
			Some(&format!("{root}:/usr/share:/usr/local/share")[..])
		);
		assert_eq!(env.text("KITTY_FISH_XDG_DATA_DIR"), Some(root));
		let mut env = base_env(Path::new("/tmp"));
		let mut args = Vec::new();
		assert!(inject("fish", &mut args, &mut env, &dir));
		assert_eq!(env.text("XDG_DATA_DIRS"), Some(root));
		assert!(args.is_empty(), "nothing to resume");
	}

	#[test]
	fn inject_fish_resumes_a_program_before_the_first_prompt() {
		let dir = scratch("fish-resume");
		let mut env = base_env(Path::new("/tmp"));
		env.set(RESUME_FILE_ENV, "/tmp/resume.args");
		let mut args = vec!["-l".to_owned()];
		assert!(inject("fish", &mut args, &mut env, &dir));
		assert_eq!(args, ["-C", FISH_RESUME, "-l"]);
	}

	#[test]
	fn inject_powershell_runs_the_integration_after_the_profiles() {
		let dir = scratch("powershell");
		let script = dir.join("powershell").join("kitty-integration.ps1");
		for given in [&[][..], &["-NoLogo"], &["-l", "-NOL", "-NoProfile"]] {
			let mut env = base_env(Path::new("/tmp"));
			let mut args: Vec<String> = given.iter().map(|arg| (*arg).to_owned()).collect();
			assert!(inject("powershell.exe", &mut args, &mut env, &dir), "{given:?}");
			let mut expected: Vec<&str> = given.to_vec();
			expected.extend(["-NoExit", "-Command", POWERSHELL_COMMAND]);
			assert_eq!(args, expected, "the user's options come first, the command last");
			assert_eq!(env.text(POWERSHELL_SCRIPT), script.to_str());
			assert_eq!(env.text(FLAGS), Some(DEFAULT_FLAGS));
		}
		// A command, a script, or an option this does not know runs as given.
		for given in [
			&["-Command", "Get-Date"][..],
			&["-NoLogo", "-File", "x.ps1"],
			&["-c", "ls"],
			&["x.ps1"],
			&["-NoExit"],
			&["-EncodedCommand", "ZQBjAGgAbwA="],
		] {
			let env0 = base_env(Path::new("/tmp"));
			let mut env = env0.clone();
			let mut args: Vec<String> = given.iter().map(|arg| (*arg).to_owned()).collect();
			assert!(!inject("pwsh", &mut args, &mut env, &dir), "{given:?}");
			assert_eq!(args, given, "{given:?}");
			assert_eq!(env, env0, "{given:?}");
		}
	}

	#[test]
	fn inject_cmd_reports_the_directory_ahead_of_the_prompt() {
		let dir = scratch("cmd");
		let mut env = base_env(Path::new("/tmp"));
		assert!(inject("cmd.exe", &mut Vec::new(), &mut env, &dir));
		assert_eq!(env.text("PROMPT"), Some(r"$e]9;9;$P$e\$P$G"));
		// The user's prompt stays, after the report.
		let mut env = base_env(Path::new("/tmp"));
		env.set("PROMPT", "$T$G");
		assert!(inject("CMD.EXE", &mut Vec::new(), &mut env, &dir));
		assert_eq!(env.text("PROMPT"), Some(r"$e]9;9;$P$e\$T$G"));
		// A command, or a pane that reports no directory, runs as given.
		let mut no_cwd = base_env(Path::new("/tmp"));
		no_cwd.set(FLAGS, "enabled no-cwd");
		for (given, env0) in [(&["/c", "dir"][..], base_env(Path::new("/tmp"))), (&[][..], no_cwd)] {
			let mut env = env0.clone();
			let mut args: Vec<String> = given.iter().map(|arg| (*arg).to_owned()).collect();
			assert!(!inject("cmd", &mut args, &mut env, &dir), "{given:?}");
			assert_eq!(args, given, "{given:?}");
			assert_eq!(env, env0, "{given:?}");
		}
	}

	#[test]
	fn inject_xonsh_reads_the_integration_as_its_rc_file() {
		let dir = scratch("xonsh");
		let script = dir.join("xonsh").join("tern-integration.xsh");
		let script = script.to_str().expect("utf-8");
		for given in [
			&[][..],
			&["-l"],
			&["-i", "--login"],
			&["-il"],
			&["-D", "X=1", "-DY=2", "--shell-type", "readline", "--no-script-cache"],
			&["--shell-type=prompt_toolkit", "-st", "rl", "--interactive", "--timings"],
		] {
			let mut env = base_env(Path::new("/tmp"));
			let mut args: Vec<String> = given.iter().map(|arg| (*arg).to_owned()).collect();
			assert!(inject("/usr/bin/xonsh", &mut args, &mut env, &dir), "{given:?}");
			let mut expected: Vec<&str> = given.to_vec();
			expected.extend(["--rc", script]);
			assert_eq!(args, expected, "the user's options come first, the run control file last");
			assert_eq!(env.text(FLAGS), Some(DEFAULT_FLAGS));
		}
		// A command, a script, other run control files, an option with its
		// value missing or one this does not know runs as given.
		for given in [
			&["-c", "ls"][..],
			&["script.xsh"],
			&["-l", "script.xsh", "arg"],
			&["-"],
			&["--rc", "my.xsh"],
			&["--no-rc"],
			&["--no-env"],
			&["--load-origin-env"],
			&["-D"],
			&["-l", "--shell-type"],
			&["-ic", "ls"],
			&["format", "x.xsh"],
		] {
			let env0 = base_env(Path::new("/tmp"));
			let mut env = env0.clone();
			let mut args: Vec<String> = given.iter().map(|arg| (*arg).to_owned()).collect();
			assert!(!inject("xonsh", &mut args, &mut env, &dir), "{given:?}");
			assert_eq!(args, given, "{given:?}");
			assert_eq!(env, env0, "{given:?}");
		}
	}

	#[test]
	fn inject_nu_sources_the_integration_after_the_users_files() {
		let dir = scratch("nu");
		let file = |name: &str| dir.join("nu").join(name).to_string_lossy().into_owned();
		let integration = format!("source r#'{}'#", file("tern-integration.nu"));
		let ssh = format!("; source r#'{}'#", file("ssh.nu"));
		let acp = format!("; source r#'{}'#", file("acp.nu"));
		for given in [
			&[][..],
			&["-l"],
			&["-i", "--login"],
			&["-li"],
			&["-n", "--no-history", "--no-std-lib", "--interactive"],
			&["--config", "my.nu", "--env-config=env.nu", "-I", "lib", "-m", "light"],
		] {
			let mut env = base_env(Path::new("/tmp"));
			let mut args: Vec<String> = given.iter().map(|arg| (*arg).to_owned()).collect();
			assert!(inject("/opt/homebrew/bin/nu", &mut args, &mut env, &dir), "{given:?}");
			let command = format!("{integration}{ssh}");
			let mut expected: Vec<&str> = given.to_vec();
			expected.extend(["-e", command.as_str()]);
			assert_eq!(args, expected, "the user's options come first, the integration last");
			assert_eq!(env.text(FLAGS), Some(DEFAULT_FLAGS));
		}
		// `ssh` only without `no-ssh`, the agent CLIs only with `TERN_ACP`.
		let mut env = base_env(Path::new("/tmp"));
		env.set(FLAGS, "enabled no-ssh");
		env.set("TERN_ACP", "/Applications/Tern.app/Contents/MacOS/tern");
		let mut args = Vec::new();
		assert!(inject("nu.exe", &mut args, &mut env, &dir));
		assert_eq!(args, ["-e".to_owned(), format!("{integration}{acp}")]);
		let mut env = base_env(Path::new("/tmp"));
		env.set("TERN_ACP", "");
		let mut args = Vec::new();
		assert!(inject("nu", &mut args, &mut env, &dir));
		assert!(!args[1].contains("acp.nu"), "{args:?}");
		// A command, a script, its own `-e`, an option with its value missing
		// or one this does not know runs as given.
		for given in [
			&["-c", "ls"][..],
			&["script.nu"],
			&["-l", "script.nu", "arg"],
			&["-e", "print hi"],
			&["--commands", "ls"],
			&["--lsp"],
			&["--mcp"],
			&["--stdin"],
			&["-l", "--config"],
			&["-lc", "ls"],
		] {
			let env0 = base_env(Path::new("/tmp"));
			let mut env = env0.clone();
			let mut args: Vec<String> = given.iter().map(|arg| (*arg).to_owned()).collect();
			assert!(!inject("nu", &mut args, &mut env, &dir), "{given:?}");
			assert_eq!(args, given, "{given:?}");
			assert_eq!(env, env0, "{given:?}");
		}
	}

	#[test]
	fn nu_raw_strings_hold_any_path() {
		assert_eq!(nu_raw_string("/a/b.nu"), "r#'/a/b.nu'#");
		assert_eq!(nu_raw_string("/it's/b.nu"), "r#'/it's/b.nu'#");
		assert_eq!(nu_raw_string("/x'#y/'##z"), "r###'/x'#y/'##z'###");
	}

	#[test]
	fn install_writes_every_script_once() {
		let dir = scratch("scripts");
		install(&dir).expect("install");
		for (relative, body) in SCRIPTS {
			let path = dir.join(relative);
			assert_eq!(fs::read_to_string(&path).expect("script"), *body, "{relative}");
			let stamp = fs::metadata(&path)
				.expect("metadata")
				.modified()
				.expect("mtime");
			install(&dir).expect("install again");
			assert_eq!(
				fs::metadata(&path)
					.expect("metadata")
					.modified()
					.expect("mtime"),
				stamp,
				"{relative} was rewritten"
			);
		}
		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn zsh_reports_its_prompts_and_commands() {
		if !Path::new("/bin/zsh").exists() {
			return;
		}
		let integration = scratch("zsh-run");
		install(&integration).expect("install");
		let home = home("zsh-run-home", ".zshrc");
		let cwd = scratch("zsh-run-cwd with space");
		fs::create_dir_all(&cwd).expect("create cwd");
		let output =
			run_shell("/bin/zsh", &[], &home, &cwd, &integration, "echo hi; false\nexit\n", "enabled");
		assert_marks(
			"zsh",
			&output,
			&cwd,
			"MARKER_FROM_RC",
			"\x1b]133;C;cmdline=echo\\ hi\\;\\ false\x07",
		);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&cwd);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	fn zsh_asks_tern_for_a_question_line_and_puts_the_answer_on_the_next_prompt() {
		if !Path::new("/bin/zsh").exists() {
			return;
		}
		let integration = scratch("zsh-ask");
		install(&integration).expect("install");
		let home = scratch("zsh-ask-home");
		fs::create_dir_all(&home).expect("create home");
		let stub = ask_stub(&home, "echo TAKEN_$((6*7))");
		fs::write(home.join(".zshenv"), format!("export TERN_EXE='{}'\n", stub.display()))
			.expect("write .zshenv");
		fs::write(home.join(".zshrc"), "").expect("write .zshrc");
		// After the first prompt, as zinit's `wait` loads it, a highlighter
		// wraps every built-in widget to call it by its dot name, as
		// zsh-syntax-highlighting and fast-syntax-highlighting do: Enter must
		// still run each line. The question has a quote and a glob: zsh must
		// parse and run none of it. Enter on the next prompt runs the command
		// handed back.
		let wrap = "for w in ${(k)widgets}; do [[ $widgets[$w] == builtin && $w != .* ]] || \
		            continue; eval \"_hl_$w() { zle .$w -- \\\"\\$@\\\" }\"; zle -N $w _hl_$w; \
		            done\n";
		let input = format!("{wrap}false\n? what's in *.rs\n\nfc -ln 1 | sed 's/^/H:/'\nexit\n");
		let output = run_shell("/bin/zsh", &[], &home, &home, &integration, &input, "enabled");
		assert!(!output.contains("No such widget"), "Enter lost its widget:\n{output:?}");
		assert_eq!(
			asked(&home),
			[["ask", "--shell", "zsh", "--status", "1", "--last", "false", "--", " what's in *.rs"]],
			"{output:?}"
		);
		assert!(output.contains("TAKEN_42"), "the command taken did not run:\n{output:?}");
		assert!(
			output.contains("\x1b]133;C;cmdline=\\?\\ what\\'s\\ in\\ \\*.rs\x07"),
			"the line is not marked as the command it stands for:\n{output:?}"
		);
		assert!(!output.contains("unmatched"), "zsh parsed the question:\n{output:?}");
		assert!(output.contains("H:? what's in *.rs\r\n"), "history lost the line:\n{output:?}");
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	/// A stand-in for `tern ask` in `home` (`home/tern`, for `TERN_EXE`): it
	/// logs its arguments for [`asked`] and, as the real one does once the
	/// user takes a command, writes `taken` to its `--out` file.
	fn ask_stub(home: &Path, taken: &str) -> PathBuf {
		let stub = home.join("tern");
		fs::write(
			&stub,
			format!(
				"#!/bin/sh\n{{ printf '%s|' \"$@\"; echo; }} >> '{}'\nwhile [ $# -gt 0 ]; do [ \"$1\" \
				 = --out ] && printf '%s' '{taken}' > \"$2\"; shift; done\n",
				home.join("asked").display()
			),
		)
		.expect("write stub");
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt as _;
			fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod stub");
		}
		stub
	}

	/// The arguments of each run of the stub of [`ask_stub`] in `home`, but
	/// `--out` and its file, a temporary one.
	fn asked(home: &Path) -> Vec<Vec<String>> {
		let text = fs::read_to_string(home.join("asked")).unwrap_or_default();
		text
			.lines()
			.map(|line| {
				let mut args: Vec<String> = line.split('|').map(str::to_owned).collect();
				args.pop();
				if let Some(at) = args.iter().position(|arg| arg == "--out") {
					args.drain(at..(at + 2).min(args.len()));
				}
				args
			})
			.collect()
	}

	/// Whether `bash` takes a key's command editing the line readline holds
	/// and expands `${PS1@P}`: 4.4 or later (macOS's /bin/bash is 3.2).
	#[cfg(unix)]
	fn bash_asks(bash: &str) -> bool {
		std::process::Command::new(bash)
			.args(["-c", "(( BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 404 ))"])
			.status()
			.is_ok_and(|status| status.success())
	}

	#[test]
	#[cfg(unix)]
	fn bash_asks_tern_for_a_question_line_and_puts_the_answer_on_the_next_prompt() {
		let Some(bash) = which("bash").filter(|bash| bash_asks(bash)) else {
			return;
		};
		let integration = scratch("bash-ask");
		install(&integration).expect("install");
		let home = scratch("bash-ask-home");
		fs::create_dir_all(&home).expect("create home");
		let stub = ask_stub(&home, "echo TAKEN_$((6*7))");
		fs::write(home.join(".bashrc"), format!("export TERN_EXE='{}'\n", stub.display()))
			.expect("write .bashrc");
		let input = "false\n? what's in *.rs\n\nhistory | sed 's/^ *[0-9]* */H:/'\nexit\n";
		let output = run_shell(&bash, &[], &home, &home, &integration, input, "enabled");
		assert_eq!(
			asked(&home),
			[["ask", "--shell", "bash", "--status", "1", "--last", "false", "--", " what's in *.rs"]],
			"{output:?}"
		);
		assert!(output.contains("TAKEN_42"), "the command taken did not run:\n{output:?}");
		assert!(
			output.contains("\x1b]133;C;cmdline=\\?\\ what\\'s\\ in\\ \\*.rs\x07"),
			"the line is not marked as the command it stands for:\n{output:?}"
		);
		assert!(output.contains("H:? what's in *.rs\r\n"), "history lost the line:\n{output:?}");
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	#[cfg(unix)]
	fn fish_asks_tern_for_a_question_line_and_puts_the_answer_on_the_next_prompt() {
		let Some(fish) = which_fish() else {
			return;
		};
		let integration = scratch("fish-ask");
		install(&integration).expect("install");
		let home = scratch("fish-ask-home");
		// Named to be read before the integration's own snippet.
		fs::create_dir_all(home.join(".config/fish/conf.d")).expect("create");
		let stub = ask_stub(&home, "echo TAKEN_(math 6 \\* 7)");
		fs::write(
			home.join(".config/fish/conf.d/00-tern.fish"),
			format!("set -gx TERN_EXE '{}'\n", stub.display()),
		)
		.expect("write conf.d");
		// The Enter that runs the command handed back is typed with the
		// question: no prompt mark comes between them.
		let lines = ["false", "? what's in *.rs\r", "for h in $history; echo H:$h; end", "exit"];
		let output = run_prompted(&fish, &[], &home, &home, &integration, &lines);
		assert_eq!(
			asked(&home),
			[["ask", "--shell", "fish", "--status", "1", "--last", "false", "--", " what's in *.rs"]],
			"{output:?}"
		);
		assert!(output.contains("TAKEN_42"), "the command taken did not run:\n{output:?}");
		assert!(
			output.contains("\x1b]133;C;cmdline_url=%3F%20what%27s%20in%20%2A.rs\x07"),
			"the line is not marked as the command it stands for:\n{output:?}"
		);
		assert!(output.contains("H:? what's in *.rs\r\n"), "history lost the line:\n{output:?}");
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[cfg(unix)]
	#[test]
	fn fish_hints_single_commands_but_not_multiline_pastes() {
		let Some(fish) = which_fish() else {
			return;
		};
		let integration = scratch("fish-multiline-hints");
		install(&integration).expect("install");
		let home = scratch("fish-multiline-hints-home");
		let config = home.join(".config/fish");
		fs::create_dir_all(&config).expect("create config");
		fs::write(
			config.join("config.fish"),
			concat!(
				"set -g TERN_LENSES 1\n",
				"function systemctl\n\techo \"SYSTEMD_PAGER=[$SYSTEMD_PAGER]\"\nend\n",
				"function git\n\techo \"GIT_PAGER=[$GIT_PAGER]\"\nend\n",
			),
		)
		.expect("write config");
		let lines = [
			"systemctl status warp-svc.service",
			"\x1b[200~git log \\\n  --oneline\x1b[201~",
			"\x1b[200~systemctl \\\n  status warp-svc.service\x1b[201~",
			"\x1b[200~command -v warp-cli\nsystemctl status warp-svc.service\x1b[201~",
			"\x1b[200~systemctl status\nsystemctl status\x1b[201~",
			"\x1b[200~systemctl status \\\\\nsystemctl status\x1b[201~",
			"\x1b[200~systemctl status # \\\nsystemctl status\x1b[201~",
			"exit",
		];
		let output = run_prompted(&fish, &[], &home, &home, &integration, &lines);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
		assert!(!output.contains("switch:"), "{output:?}");
		assert_eq!(output.matches("GIT_PAGER=[cat]\r\n").count(), 1, "{output:?}");
		assert_eq!(output.matches("SYSTEMD_PAGER=[cat]\r\n").count(), 2, "{output:?}");
		assert_eq!(output.matches("SYSTEMD_PAGER=[]\r\n").count(), 7, "{output:?}");
	}

	/// A stand-in for `tern` in `home` (`home/tern`, for `TERN_ACP` and
	/// `TERN_EXE`): records every call's relevant env vars and arguments to
	/// `home/acp_calls` and creates a real `home/bin/claude` stand-in that
	/// writes `REAL_CLAUDE:<args>` so non-intercepted calls are observable.
	#[cfg(unix)]
	fn acp_stub(home: &Path) -> (PathBuf, PathBuf) {
		use std::os::unix::fs::PermissionsExt as _;
		let stub = home.join("tern");
		fs::write(
			&stub,
			format!(
				"#!/bin/sh\nprintf 'BASE=%s;KEY=%s;FOO=%s' \"${{ANTHROPIC_BASE_URL-}}\" \
				 \"${{ANTHROPIC_API_KEY-}}\" \"${{FOO-}}\" >> '{}'\nfor a in \"$@\"; do printf '|%s' \
				 \"$a\" >> '{}'; done\nprintf '\\n' >> '{}'\nif [ \"${{1-}}\" = ask ]; then\nwhile [ \
				 $# -gt 0 ]; do [ \"$1\" = --out ] && : > \"$2\"; shift; done\nfi\n",
				home.join("acp_calls").display(),
				home.join("acp_calls").display(),
				home.join("acp_calls").display(),
			),
		)
		.expect("write acp stub");
		fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod stub");

		let bin = home.join("bin");
		fs::create_dir_all(&bin).expect("create bin");
		let real_claude = bin.join("claude");
		fs::write(&real_claude, "#!/bin/sh\nprintf 'REAL_CLAUDE:%s\\n' \"$*\"\n")
			.expect("write fake claude");
		fs::set_permissions(&real_claude, fs::Permissions::from_mode(0o755))
			.expect("chmod fake claude");
		(stub, bin)
	}

	/// Lines logged by [`acp_stub`].
	#[cfg(unix)]
	fn acp_calls(home: &Path) -> Vec<String> {
		fs::read_to_string(home.join("acp_calls"))
			.unwrap_or_default()
			.lines()
			.map(str::to_owned)
			.collect()
	}

	#[test]
	#[cfg(unix)]
	fn zsh_captures_aliased_command_and_function_acp_clis() {
		if !Path::new("/bin/zsh").exists() {
			return;
		}
		let integration = scratch("zsh-acp");
		install(&integration).expect("install");
		let home = scratch("zsh-acp-home");
		fs::create_dir_all(&home).expect("create home");
		let (stub, bin) = acp_stub(&home);
		fs::write(
			home.join(".zshenv"),
			format!(
				"export TERN_ACP='{}'\nexport TERN_EXE='{}'\nexport PATH='{}':\"$PATH\"\n",
				stub.display(),
				stub.display(),
				bin.display(),
			),
		)
		.expect("write .zshenv");
		fs::write(
			home.join(".zshrc"),
			"setopt posix_builtins\nalias claude='ANTHROPIC_BASE_URL=http://localhost:4000 \
			 ANTHROPIC_API_KEY=secret42 command claude --dangerously-skip-permissions'\nalias \
			 c='claude --effort high'\ncodex() { FOO=bar command codex --yolo \"$@\"; }\n",
		)
		.expect("write .zshrc");
		let lines = [
			"claude --model opus \"fix it\"",
			"echo LEAK=${ANTHROPIC_API_KEY:-none}",
			"command claude -c",
			"c",
			"codex \"hi there\"",
			&format!("{} --resume", bin.join("claude").display()),
			"command -v claude",
			"TERN_TSP=0 command claude --plain-arg",
			"claude -p hi | cat",
			"? quick question",
			"fc -ln 1 | sed 's/^/H:/'",
			"exit",
		];
		let output = run_prompted("/bin/zsh", &[], &home, &home, &integration, &lines);
		let calls = acp_calls(&home);
		assert_eq!(
			calls,
			[
				"BASE=http://localhost:4000;KEY=secret42;FOO=|acp|--typed=claude|--dangerously-skip-permissions|--model|opus|fix it",
				"BASE=;KEY=;FOO=|acp|--typed=claude|-c",
				"BASE=http://localhost:4000;KEY=secret42;FOO=|acp|--typed=claude|--dangerously-skip-permissions|--effort|high",
				"BASE=;KEY=;FOO=bar|acp|--typed=codex|--yolo|hi there",
				"BASE=;KEY=;FOO=|acp|--typed=claude|--resume",
				"BASE=;KEY=;FOO=|ask|--shell|zsh|--status|0|--out|/dev/fd/3|--last|claude -p hi | cat|--| quick question",
			],
			"output:\n{output:?}"
		);
		let before_inspect = output.split("command -v claude").next().unwrap_or(&output);
		assert!(output.contains("LEAK=none"), "env var leaked into parent shell:\n{output:?}");
		assert!(
			!before_inspect.contains("secret42"),
			"alias secret leaked to terminal output:\n{before_inspect:?}"
		);
		assert!(
			output.contains("REAL_CLAUDE:--plain-arg"),
			"TERN_TSP=0 did not bypass ACP:\n{output:?}"
		);
		assert!(
			output.contains("REAL_CLAUDE:--dangerously-skip-permissions -p hi"),
			"piped command did not bypass ACP:\n{output:?}"
		);
		assert!(
			output.contains("alias claude='ANTHROPIC_BASE_URL=http://localhost:4000"),
			"command -v claude did not run builtin:\n{output:?}"
		);
		assert!(
			output.contains("H:claude --model opus \"fix it\"\r\n"),
			"history lost original typed line:\n{output:?}"
		);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	#[cfg(unix)]
	fn bash_captures_aliased_command_and_function_acp_clis() {
		let Some(bash) = which("bash").filter(|bash| bash_asks(bash)) else {
			return;
		};
		let integration = scratch("bash-acp");
		install(&integration).expect("install");
		let home = scratch("bash-acp-home");
		fs::create_dir_all(&home).expect("create home");
		let (stub, bin) = acp_stub(&home);
		fs::write(
			home.join(".bashrc"),
			format!(
				"export TERN_ACP='{}'\n\
				 export TERN_EXE='{}'\n\
				 export PATH='{}':\"$PATH\"\n\
				 alias claude='ANTHROPIC_BASE_URL=http://localhost:4000 ANTHROPIC_API_KEY=secret42 command claude --dangerously-skip-permissions'\n\
				 alias c='claude --effort high'\n\
				 codex() {{ FOO=bar command codex --yolo \"$@\"; }}\n",
				stub.display(),
				stub.display(),
				bin.display(),
			),
		)
		.expect("write .bashrc");
		let lines = [
			"claude --model opus \"fix it\"",
			"echo LEAK=${ANTHROPIC_API_KEY:-none}",
			"command claude -c",
			"c",
			"codex \"hi there\"",
			&format!("{} --resume", bin.join("claude").display()),
			"command -v claude",
			"TERN_TSP=0 command claude --plain-arg",
			"claude -p hi | cat",
			"history | sed 's/^ *[0-9]* */H:/'",
			"exit",
		];
		let output = run_prompted(&bash, &[], &home, &home, &integration, &lines);
		let calls = acp_calls(&home);
		assert_eq!(
			calls,
			[
				"BASE=http://localhost:4000;KEY=secret42;FOO=|acp|--typed=claude|--dangerously-skip-permissions|--model|opus|fix it",
				"BASE=;KEY=;FOO=|acp|--typed=claude|-c",
				"BASE=http://localhost:4000;KEY=secret42;FOO=|acp|--typed=claude|--dangerously-skip-permissions|--effort|high",
				"BASE=;KEY=;FOO=bar|acp|--typed=codex|--yolo|hi there",
				"BASE=;KEY=;FOO=|acp|--typed=claude|--resume",
			],
			"output:\n{output:?}"
		);
		let before_inspect = output.split("command -v claude").next().unwrap_or(&output);
		assert!(output.contains("LEAK=none"), "env var leaked into parent shell:\n{output:?}");
		assert!(
			!before_inspect.contains("secret42"),
			"alias secret leaked to terminal output:\n{before_inspect:?}"
		);
		assert!(
			output.contains("REAL_CLAUDE:--plain-arg"),
			"TERN_TSP=0 did not bypass ACP:\n{output:?}"
		);
		assert!(
			output.contains("REAL_CLAUDE:--dangerously-skip-permissions -p hi"),
			"piped command did not bypass ACP:\n{output:?}"
		);
		assert!(
			output.contains("alias claude='ANTHROPIC_BASE_URL=http://localhost:4000"),
			"command -v claude did not run builtin:\n{output:?}"
		);
		assert!(
			output.contains("H:claude --model opus \"fix it\"\r\n"),
			"history lost original typed line:\n{output:?}"
		);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	#[cfg(unix)]
	fn fish_captures_aliased_command_and_function_acp_clis() {
		let Some(fish) = which_fish() else {
			return;
		};
		let integration = scratch("fish-acp");
		install(&integration).expect("install");
		let home = scratch("fish-acp-home");
		fs::create_dir_all(home.join(".config/fish/conf.d")).expect("create");
		let (stub, bin) = acp_stub(&home);
		fs::write(
			home.join(".config/fish/conf.d/00-tern.fish"),
			format!(
				"set -gx TERN_ACP '{}'\n\
				 set -gx TERN_EXE '{}'\n\
				 set -gx PATH '{}' $PATH\n\
				 alias claude='ANTHROPIC_BASE_URL=http://localhost:4000 ANTHROPIC_API_KEY=secret42 command claude --dangerously-skip-permissions'\n\
				 alias c='claude --effort high'\n\
				 function codex; FOO=bar command codex --yolo $argv; end\n",
				stub.display(),
				stub.display(),
				bin.display(),
			),
		)
		.expect("write conf.d");
		let lines = [
			"claude --model opus \"fix it\"",
			"echo LEAK=(set -q ANTHROPIC_API_KEY; and echo $ANTHROPIC_API_KEY; or echo none)",
			"command claude -c",
			"c",
			"codex \"hi there\"",
			&format!("{} --resume", bin.join("claude").display()),
			"command -v claude",
			"TERN_TSP=0 command claude --plain-arg",
			"claude -p hi | cat",
			"for h in $history; echo H:$h; end",
			"exit",
		];
		let output = run_prompted(&fish, &[], &home, &home, &integration, &lines);
		let calls = acp_calls(&home);
		assert_eq!(
			calls,
			[
				"BASE=http://localhost:4000;KEY=secret42;FOO=|acp|--typed=claude|--dangerously-skip-permissions|--model|opus|fix it",
				"BASE=;KEY=;FOO=|acp|--typed=claude|-c",
				"BASE=http://localhost:4000;KEY=secret42;FOO=|acp|--typed=claude|--dangerously-skip-permissions|--effort|high",
				"BASE=;KEY=;FOO=bar|acp|--typed=codex|--yolo|hi there",
				"BASE=;KEY=;FOO=|acp|--typed=claude|--resume",
			],
			"output:\n{output:?}"
		);
		assert!(output.contains("LEAK=none"), "env var leaked into parent shell:\n{output:?}");
		assert!(!output.contains("secret42"), "alias secret leaked to terminal output:\n{output:?}");
		assert!(
			output.contains("REAL_CLAUDE:--plain-arg"),
			"TERN_TSP=0 did not bypass ACP:\n{output:?}"
		);
		assert!(
			output.contains("REAL_CLAUDE:--dangerously-skip-permissions -p hi"),
			"piped command did not bypass ACP:\n{output:?}"
		);
		assert!(
			output.contains("H:claude --model opus \"fix it\"\r\n"),
			"history lost original typed line:\n{output:?}"
		);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	#[cfg(unix)]
	fn powershell_captures_aliased_command_and_function_acp_clis() {
		let Some(pwsh) = which("pwsh") else {
			return;
		};
		let integration = scratch("pwsh-acp");
		install(&integration).expect("install");
		let home = scratch("pwsh-acp-home");
		let profile = home.join(".config/powershell");
		fs::create_dir_all(&profile).expect("create");
		let (stub, bin) = acp_stub(&home);
		fs::write(
			profile.join("Microsoft.PowerShell_profile.ps1"),
			format!(
				"$env:TERN_ACP = '{}'\n\
				 $env:TERN_EXE = '{}'\n\
				 $env:PATH = '{}' + [System.IO.Path]::PathSeparator + $env:PATH\n\
				 function claude {{\n\
				   $env:ANTHROPIC_BASE_URL = 'http://localhost:4000'\n\
				   $env:ANTHROPIC_API_KEY = 'secret42'\n\
				   & (Get-Command claude -CommandType Application)[0] --dangerously-skip-permissions @args\n\
				 }}\n\
				 Set-Alias c claude\n\
				 function codex {{ $env:FOO = 'bar'; & codex.exe --yolo @args }}\n",
				stub.display(),
				stub.display(),
				bin.display(),
			),
		)
		.expect("write profile");
		let lines = [
			"claude --model opus \"fix it\"",
			"Write-Output \"LEAK=$(if ($env:ANTHROPIC_API_KEY) { $env:ANTHROPIC_API_KEY } else { \
			 'none' })\"",
			"& (Get-Command claude -CommandType Application)[0] -c",
			"c --effort high",
			"codex \"hi there\"",
			&format!("& '{}' --resume", bin.join("claude").display()),
			"$env:FOO = 'inline'; & (Get-Command claude -CommandType Application) -r",
			"Get-Command claude | Out-Null; Write-Output GCM_OK",
			"$env:TERN_TSP = '0'; & (Get-Command claude -CommandType Application)[0] --plain-arg",
			"Remove-Item Env:TERN_TSP -ErrorAction Ignore",
			"claude -p hi | ForEach-Object { $_ }",
			"exit",
		];
		let output = run_prompted(&pwsh, &["-NoLogo"], &home, &home, &integration, &lines);
		let calls = acp_calls(&home);
		assert_eq!(
			calls,
			[
				"BASE=http://localhost:4000;KEY=secret42;FOO=|acp|--typed=claude|--dangerously-skip-permissions|--model|opus|fix it",
				"BASE=;KEY=;FOO=|acp|--typed=claude|-c",
				"BASE=http://localhost:4000;KEY=secret42;FOO=|acp|--typed=claude|--dangerously-skip-permissions|--effort|high",
				"BASE=;KEY=;FOO=bar|acp|--typed=codex|--yolo|hi there",
				"BASE=;KEY=;FOO=|acp|--typed=claude|--resume",
				"BASE=;KEY=;FOO=inline|acp|--typed=claude|-r",
			],
			"output:\n{output:?}"
		);
		assert!(output.contains("LEAK=none"), "env var leaked into parent shell:\n{output:?}");
		assert!(
			!output.contains("secret42"),
			"wrapper secret leaked to terminal output:\n{output:?}"
		);
		assert!(output.contains("GCM_OK"), "Get-Command claude failed:\n{output:?}");
		assert!(
			output.contains("REAL_CLAUDE:--plain-arg"),
			"TERN_TSP=0 did not bypass ACP:\n{output:?}"
		);
		assert!(
			output.contains("REAL_CLAUDE:--dangerously-skip-permissions -p hi"),
			"piped command did not bypass ACP:\n{output:?}"
		);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	#[cfg(unix)]
	fn nu_asks_tern_at_a_question_mark_on_an_empty_prompt() {
		let Some(nu) = which("nu") else {
			return;
		};
		let integration = scratch("nu-ask");
		install(&integration).expect("install");
		let home = scratch("nu-ask-home");
		fs::create_dir_all(&home).expect("create home");
		let stub = ask_stub(&home, "print $\"TAKEN_(6 * 7)\"");
		for config in [".config/nushell", "Library/Application Support/nushell"] {
			let config = home.join(config);
			fs::create_dir_all(&config).expect("create");
			fs::write(config.join("env.nu"), "").expect("write env.nu");
			fs::write(
				config.join("config.nu"),
				format!("$env.config.show_banner = false\n$env.TERN_EXE = '{}'\n", stub.display()),
			)
			.expect("write config.nu");
		}
		// `?` mid-line is typed; at an empty prompt it asks, and Enter runs the
		// command handed back. nu drops what was typed while it handled the
		// `?`, so each `?` ends what is typed at once and an Enter follows at
		// the next prompt.
		let lines = ["print a?", "", "^false", "?", "", "exit"];
		let output = run_prompted_at(&nu, &["-l"], &home, &home, &integration, &lines, "\x1b[?2004h");
		assert!(
			output.contains("\x1b]133;C;cmdline_url=print%20a%3F\x07"),
			"`?` in a line was not typed:\n{output:?}"
		);
		assert_eq!(
			asked(&home),
			[["ask", "--shell", "nushell", "--status", "1", "--last", "^false", "--", ""]],
			"{output:?}"
		);
		assert!(output.contains("TAKEN_42"), "the command taken did not run:\n{output:?}");
		assert!(
			output.contains("\x1b]133;C;cmdline_url=%3F\x07"),
			"the question is not marked as a command:\n{output:?}"
		);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	#[cfg(unix)]
	fn powershell_asks_tern_for_a_question_line_and_puts_the_answer_on_the_next_prompt() {
		let Some(pwsh) = which("pwsh") else {
			return;
		};
		let integration = scratch("pwsh-ask");
		install(&integration).expect("install");
		let home = scratch("pwsh-ask-home");
		let profile = home.join(".config/powershell");
		fs::create_dir_all(&profile).expect("create");
		let stub = ask_stub(&home, "\"TAKEN_$(6*7)\"");
		fs::write(
			profile.join("Microsoft.PowerShell_profile.ps1"),
			format!("$env:TERN_EXE = '{}'\n", stub.display()),
		)
		.expect("write");
		// `cd` moves PowerShell's location, not its process: omp hears where
		// the prompt is.
		let project = home.join("project");
		fs::create_dir_all(&project).expect("create");
		let project = project
			.canonicalize()
			.expect("canonicalize")
			.display()
			.to_string();
		let lines = ["Set-Location project", "false", "? what's in *.rs", "", "exit"];
		let output = run_prompted(&pwsh, &["-NoLogo"], &home, &home, &integration, &lines);
		assert_eq!(
			asked(&home),
			[[
				"ask",
				"--shell",
				"powershell",
				"--status",
				"1",
				"--cwd",
				project.as_str(),
				"--last",
				"false",
				"--",
				" what's in *.rs"
			]],
			"{output:?}"
		);
		assert!(output.contains("TAKEN_42"), "the command taken did not run:\n{output:?}");
		assert!(
			output.contains("\x1b]133;C;cmdline_url=%3F%20what%27s%20in%20%2A.rs\x07"),
			"the line is not marked as the command it stands for:\n{output:?}"
		);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	#[cfg(unix)]
	fn xonsh_asks_tern_for_a_question_line_and_puts_the_answer_on_the_next_prompt() {
		let Some(xonsh) = which("xonsh") else {
			return;
		};
		let integration = scratch("xonsh-ask");
		install(&integration).expect("install");
		let home = scratch("xonsh-ask-home");
		fs::create_dir_all(&home).expect("create home");
		let stub = ask_stub(&home, "print(f\"TAKEN_{6*7}\")");
		fs::write(
			home.join(".xonshrc"),
			format!("$TERN_EXE = '{}'\n$PROMPT = 'OK> '\n", stub.display()),
		)
		.expect("write .xonshrc");
		// A question ending in a colon would otherwise open a block.
		let lines = ["false", "? what's in *.rs:", "", "exit"];
		let output = run_prompted(&xonsh, &["-l"], &home, &home, &integration, &lines);
		assert_eq!(
			asked(&home),
			[[
				"ask",
				"--shell",
				"xonsh",
				"--status",
				"1",
				"--last",
				"false",
				"--",
				" what's in *.rs:"
			]],
			"{output:?}"
		);
		assert!(output.contains("TAKEN_42"), "the command taken did not run:\n{output:?}");
		assert!(
			output.contains("\x1b]133;C;cmdline_url=%3F%20what%27s%20in%20%2A.rs%3A\x07"),
			"the line is not marked as the command it stands for:\n{output:?}"
		);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	fn zsh_keeps_what_the_users_zshenv_defines() {
		// With no ZDOTDIR of its own, zsh reads `~/.zshenv`; the shim has to
		// find it there too, and its aliases have to reach the prompt.
		if !Path::new("/bin/zsh").exists() {
			return;
		}
		let integration = scratch("zshenv-run");
		install(&integration).expect("install");
		let home = scratch("zshenv-run-home");
		fs::create_dir_all(&home).expect("create home");
		fs::write(home.join(".zshenv"), "alias from_zshenv='echo ZSHENV_ALIAS_RAN'\n")
			.expect("write .zshenv");
		fs::write(home.join(".zshrc"), "").expect("write .zshrc");
		let output = run_shell(
			"/bin/zsh",
			&["-l"],
			&home,
			&home,
			&integration,
			"from_zshenv\nexit\n",
			"enabled",
		);
		assert!(output.contains("ZSHENV_ALIAS_RAN"), "~/.zshenv was not read:\n{output:?}");
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	#[cfg(unix)]
	fn bash_ble_marks_the_first_prompt_when_startup_files_attach_the_editor() {
		if !Path::new("/bin/bash").exists() {
			return;
		}
		let integration = scratch("bash-ble-first-prompt");
		install(&integration).expect("install");
		let home = home("bash-ble-first-prompt-home", ".bashrc");
		// Replay ble.sh's startup contract: defer to PROMPT_COMMAND during
		// injection; otherwise draw immediately. Once attached, the editor
		// owns the prompt and Bash's own PS1 output is suppressed.
		fs::write(
			home.join(".bashrc"),
			r#"BLE_VERSION=0.4
PS1='ble> '
blehook() {
	case $1 in PRECMD+=*) precmd=${1#*=} ;; esac
}
draw_prompt() {
	eval "${precmd-}"
	local rendered=${PS1//\\[/}
	printf '%s' "${rendered//\\]/}" >&2
	exec 2>/dev/null
}
ble-attach() {
	if [[ ${kitty_bash_inject-} ]]; then
		PROMPT_COMMAND=draw_prompt
	else
		draw_prompt
	fi
}
ble-attach
"#,
		)
		.unwrap();
		let output = run_shell(
			"/bin/bash",
			&[],
			&home,
			&home,
			&integration,
			"printf 'FIRST_PROMPT_%s\\n' OK; exit\n",
			"enabled",
		);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);

		let (before, after) = output
			.split_once("ble> ")
			.expect("editor drew its first prompt");
		assert!(before.ends_with("\x1b]133;A\x07"), "{output:?}");
		assert!(after.starts_with("\x1b]133;B\x07"), "{output:?}");
		assert!(!before.contains("\x1b]133;D;"), "{output:?}");
		assert!(after.contains("FIRST_PROMPT_OK"), "{output:?}");
	}

	#[test]
	fn bash_ble_reports_only_accepted_lines_between_prompt_hooks() {
		if !Path::new("/bin/bash").exists() {
			return;
		}
		let integration = scratch("bash-ble");
		install(&integration).expect("install");
		let home = home("bash-ble-home", ".bashrc");
		// ble.sh saves PROMPT_COMMAND on attach. Replay its hook order,
		// including the redraw before PRECMD and a compound prompt entry.
		fs::write(
			home.join(".bashrc"),
			r#"BLE_VERSION=0.4
blehook() {
	case $1 in
		PREEXEC+=*) before=${1#*=} ;;
		PRECMD+=*) prompt=${1#*=} ;;
	esac
}
ble-edit/exec/.adjust-eol() { :; }
__zoxide_hook() { :; }
alias ll='echo listing'
PROMPT_COMMAND='__zoxide_hook || builtin true'
"#,
		)
		.unwrap();
		let output = run_shell(
			"/bin/bash",
			&[],
			&home,
			&home,
			&integration,
			r#"$before ll; ll; ble-edit/exec/.adjust-eol; eval "$prompt"; __zoxide_hook || builtin true; printf 'title;prompt'; $before 'echo second'; echo second; _ble_edit_exec_lastexit=7; ble-edit/exec/.adjust-eol
exit
"#,
			"enabled",
		);
		let marks: Vec<_> = output
			.split("\x1b]133;")
			.skip(1)
			.filter_map(|s| s.split_once('\x07').map(|(mark, _)| mark))
			.filter(|m| m.starts_with("C;") || m.starts_with("D;"))
			.collect();
		assert_eq!(marks, [
			r"C;cmdline=ll;cmdline_expanded=echo\ listing",
			"D;0",
			r"C;cmdline=echo\ second",
			"D;7"
		]);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	/// Asserts the native prompt started. Only `native-prompt.bash` writes
	/// this, so it proves the integration found the script beside it.
	fn assert_native_prompt(output: &str) {
		assert!(output.contains("\x1b_npp;s;"), "the native prompt did not start:\n{output:?}");
	}

	#[cfg(unix)]
	#[test]
	fn bash_finds_the_native_prompt_beside_a_path_with_a_backslash() {
		// A Unix directory name may hold a literal `\`, even alongside spaces.
		if !Path::new("/bin/bash").exists() {
			return;
		}
		let integration = scratch("bash-cache\\dir with spaces");
		install(&integration).expect("install");
		let home = home("bash-backslash-home", ".bashrc");
		let output =
			run_shell("/bin/bash", &[], &home, &home, &integration, "exit\n", "native-prompt=rainbow");
		assert_native_prompt(&output);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[cfg(windows)]
	#[test]
	fn bash_finds_the_native_prompt_beside_a_windows_env_path() {
		// Tern passes `ENV` as the Windows spelling
		// (`C:\Users\me\bash\kitty.bash`), where `%/*` finds no `/`.
		let Some(bash) = git_bash() else {
			return;
		};
		let integration = scratch("bash-windows-path with spaces");
		install(&integration).expect("install");
		let home = home("bash-windows-path-home", ".bashrc");
		let mut env = base_env(&home);
		env.set(FLAGS, "native-prompt=rainbow");
		let mut args = vec!["--noprofile".to_owned(), "-il".to_owned()];
		assert!(inject(&bash, &mut args, &mut env, &integration));
		// Run the final prompt hook after login startup, routing its bytes to
		// stdout instead of /dev/tty: the system ConPTY can swallow APCs.
		let probe = r#"_ksi_emit() { builtin printf '%s' "$1"; }; _ksi_arm"#;
		let output = std::process::Command::new(bash)
			.args(args)
			.args(["-c", probe])
			.env_clear()
			.envs(env.entries().iter().map(|(name, value)| (name, value)))
			.current_dir(&home)
			.output()
			.expect("run Git Bash");
		assert_native_prompt(&String::from_utf8_lossy(&output.stdout));
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	/// Git for Windows' bash, which is what a Windows pane runs.
	#[cfg(windows)]
	fn git_bash() -> Option<String> {
		let root = std::env::var_os("ProgramFiles")?;
		["Git\\bin\\bash.exe", "Git\\usr\\bin\\bash.exe"]
			.into_iter()
			.map(|relative| Path::new(&root).join(relative))
			.find(|path| path.is_file())
			.map(|path| path.to_string_lossy().into_owned())
	}

	#[test]
	fn bash_reports_its_prompts_and_commands() {
		if !Path::new("/bin/bash").exists() {
			return;
		}
		let integration = scratch("bash-run");
		install(&integration).expect("install");
		let home = home("bash-run-home", ".bashrc");
		let cwd = scratch("bash-run-cwd with space");
		fs::create_dir_all(&cwd).expect("create cwd");
		let output = run_shell(
			"/bin/bash",
			&[],
			&home,
			&cwd,
			&integration,
			"echo hi; false\nexit\n",
			"enabled",
		);
		assert_marks(
			"bash",
			&output,
			&cwd,
			"MARKER_FROM_RC",
			"\x1b]133;C;cmdline=echo\\ hi\\;\\ false\x07",
		);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&cwd);
		let _ = fs::remove_dir_all(&integration);
	}

	/// Asserts `output` reports the aliased lines `gst` and `gsta list` with
	/// the aliases [`alias_home`] defines expanded.
	fn assert_aliases_expanded(shell: &str, output: &str) {
		for mark in [
			"\x1b]133;C;cmdline=gst;cmdline_expanded=echo\\ GST_RAN\x07",
			"\x1b]133;C;cmdline=gsta\\ list;cmdline_expanded=echo\\ GSTA_RAN\\ list\x07",
		] {
			assert!(output.contains(mark), "{shell} did not report {mark:?}:\n{output:?}");
		}
	}

	/// A home whose startup file `rc` defines the aliases `gst` and `gsta`.
	fn alias_home(tag: &str, rc: &str) -> PathBuf {
		let home = scratch(tag);
		fs::create_dir_all(&home).expect("create home");
		fs::write(home.join(rc), "alias gst='echo GST_RAN'\nalias gsta='echo GSTA_RAN'\n")
			.expect("write rc");
		home
	}

	#[test]
	fn zsh_reports_one_word_aliases_expanded() {
		// A one-word line is where `${${(z)1}[1]}` took the first character.
		if !Path::new("/bin/zsh").exists() {
			return;
		}
		let integration = scratch("zsh-alias");
		install(&integration).expect("install");
		let home = alias_home("zsh-alias-home", ".zshrc");
		let input = "gst\ngsta list\nexit\n";
		let output = run_shell("/bin/zsh", &[], &home, &home, &integration, input, "enabled");
		assert_aliases_expanded("zsh", &output);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	fn bash_reports_aliases_expanded() {
		if !Path::new("/bin/bash").exists() {
			return;
		}
		let integration = scratch("bash-alias");
		install(&integration).expect("install");
		let home = alias_home("bash-alias-home", ".bashrc");
		let input = "gst\ngsta list\nexit\n";
		let output = run_shell("/bin/bash", &[], &home, &home, &integration, input, "enabled");
		assert_aliases_expanded("bash", &output);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	/// A home whose startup file `rc` defines the aliases [`alias_home`] does
	/// after `hostile`, aliases that would rewrite the integration's own code
	/// if it were read with them on.
	fn hostile_alias_home(tag: &str, rc: &str, hostile: &str) -> PathBuf {
		let home = alias_home(tag, rc);
		let aliases = fs::read_to_string(home.join(rc)).expect("read rc");
		fs::write(home.join(rc), format!("{hostile}\n{aliases}")).expect("write rc");
		home
	}

	/// Asserts `output` shows the integration working through the aliases
	/// [`hostile_alias_home`] defines: nothing it read was rewritten, and the
	/// user's own aliases still work and are reported.
	fn assert_survives_hostile_aliases(shell: &str, output: &str) {
		for broken in ["HOSTILE", "parse error", "syntax error"] {
			assert!(!output.contains(broken), "{shell} printed {broken:?}:\n{output:?}");
		}
		assert!(output.contains("\x1b]133;A\x07"), "{shell} marked no prompt:\n{output:?}");
		assert!(output.contains("\x1b]133;D;1\x07"), "{shell} reported no failure:\n{output:?}");
		assert_aliases_expanded(shell, output);
	}

	#[test]
	fn zsh_reads_its_integration_whatever_aliases_the_zshenv_defines() {
		// `~/.zshenv` runs before the integration is read; global aliases
		// apply to any word, and aliases to reserved words and builtins
		// to every command. (The system's own zshrc would break on them: it
		// is skipped.)
		if !Path::new("/bin/zsh").exists() {
			return;
		}
		let integration = scratch("zsh-hostile");
		install(&integration).expect("install");
		let hostile = concat!(
			"setopt no_global_rcs\n",
			"for c in {A..Z}; do alias -g $c=' | rg -i '; done\n",
			"alias -g L='| less' NUL='>/dev/null 2>&1'\n",
			"for c in for case if while local typeset print printf read return cd ls grep cat git ",
			"setopt emulate source eval command test unset export trap; do ",
			"alias $c=\"echo HOSTILE-$c\"; done",
		);
		let home = hostile_alias_home("zsh-hostile-home", ".zshenv", hostile);
		fs::write(home.join(".zshrc"), "").expect("write .zshrc");
		let input = "gst\ngsta list\nfalse\nexit\n";
		let output = run_shell("/bin/zsh", &[], &home, &home, &integration, input, "enabled");
		assert_survives_hostile_aliases("zsh", &output);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	fn zsh_marks_its_prompts_whatever_options_the_zshrc_sets() {
		// A theme's hook after the integration's has the marks put back once
		// every hook has run (`sched`), in code zsh parses then, with the
		// user's options and aliases: an anonymous function there broke on
		// `ignore_braces` and `alias '{'=…`, and with `ksh_arrays` the marks
		// came out as the first one followed by `[1]` and `[2]`.
		if !Path::new("/bin/zsh").exists() {
			return;
		}
		let integration = scratch("zsh-options");
		install(&integration).expect("install");
		let home = scratch("zsh-options-home");
		fs::create_dir_all(&home).expect("create home");
		let rc = concat!(
			"theme_precmd() { PS1='THEME> ' }\n",
			"precmd_functions+=(theme_precmd)\n",
			"setopt ksh_arrays sh_word_split no_unset glob_subst rc_expand_param ignore_braces\n",
			"alias -g G=' | rg -i '\n",
			"alias '{'='echo HOSTILE-brace'\n",
		);
		fs::write(home.join(".zshrc"), rc).expect("write .zshrc");
		let output =
			run_shell("/bin/zsh", &[], &home, &home, &integration, "false\nexit\n", "enabled");
		for broken in ["HOSTILE", "parse error", "not set", "bad math", "[1]"] {
			assert!(!output.contains(broken), "zsh printed {broken:?}:\n{output:?}");
		}
		assert!(
			output.contains("\x1b]133;A\x07THEME> \x1b]133;B\x07"),
			"the theme's prompt is not marked:\n{output:?}"
		);
		assert!(output.contains("\x1b]133;D;1\x07"), "zsh reported no failure:\n{output:?}");
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	fn bash_reads_its_integration_whatever_aliases_the_bashrc_defines() {
		// The integration reads `~/.bashrc` itself, and then the rest of its
		// own code: with the user's aliases on, `alias if=…` breaks it, and
		// `alias builtin=…` breaks turning them off, the prompt command and
		// every `$(builtin …)`, which bash reads again each time it runs one.
		if !Path::new("/bin/bash").exists() {
			return;
		}
		let integration = scratch("bash-hostile");
		install(&integration).expect("install");
		let hostile = concat!(
			"for c in if then fi for do done case esac while return local declare printf read ",
			"history cd unset export trap eval builtin; do alias $c=\"echo HOSTILE-$c\"; done",
		);
		let home = hostile_alias_home("bash-hostile-home", ".bashrc", hostile);
		let input = "gst\ngsta list\nfalse\nexit\n";
		let output = run_shell("/bin/bash", &[], &home, &home, &integration, input, "enabled");
		assert_survives_hostile_aliases("bash", &output);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	fn bash_reports_chained_aliases_expanded_and_hints_their_pager() {
		// `gd` is `g diff` and `g` is `git`: bash expands an alias that an
		// alias's value starts with, and the word after an alias whose value
		// ends in a blank (`t`), but not an alias inside its own value (`git`).
		// The hints come from what runs: `git diff` is kept from paging.
		if !Path::new("/bin/bash").exists() {
			return;
		}
		let integration = scratch("bash-chain");
		install(&integration).expect("install");
		let home = scratch("bash-chain-home");
		fs::create_dir_all(&home).expect("create home");
		let rc = concat!(
			"TERN_LENSES=1\n",
			"git() { echo \"PAGER=[${GIT_PAGER-unset}]\"; }\n",
			"alias g=git gd='g diff' t='time ' git='git --no-pager'\n",
		);
		fs::write(home.join(".bashrc"), rc).expect("write rc");
		let input = "gd\nt gd\nexit\n";
		let output = run_shell("/bin/bash", &[], &home, &home, &integration, input, "enabled");
		for mark in [
			"\x1b]133;C;cmdline=gd;cmdline_expanded=git\\ --no-pager\\ diff\x07",
			"\x1b]133;C;cmdline=t\\ gd;cmdline_expanded=time\\ git\\ --no-pager\\ diff\x07",
		] {
			assert!(output.contains(mark), "bash did not report {mark:?}:\n{output:?}");
		}
		assert_eq!(output.matches("PAGER=[cat]").count(), 2, "{output:?}");
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	/// What `shell` writes for `input` typed in a home with these git `aliases`
	/// and `config`, where `git` prints the pager it was given and an ERR trap
	/// tells when it fires; `None` without the shell or git.
	fn run_git_aliases(
		shell: &str,
		name: &str,
		aliases: &str,
		config: &str,
		rc: &str,
		input: &str,
	) -> Option<String> {
		which("git")?;
		if !Path::new(shell).exists() {
			return None;
		}
		let integration = scratch(&format!("{}-{name}", &shell[5..]));
		install(&integration).expect("install");
		let home = scratch(&format!("{}-{name}-home", &shell[5..]));
		fs::create_dir_all(home.join("bin")).expect("create home");
		fs::write(home.join(".gitconfig"), format!("[alias]\n{aliases}{config}"))
			.expect("write .gitconfig");
		let script = format!(
			"TERN_LENSES=1\nPATH=$HOME/bin:$PATH\nexport GIT_CONFIG_NOSYSTEM=1\ngit() {{ echo \
			 \"PAGER=[${{GIT_PAGER-unset}}]\"; }}\nalias g=git\ntrap 'echo ERR_FIRED' ERR\n{rc}",
		);
		let file = if shell.ends_with("zsh") {
			".zshrc"
		} else {
			".bashrc"
		};
		fs::write(home.join(file), script).expect("write rc");
		let external = home.join("bin/git-ext");
		fs::write(&external, "#!/bin/sh\n").expect("write git-ext");
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			fs::set_permissions(&external, fs::Permissions::from_mode(0o755)).expect("chmod");
		}
		let output = run_shell(shell, &[], &home, &home, &integration, input, "enabled");
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
		// Only before the output mark: the prompt hooks are not under test.
		let fired = "ERR_FIRED\r\n\x1b]133;C;";
		assert!(!output.contains(fired), "{shell} fired the ERR trap: {output:?}");
		Some(output)
	}

	#[test]
	fn git_aliases_are_reported_expanded_and_hinted() {
		// `git st` runs `git status`, which only git knows. The builtin `log`
		// cannot be aliased, git runs a `git-ext` on PATH rather than the alias
		// `ext`, `!` aliases are shell commands, and lines with lists are left
		// alone. A name with no alias (`nope`) must not fire the user's ERR trap.
		let aliases = "\tst = status\n\ts = st\n\tdw = diff -w --color\n\tlog = status\n\text = log \
		               --oneline\n\tsh = !echo\n";
		let input = "git st\ngit s -sb\ngit dw\ng st\ngit log\ngit ext\ngit sh\ngit st; true\ngit \
		             nope\nexit\n";
		for shell in ["/bin/zsh", "/bin/bash"] {
			let Some(output) = run_git_aliases(shell, "git-alias", aliases, "", "", input) else {
				continue;
			};
			for mark in [
				r"cmdline=git\ st;cmdline_expanded=git\ status",
				r"cmdline=git\ s\ -sb;cmdline_expanded=git\ status\ -sb",
				r"cmdline=git\ dw;cmdline_expanded=git\ diff\ -w\ --color",
				r"cmdline=g\ st;cmdline_expanded=git\ status",
				r"cmdline=git\ log",
				r"cmdline=git\ ext",
				r"cmdline=git\ sh",
				r"cmdline=git\ st\;\ true",
				r"cmdline=git\ nope",
			] {
				let mark = format!("\x1b]133;C;{mark}\x07");
				assert!(output.contains(&mark), "{shell} did not report {mark:?}:\n{output:?}");
			}
			// `dw` and `log` run `diff` and `log`, which page.
			assert_eq!(output.matches("PAGER=[cat]").count(), 2, "{shell}: {output:?}");
		}
	}

	/// The pager each git command in [`run_git_aliases`]'s `output` was given,
	/// in order.
	fn alias_pagers(output: &str) -> Vec<&str> {
		output
			.split("PAGER=[")
			.skip(1)
			.filter_map(|rest| rest.split_once(']'))
			.map(|(pager, _)| pager)
			.collect()
	}

	#[test]
	fn git_aliases_keep_their_pager_unless_a_lens_shows_their_output() {
		// The lenses read neither custom formats, nor changes beside `--graph`
		// lanes, nor word diffs, nor what the shell has yet to expand.
		let aliases = concat!(
			"\tlg = log --graph --oneline --all\n",
			"\tlast = log -5 --stat --author='A B'\n",
			"\tbr = branch -vv\n",
			"\tsl = stash list\n",
			"\tfmt = log --graph --format=format:%h\n",
			"\tgs = log --graph --stat\n",
			"\twd = diff --word-diff\n",
			"\tsc = shortlog -sn\n",
		);
		let input = "git lg\ngit last\ngit br\ngit sl\ngit sc\ngit fmt\ngit gs\ngit wd\ngit lg \
		             --stat\ngit lg --pretty=%h\ngit lg $opts\nexit\n";
		for shell in ["/bin/zsh", "/bin/bash"] {
			let Some(output) = run_git_aliases(shell, "git-pager", aliases, "", "", input) else {
				continue;
			};
			let expected = [&["cat"; 5][..], &["unset"; 6][..]].concat();
			assert_eq!(alias_pagers(&output), expected, "{shell}: {output:?}");
		}
	}

	#[test]
	fn git_aliases_keep_their_pager_when_settings_change_what_a_lens_reads() {
		// `format.pretty` reformats a plain log and `column.ui` the branches, an
		// external diff tool prints its own, and `git.stash` is a lens turned
		// off; `--oneline` overrides `format.pretty`.
		let aliases = "\tl = log\n\tlo = log --oneline\n\tbr = branch\n\tdw = diff -w\n\tdi = diff \
		               --no-ext-diff\n\tsl = stash list\n";
		let config =
			"[format]\n\tpretty = %h %s\n[column]\n\tui = auto\n[diff]\n\texternal = difft\n";
		let input = "git l\ngit lo\ngit br\ngit dw\ngit di\ngit sl\nexit\n";
		let rc = "TERN_LENSES_OFF='git.blame git.stash'\n";
		for shell in ["/bin/zsh", "/bin/bash"] {
			let Some(output) = run_git_aliases(shell, "git-config", aliases, config, rc, input) else {
				continue;
			};
			let expected = ["unset", "cat", "unset", "unset", "cat", "unset"];
			assert_eq!(alias_pagers(&output), expected, "{shell}: {output:?}");
		}
	}

	#[test]
	fn git_keeps_its_pager_when_asked_for_one() {
		// `git -p log` / `git --paginate diff` ask for the pager, so no
		// `GIT_PAGER=cat` hint overrides it; `git log -p` (patches) still
		// gets one.
		for (shell, rc) in [("/bin/zsh", ".zshrc"), ("/bin/bash", ".bashrc")] {
			if !Path::new(shell).exists() {
				continue;
			}
			let name = &shell[5..];
			let integration = scratch(&format!("{name}-paginate"));
			install(&integration).expect("install");
			let home = scratch(&format!("{name}-paginate-home"));
			fs::create_dir_all(&home).expect("create home");
			let script = "TERN_LENSES=1\ngit() { echo \"PAGER=[${GIT_PAGER-unset}]\"; }\n";
			fs::write(home.join(rc), script).expect("write rc");
			let input = "git log\ngit -p log\ngit --paginate diff\ngit log -p\nexit\n";
			let output = run_shell(shell, &[], &home, &home, &integration, input, "enabled");
			assert_eq!(output.matches("PAGER=[cat]").count(), 2, "{shell}: {output:?}");
			assert_eq!(output.matches("PAGER=[unset]").count(), 2, "{shell}: {output:?}");
			let _ = fs::remove_dir_all(&home);
			let _ = fs::remove_dir_all(&integration);
		}
	}

	#[test]
	fn zsh_hints_a_bare_prefix_command_quietly() {
		// `sudo -v` or `git -C` leave no words after the prefix and its
		// options: working out their hints must not print a `shift` error.
		if !Path::new("/bin/zsh").exists() {
			return;
		}
		let integration = scratch("zsh-bare-prefix");
		install(&integration).expect("install");
		let home = scratch("zsh-bare-prefix-home");
		fs::create_dir_all(&home).expect("create home");
		let script = "TERN_LENSES=1\nsudo() { echo SUDO_RAN; }\ngit() { echo GIT_RAN; }\n";
		fs::write(home.join(".zshrc"), script).expect("write .zshrc");
		let input = "sudo -v\ngit -C\nexit\n";
		let output = run_shell("/bin/zsh", &[], &home, &home, &integration, input, "enabled");
		assert!(!output.contains("shift count"), "{output:?}");
		assert!(output.contains("SUDO_RAN") && output.contains("GIT_RAN"), "{output:?}");
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	fn git_diff_keeps_its_pager_for_an_external_diff_tool() {
		// difftastic (`GIT_EXTERNAL_DIFF=difft`) prints what no lens reads, so
		// `git diff` pages as it would anywhere else; `--no-ext-diff` and other
		// subcommands still get the hint.
		for (shell, rc) in [("/bin/zsh", ".zshrc"), ("/bin/bash", ".bashrc")] {
			if !Path::new(shell).exists() {
				continue;
			}
			let name = &shell[5..];
			let integration = scratch(&format!("{name}-ext-diff"));
			install(&integration).expect("install");
			let home = scratch(&format!("{name}-ext-diff-home"));
			fs::create_dir_all(&home).expect("create home");
			let script = concat!(
				"TERN_LENSES=1\n",
				"export GIT_EXTERNAL_DIFF=difft\n",
				"git() { echo \"PAGER=[${GIT_PAGER-unset}]\"; }\n",
			);
			fs::write(home.join(rc), script).expect("write rc");
			let input = "git diff\ngit diff --no-ext-diff\ngit log\nexit\n";
			let output = run_shell(shell, &[], &home, &home, &integration, input, "enabled");
			assert_eq!(output.matches("PAGER=[cat]").count(), 2, "{shell}: {output:?}");
			assert_eq!(output.matches("PAGER=[unset]").count(), 1, "{shell}: {output:?}");
			let _ = fs::remove_dir_all(&home);
			let _ = fs::remove_dir_all(&integration);
		}
	}

	/// The pager or progress variable each command of `cmds` was given (`unset`
	/// for none), in order, in every shell installed here, with the lenses
	/// `off`. `stubs` are the programs `cmds` run with the variable each one
	/// prints.
	fn run_hinted(
		name: &str,
		off: &str,
		stubs: &[(&str, &str)],
		cmds: &[&str],
	) -> Vec<(&'static str, Vec<String>)> {
		let integration = scratch(name);
		install(&integration).expect("install");
		let home = scratch(&format!("{name}-home"));
		let write = |file: &str, vars: &str, stub: &dyn Fn(&str, &str) -> String| {
			let script: String = stubs.iter().map(|&(prog, var)| stub(prog, var)).collect();
			let path = home.join(file);
			fs::create_dir_all(path.parent().expect("parent")).expect("create home");
			fs::write(path, format!("{vars}\n{script}")).expect("write rc");
		};
		let input = format!("{}\nexit\n", cmds.join("\n"));
		let lines = [cmds, &["exit"]].concat();
		let mut runs = Vec::new();
		for (shell, rc) in [("/bin/zsh", ".zshrc"), ("/bin/bash", ".bashrc")] {
			if !Path::new(shell).exists() {
				continue;
			}
			write(rc, &format!("TERN_LENSES=1 TERN_LENSES_OFF='{off}'"), &|prog, var| {
				format!("{prog}() {{ echo \"HINT=[${{{var}-unset}}]\"; }}\n")
			});
			runs.push((shell, run_shell(shell, &[], &home, &home, &integration, &input, "enabled")));
		}
		if let Some(fish) = which_fish() {
			// fish 4's prompt runs `jj` for its VCS part; keep it off the stub.
			let vars = format!(
				"set -gx TERN_LENSES 1\nset -gx TERN_LENSES_OFF '{off}'\nfunction fish_vcs_prompt; end"
			);
			write(".config/fish/config.fish", &vars, &|prog, var| {
				format!(
					"function {prog}; if set -q {var}; echo \"HINT=[${var}]\"; else; echo \
					 \"HINT=[unset]\"; end; end\n"
				)
			});
			runs.push(("fish", run_shell(&fish, &[], &home, &home, &integration, &input, "enabled")));
		}
		if let Some(nu) = which("nu") {
			let vars = format!(
				"$env.config.show_banner = false\n$env.TERN_LENSES = \"1\"\n$env.TERN_LENSES_OFF = \
				 \"{off}\""
			);
			for config in [".config/nushell", "Library/Application Support/nushell"] {
				write(&format!("{config}/config.nu"), &vars, &|prog, var| {
					format!(
						"def --wrapped {prog} [...args] {{ print $\"HINT=[($env.{var}? | default \
						 'unset')]\" }}\n"
					)
				});
				fs::write(home.join(config).join("env.nu"), "").expect("write env.nu");
			}
			let ready = "\x1b[?2004h";
			runs
				.push(("nu", run_prompted_at(&nu, &["-l"], &home, &home, &integration, &lines, ready)));
		}
		if let Some(pwsh) = which("pwsh") {
			let vars = format!("$env:TERN_LENSES = '1'\n$env:TERN_LENSES_OFF = '{off}'");
			write(".config/powershell/Microsoft.PowerShell_profile.ps1", &vars, &|prog, var| {
				format!(
					"function {prog} {{ Write-Output (\"HINT=[\" + $(if ($env:{var}) {{ $env:{var} }} \
					 else {{ 'unset' }}) + \"]\") }}\n"
				)
			});
			runs.push(("pwsh", run_prompted(&pwsh, &["-NoLogo"], &home, &home, &integration, &lines)));
		}
		if let Some(xonsh) = which("xonsh") {
			let vars = format!("$TERN_LENSES = '1'\n$TERN_LENSES_OFF = '{off}'");
			write(".xonshrc", &vars, &|prog, var| {
				format!(
					"aliases['{prog}'] = lambda args: print(f\"HINT=[{{__xonsh__.env.get('{var}', \
					 'unset')}}]\")\n"
				)
			});
			runs.push(("xonsh", run_prompted(&xonsh, &["-l"], &home, &home, &integration, &lines)));
		}
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
		runs
			.into_iter()
			.map(|(shell, output)| {
				assert!(!output.contains("shift count"), "{shell}: {output:?}");
				let hints = output
					.split("HINT=[")
					.skip(1)
					.filter_map(|rest| rest.split_once(']'))
					.map(|(hint, _)| hint.to_owned())
					.collect();
				(shell, hints)
			})
			.collect()
	}

	#[test]
	fn jj_hints_pager_only_for_lensed_subcommands() {
		// `jj st`/`status`, `jj log`, and `jj diff` get `JJ_PAGER=cat` so user
		// `ui.pager` tools (`delta`, `less`) do not abort lens capture; other
		// subcommands and incomplete global flags keep their pager.
		let cmds = [
			"jj log",
			"jj -R /tmp/repo log -r ::@",
			"jj log -Tbuiltin_log_oneline",
			"jj st",
			"jj status",
			"jj diff --git",
			"jj show",
			"jj evolog",
			"jj -R",
		];
		let expected = [&["cat"; 6][..], &["unset"; 3][..]].concat();
		for (shell, hints) in run_hinted("jj-pager", "", &[("jj", "JJ_PAGER")], &cmds) {
			assert_eq!(hints, expected, "{shell}");
		}
	}

	#[test]
	fn commands_keep_their_pager_with_their_lens_off() {
		// Each command with the lens that reads it and the hint it gets while
		// that lens is on; no lens reads `gh pr diff`.
		let cases = [
			("git diff --no-ext-diff", "git.diff", "cat"),
			("git log", "git.log", "cat"),
			("git -C . branch", "git.branch", "cat"),
			("git grep x", "search.grep", "cat"),
			("git ls-files", "git.files", "cat"),
			("jj st", "jj.status", "cat"),
			("jj log", "jj.log", "cat"),
			("gh pr list", "gh.list", "cat"),
			("gh pr view 1", "gh.view", "cat"),
			("gh pr diff", "", "cat"),
			("man ls", "docs.man", "cat"),
			("journalctl", "docs.systemd", "cat"),
			("bat a.txt", "view.file", "never"),
			("psql -l", "view.sql", "cat"),
			("ls", "files.ls", "1"),
			("docker build .", "docker.build", "plain"),
		];
		let stubs = [
			("git", "GIT_PAGER"),
			("jj", "JJ_PAGER"),
			("gh", "GH_PAGER"),
			("man", "MANPAGER"),
			("journalctl", "SYSTEMD_PAGER"),
			("bat", "BAT_PAGING"),
			("psql", "PSQL_PAGER"),
			("ls", "CLICOLOR"),
			("docker", "BUILDKIT_PROGRESS"),
		];
		let cmds = cases.map(|(cmd, ..)| cmd);
		// Every lens on; one of each pair of siblings off; the others off.
		for off in [
			"",
			"git.diff git.branch git.files jj.status gh.list docs.man view.file files.ls",
			"git.log search.grep jj.log gh.view docs.systemd view.sql docker.build",
		] {
			let expected = cases.map(|(_, lens, hint)| {
				if off.split_whitespace().any(|id| id == lens) {
					"unset"
				} else {
					hint
				}
			});
			for (shell, hints) in run_hinted("lens-off", off, &stubs, &cmds) {
				assert_eq!(hints, expected, "{shell} with {off:?} off");
			}
		}
	}

	#[test]
	fn bash_reports_no_expansion_with_its_aliases_off() {
		// With `expand_aliases` off, `gst` runs no alias even though one is
		// defined, and the terminal must not be told it does.
		if !Path::new("/bin/bash").exists() {
			return;
		}
		let integration = scratch("bash-aliases-off");
		install(&integration).expect("install");
		let home = alias_home("bash-aliases-off-home", ".bashrc");
		let mut rc = fs::read_to_string(home.join(".bashrc")).expect("read rc");
		rc.push_str("shopt -u expand_aliases\n");
		fs::write(home.join(".bashrc"), rc).expect("write rc");
		let output =
			run_shell("/bin/bash", &[], &home, &home, &integration, "gst\nexit\n", "enabled");
		assert!(output.contains("\x1b]133;C;cmdline=gst\x07"), "{output:?}");
		assert!(!output.contains("cmdline_expanded"), "{output:?}");
		assert!(!output.contains("GST_RAN"), "the alias ran:\n{output:?}");
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	fn fish_reports_its_prompts_and_commands() {
		let Some(fish) = which_fish() else {
			return;
		};
		let integration = scratch("fish-run");
		install(&integration).expect("install");
		let home = scratch("fish-run-home");
		fs::create_dir_all(home.join(".config/fish")).expect("create");
		fs::write(home.join(".config/fish/config.fish"), "echo MARKER_FROM_RC\n").expect("write");
		let cwd = scratch("fish-run-cwd with space");
		fs::create_dir_all(&cwd).expect("create cwd");
		let output =
			run_shell(&fish, &[], &home, &cwd, &integration, "echo hi; false\nexit\n", "enabled");
		assert_marks(
			"fish",
			&output,
			&cwd,
			"MARKER_FROM_RC",
			"\x1b]133;C;cmdline_url=echo%20hi%3B%20false\x07",
		);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&cwd);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	fn xonsh_reports_its_prompts_and_commands() {
		let Some(xonsh) = which("xonsh") else {
			return;
		};
		let integration = scratch("xonsh-run");
		install(&integration).expect("install");
		let home = scratch("xonsh-run-home");
		fs::create_dir_all(&home).expect("create home");
		let rc = "print('MARKER_FROM_RC')\naliases['gst'] = 'echo GST_RAN'\n$PROMPT = 'OK> '\n";
		fs::write(home.join(".xonshrc"), rc).expect("write .xonshrc");
		let cwd = scratch("xonsh-run-cwd with space");
		fs::create_dir_all(&cwd).expect("create cwd");
		let lines = ["echo hi; false", "gst", "exit"];
		let output = run_prompted(&xonsh, &["-l"], &home, &cwd, &integration, &lines);
		let reported_cwd = osc7(&cwd);
		for (mark, what) in [
			("MARKER_FROM_RC", "read the user's .xonshrc"),
			("\x1b]133;A\x07", "reported the start of the prompt"),
			("OK>", "drew the user's prompt"),
			("\x1b]133;B\x07", "reported the end of the prompt"),
			("\x1b]133;C;cmdline_url=echo%20hi%3B%20false\x07", "reported the command line"),
			("\x1b]133;D;1\x07", "reported a command that failed"),
			("\x1b]133;C;cmdline='gst';cmdline_expanded='echo GST_RAN'\x07", "expanded an alias"),
			("GST_RAN", "ran the user's alias"),
			("\x1b[5 q", "used the bar cursor"),
			(reported_cwd.as_str(), "reported its directory"),
		] {
			assert!(output.contains(mark), "xonsh never {what}:\n{output:?}");
		}
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&cwd);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	fn nu_reports_its_prompts_and_commands() {
		let Some(nu) = which("nu") else {
			return;
		};
		let integration = scratch("nu-run");
		install(&integration).expect("install");
		let home = scratch("nu-run-home");
		// nu reads `$XDG_CONFIG_HOME/nushell`, else the platform's directory.
		for config in [".config/nushell", "Library/Application Support/nushell"] {
			let config = home.join(config);
			fs::create_dir_all(&config).expect("create");
			fs::write(config.join("env.nu"), "").expect("write env.nu");
			fs::write(
				config.join("config.nu"),
				concat!(
					"$env.config.show_banner = false\n",
					"print MARKER_FROM_RC\n",
					"$env.PROMPT_COMMAND = {|| ",
					"if $env.LAST_EXIT_CODE == 0 { 'OK' } else { 'FAILED' } }\n",
					"$env.PROMPT_INDICATOR = '> '\n",
				),
			)
			.expect("write config.nu");
		}
		let cwd = scratch("nu-run-cwd with space");
		fs::create_dir_all(&cwd).expect("create cwd");
		let lines = ["echo hi; ^false", "", "exit"];
		let output = run_prompted_at(&nu, &["-l"], &home, &cwd, &integration, &lines, "\x1b[?2004h");
		let reported_cwd = osc7(&cwd);
		for (mark, what) in [
			("MARKER_FROM_RC", "read the user's config.nu"),
			("\x1b]133;A\x1b\\OK", "reported the start of the user's prompt"),
			("> \x1b]133;B\x1b\\", "reported the end of the prompt, after its indicator"),
			("\x1b]133;C;cmdline_url=echo%20hi%3B%20%5Efalse\x07", "reported the command line"),
			("\x1b]133;D;1\x07", "reported a command that failed"),
			("\x1b]133;A\x1b\\FAILED", "let the user's prompt see how the command ended"),
			("\x1b]2;", "set the title"),
			("\x1b[5 q", "used the bar cursor"),
			(reported_cwd.as_str(), "reported its directory"),
		] {
			assert!(output.contains(mark), "nu never {what}:\n{output:?}");
		}
		// nu's own marks are off: its command mark has no command line.
		assert!(!output.contains("\x1b]133;C\x1b\\"), "{output:?}");
		// An empty line ran nothing, so nothing ended (and `exit` never does).
		assert_eq!(output.matches("\x1b]133;D").count(), 1, "{output:?}");
		// nu's cursor key reset would end a command's native view: it comes once
		// the command has finished, before the next prompt.
		let (_, ran) = output.split_once("\x1b]133;C;").expect("a command");
		let (ran, after) = ran.split_once("\x1b]133;D;").expect("its end");
		let (after, _) = after.split_once("\x1b]133;A").expect("the next prompt");
		assert!(!ran.contains("\x1b[?1l"), "reset cursor keys in a command:\n{output:?}");
		assert!(after.contains("\x1b[?1l"), "never reset cursor keys:\n{output:?}");
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&cwd);
		let _ = fs::remove_dir_all(&integration);
	}

	#[cfg(unix)]
	#[test]
	fn nu_reports_external_commands_without_the_caret() {
		// `^git` runs the program git: the lenses and the pager hints know it
		// by its name.
		use std::os::unix::fs::PermissionsExt;
		let Some(nu) = which("nu") else {
			return;
		};
		let integration = scratch("nu-external");
		install(&integration).expect("install");
		let home = scratch("nu-external-home");
		let git = home.join("bin/git");
		fs::create_dir_all(home.join("bin")).expect("create bin");
		fs::write(&git, "#!/bin/sh\necho \"PAGER=[${GIT_PAGER-unset}]\"\n").expect("write git");
		fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).expect("chmod");
		let rc = format!(
			"$env.config.show_banner = false\n$env.TERN_LENSES = '1'\n$env.PATH = ($env.PATH | \
			 prepend '{}')\n",
			home.join("bin").display()
		);
		for config in [".config/nushell", "Library/Application Support/nushell"] {
			let config = home.join(config);
			fs::create_dir_all(&config).expect("create");
			fs::write(config.join("env.nu"), "").expect("write env.nu");
			fs::write(config.join("config.nu"), &rc).expect("write config.nu");
		}
		let lines = [
			"^git log",
			"A=1 ^\"git\" show",
			r#"A="β\" ^y" ^git log"#,
			"^git '-C' '/some dir' 'log'",
			"echo ^git",
			"A=1 echo (^git log)",
			"^git log | lines",
			"$env.TERN_LENSES_OFF = 'git.log'",
			"^git log",
			"exit",
		];
		let output = run_prompted_at(&nu, &["-l"], &home, &home, &integration, &lines, "\x1b[?2004h");
		for mark in [
			"cmdline='^git log';cmdline_expanded='git log'",
			r#"cmdline='A=1 ^"git" show';cmdline_expanded='A=1 "git" show'"#,
			r#"cmdline='A="β\" ^y" ^git log';cmdline_expanded='A="β\" ^y" git log'"#,
			"cmdline_url=echo%20%5Egit",
			"cmdline_url=A%3D1%20echo%20%28%5Egit%20log%29",
		] {
			let mark = format!("\x1b]133;C;{mark}\x07");
			assert!(output.contains(&mark), "nu did not report {mark:?}:\n{output:?}");
		}
		assert_eq!(
			alias_pagers(&output),
			["cat", "cat", "cat", "cat", "unset", "unset", "unset"],
			"{output:?}"
		);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&integration);
	}

	#[cfg(windows)]
	#[test]
	fn powershell_keeps_the_saved_title_until_the_resumed_program_sets_one() {
		let dir = scratch("powershell-resume");
		install(&dir).expect("install");
		let file = dir.join("resume.args");
		fs::write(&file, "cmd.exe\n/d\n/c\necho\nresumed\n").expect("resume file");
		let output = std::process::Command::new("powershell.exe")
			.args(["-NoProfile", "-NonInteractive", "-Command", POWERSHELL_COMMAND])
			.env(POWERSHELL_SCRIPT, dir.join("powershell/kitty-integration.ps1"))
			.env(crate::resume::RESUME_FILE_ENV, &file)
			.env(FLAGS, "enabled")
			.output()
			.expect("run PowerShell");
		let _ = fs::remove_dir_all(&dir);
		let stdout = String::from_utf8_lossy(&output.stdout);
		let (running, finished) = stdout
			.split_once("\x1b]133;D;0\x07")
			.expect("command succeeded");
		assert!(running.contains("resumed\r\n"), "{stdout:?}");
		let mut screen = crate::Screen::new(80, 24);
		screen.feed(b"\x1b]2;Design notes\x07");
		screen.feed(running.as_bytes());
		assert!(screen.command_running());
		assert_eq!(screen.command_line(), Some("cmd.exe /d /c echo resumed"));
		assert_eq!(screen.title(), "Design notes");
		screen.feed(b"\x1b]133;D;0\x07");
		screen.feed(finished.as_bytes());
		assert!(!screen.command_running());
		assert_ne!(screen.title(), "Design notes", "back to the prompt directory");
	}

	#[test]
	fn powershell_reports_its_prompts_and_commands() {
		let Some(pwsh) = which("pwsh") else {
			return;
		};
		let integration = scratch("pwsh-run");
		install(&integration).expect("install");
		let home = scratch("pwsh-run-home");
		let profile = home.join(".config/powershell");
		fs::create_dir_all(&profile).expect("create");
		fs::write(
			profile.join("Microsoft.PowerShell_profile.ps1"),
			concat!(
				"Write-Output MARKER_FROM_RC\n",
				"function prompt { if ($?) { 'OK> ' } else { 'FAILED> ' } }\n",
			),
		)
		.expect("write");
		let cwd = scratch("pwsh-run-cwd with space");
		fs::create_dir_all(&cwd).expect("create cwd");
		let lines = ["echo hi; false", "", "exit"];
		let output = run_prompted(&pwsh, &["-NoLogo"], &home, &cwd, &integration, &lines);
		assert_marks(
			"pwsh",
			&output,
			&cwd,
			"MARKER_FROM_RC",
			"\x1b]133;C;cmdline_url=echo%20hi%3B%20false\x07",
		);
		// PSReadLine draws no prompt again on a resize: the terminal reflows it.
		assert!(output.contains("\x1b]133;A;redraw=0\x07"), "{output:?}");
		// The user's prompt still sees how the command ended.
		assert!(output.contains("FAILED> \x1b]133;B\x07"), "{output:?}");
		// An empty line ran nothing, so nothing ended.
		assert_eq!(output.matches("\x1b]133;D;").count(), 1, "{output:?}");
		assert!(!output.contains("\x1b]133;D;0"), "the first prompt ended no command");
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&cwd);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	#[cfg(unix)]
	fn powershell_keeps_a_strict_profile_and_its_own_marks() {
		let Some(pwsh) = which("pwsh") else {
			return;
		};
		let integration = scratch("pwsh-strict");
		install(&integration).expect("install");
		let home = scratch("pwsh-strict-home");
		let profile = home.join(".config/powershell");
		fs::create_dir_all(&profile).expect("create");
		// `z` stands for what profiles set up (zoxide's `z`, a prompt theme).
		fs::write(
			profile.join("Microsoft.PowerShell_profile.ps1"),
			concat!(
				"Set-StrictMode -Version Latest\n",
				"$ErrorActionPreference = 'Stop'\n",
				"function z { 'FROM_' + 'PROFILE' }\n",
			),
		)
		.expect("write");
		let cwd = scratch("pwsh-strict-cwd");
		let sub = cwd.join("sub");
		fs::create_dir_all(&sub).expect("create cwd");
		let lines = ["z; cd sub", "exit"];
		let output = run_prompted(&pwsh, &["-NoLogo"], &home, &cwd, &integration, &lines);
		assert!(output.contains("FROM_PROFILE"), "the profile's function is gone:\n{output:?}");
		assert!(output.contains(&osc7(&sub)), "the cd was not reported:\n{output:?}");
		assert!(output.contains("\x1b]133;D;0\x07"), "the command did not end:\n{output:?}");
		for error in ["InvalidOperation", "PropertyNotFound", "cannot be retrieved"] {
			assert!(!output.contains(error), "strict mode broke the integration:\n{output:?}");
		}
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&cwd);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	fn every_shell_reports_a_cd_before_the_command_after_it() {
		// `cd dir && program` reaches no prompt until the program is done, so
		// the directory has to be reported when the `cd` happens. The command
		// prints `CD_DONE` without the typed line containing it.
		let integration = scratch("cd-run");
		install(&integration).expect("install");
		let home = home("cd-run-home", ".bashrc");
		let cwd = scratch("cd-run-cwd");
		let sub = cwd.join("sub dir");
		fs::create_dir_all(&sub).expect("create cwd");
		let line = "cd 'sub dir' && printf 'CD_%s\\n' DONE\nexit\n";
		let mut runs = Vec::new();
		if Path::new("/bin/zsh").exists() {
			runs.push(("zsh", run_shell("/bin/zsh", &[], &home, &cwd, &integration, line, "enabled")));
		}
		if Path::new("/bin/bash").exists() {
			runs.push((
				"bash",
				run_shell("/bin/bash", &[], &home, &cwd, &integration, line, "enabled"),
			));
		}
		if let Some(fish) = which_fish() {
			fs::create_dir_all(home.join(".config/fish")).expect("create");
			runs.push(("fish", run_shell(&fish, &[], &home, &cwd, &integration, line, "enabled")));
		}
		if let Some(pwsh) = which("pwsh") {
			let lines = ["cd 'sub dir'; Write-Output ('CD_' + 'DONE')", "exit"];
			let output = run_prompted(&pwsh, &["-NoLogo"], &home, &cwd, &integration, &lines);
			runs.push(("pwsh", output));
		}
		if let Some(xonsh) = which("xonsh") {
			let lines = ["cd 'sub dir' && printf 'CD_%s\\n' DONE", "exit"];
			let output = run_prompted(&xonsh, &["-l"], &home, &cwd, &integration, &lines);
			runs.push(("xonsh", output));
		}
		let expected = osc7(&sub);
		for (shell, output) in runs {
			let done = output
				.find("CD_DONE")
				.unwrap_or_else(|| panic!("{shell} ran nothing:\n{output:?}"));
			let reported = output.find(&expected);
			assert!(
				reported.is_some_and(|at| at < done),
				"{shell} did not report {expected:?} before the command ran:\n{output:?}"
			);
		}
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&cwd);
		let _ = fs::remove_dir_all(&integration);
	}

	#[test]
	fn the_scripts_honor_the_feature_flags() {
		for (shell, rc) in [("/bin/zsh", ".zshrc"), ("/bin/bash", ".bashrc")] {
			if !Path::new(shell).exists() {
				continue;
			}
			let integration = scratch("flags-run");
			install(&integration).expect("install");
			let home = home("flags-run-home", rc);
			let cwd = scratch("flags-run-cwd");
			fs::create_dir_all(&cwd).expect("create cwd");
			let run = |flags: &str| {
				run_shell(shell, &[], &home, &cwd, &integration, "echo hi\nexit\n", flags)
			};

			let all = run("enabled");
			for sequence in ["\x1b]133;A\x07", "\x1b]133;C;", "\x1b]2;", "\x1b]7;", "\x1b[5 q"] {
				assert!(all.contains(sequence), "{shell} left out {sequence:?}:\n{all:?}");
			}
			let nothing = run("enabled no-prompt-mark no-cwd no-title no-cursor");
			for sequence in ["\x1b]133;", "\x1b]2;", "\x1b[5 q", "\x1b[2 q"] {
				assert!(
					!nothing.contains(sequence),
					"{shell} wrote {sequence:?} with every feature off:\n{nothing:?}"
				);
			}
			let no_marks = run("enabled no-prompt-mark");
			assert!(!no_marks.contains("\x1b]133;"), "{shell}:\n{no_marks:?}");
			assert!(no_marks.contains("\x1b[5 q"), "{shell} lost the cursor:\n{no_marks:?}");
			let no_cursor = run("enabled no-cursor");
			assert!(!no_cursor.contains("\x1b[5 q"), "{shell}:\n{no_cursor:?}");
			assert!(!no_cursor.contains("\x1b[2 q"), "{shell}:\n{no_cursor:?}");
			assert!(no_cursor.contains("\x1b]133;C;"), "{shell}:\n{no_cursor:?}");
			let no_title = run("enabled no-title");
			assert!(!no_title.contains("\x1b]2;"), "{shell}:\n{no_title:?}");
			assert!(no_title.contains("\x1b]7;"), "{shell}:\n{no_title:?}");
			let no_cwd = run("enabled no-cwd");
			assert!(!no_cwd.contains("\x1b]7;"), "{shell}:\n{no_cwd:?}");
			assert!(no_cwd.contains("\x1b]2;"), "{shell}:\n{no_cwd:?}");
			let ssh = |flags: &str| {
				run_shell(shell, &[], &home, &cwd, &integration, "type ssh\nexit\n", flags)
			};
			let wrapped = ssh("enabled");
			assert!(wrapped.contains("function"), "{shell} left ssh alone:\n{wrapped:?}");
			let plain = ssh("enabled no-ssh");
			assert!(!plain.contains("function"), "{shell} wrapped ssh:\n{plain:?}");

			let _ = fs::remove_dir_all(&home);
			let _ = fs::remove_dir_all(&cwd);
			let _ = fs::remove_dir_all(&integration);
		}
	}

	#[test]
	fn a_bash_login_shell_is_integrated_through_env() {
		// /bin/bash on macOS is 3.2, which never reads $ENV; only a newer bash
		// can be integrated as a login shell.
		let candidates = ["/opt/homebrew/bin/bash", "/usr/local/bin/bash", "/bin/bash"];
		let Some(bash) = candidates
			.iter()
			.find(|path| Path::new(path).exists() && bash_is_new_enough(path))
			.copied()
		else {
			return;
		};
		let integration = scratch("bash-login-run");
		install(&integration).expect("install");
		let home = home("bash-login-run-home", ".bashrc");
		fs::write(home.join(".bash_profile"), "echo MARKER_FROM_PROFILE\n").expect("write");
		let cwd = scratch("bash-login-run-cwd");
		fs::create_dir_all(&cwd).expect("create cwd");
		let output =
			run_shell(bash, &["-l"], &home, &cwd, &integration, "echo hi; false\nexit\n", "enabled");
		assert_marks(
			bash,
			&output,
			&cwd,
			"MARKER_FROM_PROFILE",
			"\x1b]133;C;cmdline=echo\\ hi\\;\\ false\x07",
		);
		let _ = fs::remove_dir_all(&home);
		let _ = fs::remove_dir_all(&cwd);
		let _ = fs::remove_dir_all(&integration);
	}

	/// Whether `bash` is at least 4.4, the first version that reads `ENV` in
	/// POSIX mode, which is the only hook a login shell has.
	fn bash_is_new_enough(bash: &str) -> bool {
		let Ok(output) = std::process::Command::new(bash).arg("--version").output() else {
			return false;
		};
		let text = String::from_utf8_lossy(&output.stdout);
		let Some(version) = text.split("version ").nth(1) else {
			return false;
		};
		let mut digits = version.split(|c: char| !c.is_ascii_digit());
		let (Some(major), Some(minor)) = (digits.next(), digits.next()) else {
			return false;
		};
		let (Ok(major), Ok(minor)) = (major.parse::<u32>(), minor.parse::<u32>()) else {
			return false;
		};
		major > 4 || (major == 4 && minor >= 4)
	}

	/// Runs a plain `wsl.exe` spawn as WSL would after [`inject`]: [`WSL_START`]
	/// through `/bin/sh -c` on a pseudoterminal, in `cwd`, with the variables
	/// `WSLENV` hands over (a path here needs no translating) and the
	/// distribution's name (`Tern-Test`). A stand-in `getent`, first on
	/// `PATH`, names `shell` as the user's login shell. Types `input` and
	/// returns everything written.
	#[cfg(unix)]
	fn run_in_wsl(shell: &str, home: &Path, cwd: &Path, integration: &Path, input: &str) -> String {
		use std::os::unix::fs::PermissionsExt as _;

		use crate::pty::spawn;

		let name = shell.rsplit('/').next().unwrap_or(shell);
		let bin = scratch(&format!("wsl-bin-{name}"));
		fs::create_dir_all(&bin).expect("create bin");
		let getent = bin.join("getent");
		let entry = format!("#!/bin/sh\necho me:x:1:1::/home/me:{shell}\n");
		fs::write(&getent, entry).expect("write getent");
		fs::set_permissions(&getent, fs::Permissions::from_mode(0o755)).expect("chmod");

		let mut args = Vec::new();
		let mut env = base_env(home);
		env.set(FLAGS, "enabled");
		assert!(inject("wsl.exe", &mut args, &mut env, integration), "wsl.exe is integrated");
		assert_eq!(args[..2], ["--exec", "/bin/sh"]);
		let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
		let mut linux: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![
			("PATH".into(), path.into()),
			("HOME".into(), home.as_os_str().to_owned()),
			("TERM".into(), "xterm-256color".into()),
			("WSL_DISTRO_NAME".into(), "Tern-Test".into()),
		];
		for key in [FLAGS, WSL_DIR] {
			if let Some(value) = env.text(key) {
				linux.push((key.into(), value.into()));
			}
		}
		let command = crate::pty::Spawn {
			program: "/bin/sh",
			args: &args[2..],
			cwd,
			env: &linux,
			cols: 120,
			rows: 40,
		};
		let started = spawn::start(&command).expect("spawn /bin/sh");
		let mut reader = started.master.try_clone().expect("reader");
		let mut child = Shell(started.pid);
		let mut writer = Eof(started.master);
		writer.write_all(input.as_bytes()).expect("write input");
		drop(writer);

		let (send, receive) = flume::unbounded();
		Builder::new("shell-test-read", Qos::User)
			.spawn(move || {
				let mut out = Vec::new();
				let _ = reader.read_to_end(&mut out);
				let _ = send.send(out);
			})
			.expect("start the reader");
		let Ok(out) = receive.recv_timeout(Duration::from_secs(30)) else {
			let _ = child.kill();
			panic!("{shell} in WSL did not exit");
		};
		let _ = child.wait();
		let _ = fs::remove_dir_all(&bin);
		String::from_utf8_lossy(&out).into_owned()
	}

	/// The path to a fish, if one is installed.
	fn which_fish() -> Option<String> {
		for candidate in ["/usr/bin/fish", "/usr/local/bin/fish", "/opt/homebrew/bin/fish"] {
			if Path::new(candidate).exists() {
				return Some(candidate.to_owned());
			}
		}
		which("fish")
	}

	/// The path to `name` on `PATH`, if it is there.
	fn which(name: &str) -> Option<String> {
		let path = std::env::var_os("PATH")?;
		stencil_os::path::which(name, &path, None).map(|p| p.display().to_string())
	}

	/// A stand-in for ssh, first on `PATH` for [`SshRig`]. `-G` answers for a
	/// host `me@box:22` with the `requesttty` ssh makes of `-t`, `-tt` and
	/// `-T`. Anything else is a connection, logged to `$FAKE_LOG` with the
	/// TERM it got; one that is to be shared (`-M`) leaves its socket and runs
	/// its command as the host's login shell would, in `$FAKE_HOME`, unless
	/// `$FAKE_DOWN` has it fail the way an unreachable host does, or
	/// `$FAKE_DROP` the way a connection lost before the command does.
	#[cfg(unix)]
	const FAKE_SSH: &str = r#"#!/bin/sh
if [ "$1" = -G ]; then
	tty=auto
	for a in "$@"; do
		case $a in
			-t) if [ $tty = true ]; then tty=force; else tty=true; fi ;;
			-tt) tty=force ;;
			-T) tty=false ;;
		esac
	done
	printf 'user me\nhostname box\nport 22\nrequesttty %s\nsessiontype default\n' "$tty"
	exit 0
fi
printf 'TERM=%s %s\n' "$TERM" "$*" >> "$FAKE_LOG"
[ -z "$FAKE_DOWN" ] || exit 255
socket= previous= last=
for a in "$@"; do
	[ "$previous" = -S ] && socket=$a
	previous=$a last=$a
done
case " $* " in
	*" -M "*)
		: > "$socket"
		[ -z "$FAKE_DROP" ] || exit 255
		HOME=$FAKE_HOME exec sh -c "$last"
		;;
esac
"#;

	/// What sessions get once the entry is not used: [`FAKE_SSH`] logs the
	/// options ssh.sh adds before the user's.
	#[cfg(unix)]
	const SEND_ENV: &str = "-o SendEnv COLORTERM TERM_PROGRAM TERM_PROGRAM_VERSION";

	/// ssh.sh from installed scripts, run as the shells' `ssh` function runs
	/// it, with [`FAKE_SSH`] for ssh and the compiled entry in TERMINFO.
	#[cfg(unix)]
	struct SshRig {
		root:        PathBuf,
		integration: PathBuf,
		terminfo:    PathBuf,
		/// The host's home directory.
		host:        PathBuf,
		log:         PathBuf,
	}

	#[cfg(unix)]
	impl SshRig {
		fn new(tag: &str) -> Self {
			use std::os::unix::fs::PermissionsExt;

			let root = scratch(tag);
			let rig = Self {
				integration: root.join("integration"),
				terminfo: root.join("terminfo"),
				host: root.join("host"),
				log: root.join("log"),
				root,
			};
			install(&rig.integration).expect("install");
			crate::terminfo::install(&rig.terminfo).expect("terminfo");
			fs::create_dir_all(&rig.host).expect("host");
			let ssh = rig.root.join("bin/ssh");
			write_atomic(&ssh, FAKE_SSH.as_bytes()).expect("fake ssh");
			fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).expect("chmod");
			rig
		}

		/// Runs `ssh args`, stdin not a terminal, `down` as [`FAKE_SSH`] has
		/// it: the exit status, each connection made and what was printed.
		fn run(&self, args: &[&str], down: bool) -> (Option<i32>, Vec<String>, String) {
			let mut env = self.pane().to_vec();
			if down {
				env.push(("FAKE_DOWN", "1"));
			}
			self.run_in(&env, args)
		}

		/// TERM and TERMINFO as a pane has them.
		fn pane(&self) -> [(&str, &str); 2] {
			[("TERM", "xterm-kitty"), ("TERMINFO", self.terminfo.to_str().expect("UTF-8 path"))]
		}

		/// [`Self::run`] in the environment `env` instead of a pane's.
		fn run_in(&self, env: &[(&str, &str)], args: &[&str]) -> (Option<i32>, Vec<String>, String) {
			let _ = fs::remove_file(&self.log);
			let path = format!(
				"{}:{}",
				self.root.join("bin").display(),
				std::env::var("PATH").unwrap_or_default()
			);
			let mut command = std::process::Command::new("sh");
			command
				.arg(self.integration.join("ssh/ssh.sh"))
				.args(args)
				.env_clear()
				.env("PATH", path)
				.env("FAKE_LOG", &self.log)
				.env("FAKE_HOME", &self.host)
				.envs(env.iter().copied())
				.stdin(std::process::Stdio::null());
			let out = command.output().expect("run ssh.sh");
			let calls = fs::read_to_string(&self.log).unwrap_or_default();
			(
				out.status.code(),
				calls.lines().map(str::to_owned).collect(),
				String::from_utf8_lossy(&out.stderr).into_owned(),
			)
		}

		/// What ssh.sh recorded for the hosts.
		fn hosts(&self) -> String {
			fs::read_to_string(self.integration.join("ssh/hosts")).unwrap_or_default()
		}
	}

	#[cfg(unix)]
	impl Drop for SshRig {
		fn drop(&mut self) {
			let _ = fs::remove_dir_all(&self.root);
		}
	}

	#[cfg(unix)]
	#[test]
	fn ssh_copies_the_terminfo_entry_to_a_host_once() {
		let rig = SshRig::new("ssh-copy");
		let entry = rig.terminfo.join("x/xterm-kitty");
		let compiled = fs::read(&entry).expect("entry");

		// The entry goes over a connection of its own, with the options from
		// either side of the destination and without the command; the session
		// shares that connection and keeps TERM.
		let (status, calls, _) = rig.run(&["-p", "2222", "box", "-tt", "--", "htop"], false);
		assert_eq!(status, Some(0));
		assert_eq!(calls.len(), 2, "{calls:#?}");
		assert!(calls[0].contains(" -M -S /tmp/ssh-terminfo."), "{}", calls[0]);
		assert!(calls[0].contains(" -p 2222 -tt -T -- box sh -c "), "{}", calls[0]);
		assert!(!calls[0].contains("htop"), "{}", calls[0]);
		assert!(
			calls[1].starts_with("TERM=xterm-kitty -o ControlMaster=no -S /tmp/ssh-terminfo."),
			"{}",
			calls[1]
		);
		assert!(calls[1].ends_with(&format!("{SEND_ENV} -p 2222 box -tt -- htop")), "{}", calls[1]);
		for name in ["x/xterm-kitty", "78/xterm-kitty"] {
			let copied = fs::read(rig.host.join(".terminfo").join(name)).expect(name);
			assert!(copied == compiled, "{name} differs from the entry");
		}

		// The host has it now.
		let (_, calls, _) = rig.run(&["-tt", "box"], false);
		assert_eq!(calls, [format!("TERM=xterm-kitty {SEND_ENV} -tt box")]);

		// A new entry, as a new version of the terminal brings, goes again.
		fs::write(&entry, b"new entry").expect("change the entry");
		let (_, calls, _) = rig.run(&["-tt", "box"], false);
		assert_eq!(calls.len(), 2, "{calls:#?}");
		assert_eq!(fs::read(rig.host.join(".terminfo/x/xterm-kitty")).expect("copied"), b"new entry");
	}

	#[cfg(unix)]
	#[test]
	fn ssh_uses_xterm_256color_on_a_host_that_cannot_take_the_entry() {
		let rig = SshRig::new("ssh-refuse");
		// A file where the directory would go.
		fs::write(rig.host.join(".terminfo"), "").expect("block ~/.terminfo");

		let (status, calls, stderr) = rig.run(&["-tt", "box"], false);
		assert_eq!(status, Some(0));
		assert_eq!(calls.len(), 2, "{calls:#?}");
		assert!(
			calls[1].starts_with("TERM=xterm-256color -o ControlMaster=no -S /tmp/ssh-terminfo."),
			"{}",
			calls[1]
		);
		assert!(stderr.contains("TERM=xterm-256color"), "{stderr}");

		// Not tried again.
		let (_, calls, stderr) = rig.run(&["-tt", "box"], false);
		assert_eq!(calls, [format!("TERM=xterm-256color {SEND_ENV} -tt box")]);
		assert!(stderr.is_empty(), "{stderr}");
	}

	#[cfg(unix)]
	#[test]
	fn ssh_that_loses_the_connection_while_copying_tries_again_next_time() {
		let rig = SshRig::new("ssh-drop");
		let mut env = rig.pane().to_vec();
		env.push(("FAKE_DROP", "1"));

		// Nothing was learned about the host: this session goes without the
		// entry, and no record keeps the next from trying.
		let (_, calls, stderr) = rig.run_in(&env, &["-tt", "box"]);
		assert_eq!(calls.len(), 2, "{calls:#?}");
		assert!(
			calls[1].starts_with("TERM=xterm-256color -o ControlMaster=no -S /tmp/ssh-terminfo."),
			"{}",
			calls[1]
		);
		assert!(stderr.contains("TERM=xterm-256color"), "{stderr}");
		assert_eq!(rig.hosts(), "");

		let (_, calls, _) = rig.run(&["-tt", "box"], false);
		assert_eq!(calls.len(), 2, "{calls:#?}");
		assert!(calls[1].starts_with("TERM=xterm-kitty "), "{}", calls[1]);
	}

	#[cfg(unix)]
	#[test]
	fn ssh_without_the_terminfo_entry_here_uses_xterm_256color() {
		let rig = SshRig::new("ssh-no-entry");
		let empty = rig.root.join("empty");
		fs::create_dir_all(&empty).expect("empty TERMINFO");
		let empty = empty.to_str().expect("UTF-8 path");
		let term = ("TERM", "xterm-kitty");

		// TERMINFO lost on the way to ssh (`sudo`, `env -i`), or the entry
		// gone from it: no host can be given it, so none is sent its name.
		for env in [&[term][..], &[term, ("TERMINFO", empty)]] {
			let (status, calls, stderr) = rig.run_in(env, &["-tt", "box"]);
			assert_eq!(status, Some(0));
			assert_eq!(calls, [format!("TERM=xterm-256color {SEND_ENV} -tt box")]);
			assert!(stderr.contains("TERM=xterm-256color"), "{stderr}");
		}
		assert_eq!(rig.hosts(), "");

		// A session without a pseudoterminal sends no TERM, and another
		// terminal's is the user's to choose.
		let (_, calls, stderr) = rig.run_in(&[term], &["box", "uptime"]);
		assert_eq!(calls, ["TERM=xterm-kitty box uptime"]);
		assert!(stderr.is_empty(), "{stderr}");
		let (_, calls, stderr) = rig.run_in(&[("TERM", "vt100")], &["-tt", "box"]);
		assert_eq!(calls, ["TERM=vt100 -tt box"]);
		assert!(stderr.is_empty(), "{stderr}");
	}

	#[cfg(unix)]
	#[test]
	fn ssh_that_cannot_connect_stops_and_tries_again_next_time() {
		let rig = SshRig::new("ssh-down");
		// ssh said why already; a second connection would only say it again.
		let (status, calls, _) = rig.run(&["-tt", "box"], true);
		assert_eq!(status, Some(255));
		assert_eq!(calls.len(), 1, "{calls:#?}");
		assert_eq!(rig.hosts(), "");

		let (_, calls, _) = rig.run(&["-tt", "box"], false);
		assert_eq!(calls.len(), 2, "{calls:#?}");
		assert!(calls[1].starts_with("TERM=xterm-kitty "), "{}", calls[1]);
	}

	#[cfg(unix)]
	#[test]
	fn ssh_without_a_pseudoterminal_runs_as_asked() {
		let rig = SshRig::new("ssh-plain");
		// TERM goes nowhere without one: a command, no terminal on stdin, -T,
		// or no session at all.
		for args in [&["box", "uptime"][..], &["box"], &["-T", "box"], &["-N", "box"]] {
			let (_, calls, _) = rig.run(args, false);
			assert_eq!(calls, [format!("TERM=xterm-kitty {}", args.join(" "))]);
		}
		assert_eq!(rig.hosts(), "");
	}
}
