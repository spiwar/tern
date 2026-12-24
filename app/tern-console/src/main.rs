//! `tern.com`: Tern's console launcher on Windows. `tern.exe` is a
//! GUI-subsystem program (launching Tern opens no console window), and
//! cmd and PowerShell neither wait for such a program nor hand it their
//! console. This console-subsystem program, installed as `tern.com` beside
//! `tern.exe`, is what a typed `tern` runs (`PATHEXT` lists `.COM` before
//! `.EXE`): it runs the `tern.exe` beside it with the same arguments and
//! this console's standard handles, waits for it and exits with its code,
//! so `tern ls` prints where it was typed and `tern open --wait` blocks.
//! `tern.exe` runs in a job that ends it when the launcher ends (Ctrl+C, the
//! console closing); what it starts itself (the session daemon, windows)
//! leaves the job and keeps running.
//!
//! A `tern` typed outside a console (Explorer's address bar, Run) gets no
//! console to wait in (`alone`): Windows 11 24H2 and later start the
//! launcher without one (its manifest's `detached` console allocation
//! policy, `build.rs`), older Windows open one for it alone, which it lets
//! go of at once so the window closes. It then starts `tern.exe` and
//! returns without waiting.
//!
//! `tern.exe` learns how it was started from `TERN_CONSOLE_LAUNCHER` (named
//! again in `app/tern/src/main.rs`): either way a window launch (`tern`,
//! `tern DIR`) is a typed `tern`, which opens a tab in the current
//! directory; one the launcher waits for first restarts itself outside the
//! job and returns at once.
//!
//! On other platforms `tern` is a console program already and this
//! launcher only says so.

use std::io::Write as _;

use stencil_i18n::tr;

mod i18n;

#[cfg(windows)]
fn main() {
	let code = run().unwrap_or_else(|error| {
		let _ = writeln!(
			std::io::stderr(),
			"{}",
			tr!("error.launch", command = "tern", reason = error.to_string())
		);
		1
	});
	std::process::exit(code);
}

/// Set on the `tern.exe` the launcher starts: [`WAITED`] or [`DETACHED`].
#[cfg(windows)]
const LAUNCHER_ENV: &str = "TERN_CONSOLE_LAUNCHER";
/// [`LAUNCHER_ENV`] on a `tern.exe` the launcher waits for in its console.
#[cfg(windows)]
const WAITED: &str = "waited";
/// [`LAUNCHER_ENV`] on a `tern.exe` nobody waits for.
#[cfg(windows)]
const DETACHED: &str = "detached";

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
	let _ = writeln!(std::io::stderr(), "{}", unsupported_platform());
	std::process::ExitCode::FAILURE
}

#[cfg(any(not(windows), test))]
fn unsupported_platform() -> String {
	tr!(
		"error.unsupported_platform",
		launcher = "tern-console",
		app = "Tern",
		executable = "tern.com",
		command = "tern"
	)
}

/// Runs the `tern.exe` beside this launcher with its arguments: in a
/// console with its standard handles, waiting for its exit code; [`alone`],
/// without the console (closing it) and without waiting (0).
///
/// # Errors
/// Finding this launcher, starting `tern.exe` or waiting for it failed.
#[cfg(windows)]
fn run() -> std::io::Result<i32> {
	use std::{
		os::windows::io::AsHandle as _,
		process::{Command, Stdio},
	};

	use stencil_os::process::{Leaving, kill_on_close};
	use windows_sys::Win32::System::Console::FreeConsole;

	let exe = std::env::current_exe()?.with_file_name("tern.exe");
	let named = |error: std::io::Error| {
		let message =
			tr!("error.executable", path = exe.to_string_lossy(), reason = error.to_string());
		std::io::Error::new(error.kind(), message)
	};
	let mut command = Command::new(&exe);
	command.args(std::env::args_os().skip(1));
	if alone() {
		// First, so a console Windows opened for this launcher closes before
		// `tern.exe` (a far larger image) starts.
		// SAFETY: no arguments; fails harmlessly without a console.
		unsafe { FreeConsole() };
		command
			.env(LAUNCHER_ENV, DETACHED)
			.stdin(Stdio::null())
			.stdout(Stdio::null())
			.stderr(Stdio::null())
			.spawn()
			.map_err(named)?;
		return Ok(0);
	}
	let mut child = command.env(LAUNCHER_ENV, WAITED).spawn().map_err(named)?;
	// `tern.exe` ends with this launcher, however it exits. What it starts
	// (the session daemon, windows) leaves the job and outlives both. Without
	// a job it merely outlives an interrupted launcher.
	let _job = kill_on_close(child.as_handle(), Leaving::Silently);
	// `code` is always there on Windows.
	Ok(child.wait()?.code().unwrap_or(1))
}

/// Whether nobody waits on this launcher in its console: no other process
/// is attached to it (Explorer's address bar, Run or a shortcut started the
/// launcher, which then has no console or one Windows opened for it alone)
/// and every standard handle is that console's or missing. A pipe, a file
/// or `NUL` there means a caller collects the output or waits for the exit
/// code (a program starting `tern` with a hidden console of its own);
/// `STARTF_USESTDHANDLES` on a console with one process means a
/// pseudoconsole host (Tern's own PTY launcher, `wt.exe`) started this
/// launcher directly as the pane's sole process and expects it to stay
/// attached and wait.
#[cfg(windows)]
fn alone() -> bool {
	use windows_sys::Win32::{
		Foundation::INVALID_HANDLE_VALUE,
		System::{
			Console::{
				GetConsoleMode, GetConsoleProcessList, GetStdHandle, STD_ERROR_HANDLE,
				STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
			},
			Threading::{GetStartupInfoW, STARTF_USESTDHANDLES, STARTUPINFOW},
		},
	};

	let mut attached = [0_u32; 2];
	// SAFETY: a buffer of `attached.len()` process ids; 0 without a console,
	// the number attached (which may exceed the buffer) otherwise.
	let attached_processes =
		unsafe { GetConsoleProcessList(attached.as_mut_ptr(), attached.len() as u32) };
	let console_handles_only = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
		.into_iter()
		.all(|which| {
			// SAFETY: one of the three standard handle ids.
			let handle = unsafe { GetStdHandle(which) };
			let mut mode = 0;
			handle.is_null()
				|| handle == INVALID_HANDLE_VALUE
				// SAFETY: a handle this process holds and an out-parameter;
				// fails for anything but a console handle.
				|| unsafe { GetConsoleMode(handle, &raw mut mode) } != 0
		});
	let mut startup = STARTUPINFOW::default();
	// SAFETY: valid mutable pointer to a `STARTUPINFOW` for this process;
	// `GetStartupInfoW` initializes it and cannot fail.
	unsafe { GetStartupInfoW(&raw mut startup) };
	let explicit_std_handles = (startup.dwFlags & STARTF_USESTDHANDLES) != 0;
	should_detach(ConsoleState { attached_processes, console_handles_only, explicit_std_handles })
}

/// Process console attachment signals inspected by [`alone`].
#[cfg(any(windows, test))]
struct ConsoleState {
	/// Result of `GetConsoleProcessList` (0 without a console).
	attached_processes:   u32,
	/// Whether all three standard handles are console handles or missing.
	console_handles_only: bool,
	/// Whether `STARTUPINFOW.dwFlags` has `STARTF_USESTDHANDLES` set.
	explicit_std_handles: bool,
}

/// Whether `tern.com` should drop its console and spawn `tern.exe` detached:
/// only when all standard handles are console handles (or missing) and either
/// no console is attached (Windows 11 24H2+ Explorer/Run with the `detached`
/// manifest policy) or this launcher is alone in a console Windows created
/// without an explicit pseudoconsole host (`STARTF_USESTDHANDLES`).
#[cfg(any(windows, test))]
const fn should_detach(state: ConsoleState) -> bool {
	state.console_handles_only
		&& (state.attached_processes == 0
			|| (state.attached_processes == 1 && !state.explicit_std_handles))
}

#[cfg(test)]
mod tests {
	use super::{ConsoleState, should_detach};

	#[test]
	fn detaches_without_console_or_in_unhosted_standalone_console() {
		// Win 11 24H2+ Explorer/Run (detached manifest): no console attached.
		assert!(should_detach(ConsoleState {
			attached_processes:   0,
			console_handles_only: true,
			explicit_std_handles: false,
		}));
		// DETACHED_PROCESS with explicit INVALID_HANDLE_VALUE handles still has
		// no console.
		assert!(should_detach(ConsoleState {
			attached_processes:   0,
			console_handles_only: true,
			explicit_std_handles: true,
		}));
		// Pre-24H2 Explorer/Run/shortcut (ConHost or Windows Terminal DefTerm)
		// or `CREATE_NEW_CONSOLE`: Windows opened a console for this launcher
		// alone without STARTF_USESTDHANDLES.
		assert!(should_detach(ConsoleState {
			attached_processes:   1,
			console_handles_only: true,
			explicit_std_handles: false,
		}));
	}

	#[test]
	fn stays_attached_in_conpty_shells_and_pipes() {
		// Tern ConPTY (`ResumePlan::Direct`) or `wt.exe` direct launch:
		// count == 1 with STARTF_USESTDHANDLES.
		assert!(!should_detach(ConsoleState {
			attached_processes:   1,
			console_handles_only: true,
			explicit_std_handles: true,
		}));
		// Inside a shell (PowerShell / cmd): another process shares the console.
		assert!(!should_detach(ConsoleState {
			attached_processes:   2,
			console_handles_only: true,
			explicit_std_handles: false,
		}));
		// Redirected stdio (pipe/file/NUL): caller collects output or waits.
		assert!(!should_detach(ConsoleState {
			attached_processes:   0,
			console_handles_only: false,
			explicit_std_handles: true,
		}));
		assert!(!should_detach(ConsoleState {
			attached_processes:   1,
			console_handles_only: false,
			explicit_std_handles: false,
		}));
	}
}
