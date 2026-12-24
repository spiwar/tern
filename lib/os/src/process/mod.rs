//! Signalling and waiting on other processes.
//!
//! [`signal`] sends a [`Signal`] to one process (`kill` on Unix,
//! `TerminateProcess` on Windows), [`signal_group`] to a process group;
//! [`alive`] tells whether a process still exists and [`exited_within`]
//! waits for one to be gone. [`new_session`] and [`in_new_session`] start a
//! session of its own for this process or for a child about to exec;
//! [`spawn_detached`] starts a child that outlives this process's session.
//! On Windows [`kill_on_close`] ties a child's life to this process's, [`age`]
//! says how long ago this process was created, and [`started`] when another one
//! was; on macOS [`bsd_info`] reads another process's record and [`children`]
//! lists its children.
//!
//! On the shared I/O runtimes, [`reap`] waits for a child to exit and kills
//! it after a grace period, [`write_queued`] feeds a child's stdin from a
//! queue and [`read_lines`] splits its output into lines.
//!
//! [`Signal`] exists on every target (it serializes, so a request to signal
//! a process on another machine can cross a wire); the calls exist on Unix
//! and Windows, the child pipes off the web.

#[cfg(native)]
mod child;

#[cfg(any(unix, windows))]
use std::io;
#[cfg(any(unix, windows))]
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[cfg(native)]
pub use self::child::{read_lines, reap, write_queued};

/// A signal [`signal`] can send.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Signal {
	/// Ask to exit (`SIGTERM`; `TerminateProcess` on Windows).
	Terminate,
	/// Exit now (`SIGKILL`; `TerminateProcess` on Windows).
	Kill,
	/// Interrupt (`SIGINT`).
	Interrupt,
	/// Hang up (`SIGHUP`).
	Hangup,
	/// Suspend (`SIGSTOP`).
	Stop,
	/// Resume after a stop (`SIGCONT`).
	Continue,
}

#[cfg(unix)]
impl Signal {
	/// The signal's number.
	const fn number(self) -> libc::c_int {
		match self {
			Self::Terminate => libc::SIGTERM,
			Self::Kill => libc::SIGKILL,
			Self::Interrupt => libc::SIGINT,
			Self::Hangup => libc::SIGHUP,
			Self::Stop => libc::SIGSTOP,
			Self::Continue => libc::SIGCONT,
		}
	}
}

/// `pid` as a `pid_t` naming one process: neither 0 nor beyond the range,
/// where `kill` would address a process group.
#[cfg(unix)]
fn process_id(pid: u32) -> io::Result<libc::pid_t> {
	libc::pid_t::try_from(pid)
		.ok()
		.filter(|&p| p > 0)
		.ok_or_else(|| {
			io::Error::new(
				io::ErrorKind::InvalidInput,
				stencil_i18n::tr!("process.pid_range").into_owned(),
			)
		})
}

/// `kill(target, signal)`, its failures as [`io::ErrorKind`]s.
#[cfg(unix)]
fn kill(target: libc::pid_t, signal: Signal) -> io::Result<()> {
	// SAFETY: plain syscall.
	if unsafe { libc::kill(target, signal.number()) } == 0 {
		return Ok(());
	}
	Err(refusal(io::Error::last_os_error()))
}

/// A signalling call's failure as an [`io::ErrorKind`].
#[cfg(unix)]
fn refusal(err: io::Error) -> io::Error {
	match err.raw_os_error() {
		Some(libc::ESRCH) => not_found(),
		Some(libc::EPERM) => io::Error::new(
			io::ErrorKind::PermissionDenied,
			stencil_i18n::tr!("process.permission").into_owned(),
		),
		_ => err,
	}
}

/// No such process (or not the one named: its id now names another).
#[cfg(any(unix, windows))]
fn not_found() -> io::Error {
	io::Error::new(io::ErrorKind::NotFound, stencil_i18n::tr!("process.not_found").into_owned())
}

/// Process `pid`'s birth: a token of its creation fine enough that no two
/// processes that held the same id share it, where [`signal_born`] checks
/// it. Linux: its start in clock ticks after boot (`/proc/<pid>/stat`);
/// macOS: its start in microseconds since the epoch (`proc_bsdinfo`);
/// Windows: its creation time in 100 ns ticks. `None` when there is no such
/// process, it can't be read, or the platform keeps no such token.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn birth(pid: u32) -> Option<u64> {
	stat_birth(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// The unix second `birth` ([`birth`]) falls in: Linux's ticks after boot
/// counted from the boot time (`btime` in `/proc/stat`). `None` when the
/// system doesn't say. Seconds tell processes born in different seconds
/// apart, not two born in the same one.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn birth_secs(birth: u64) -> Option<u64> {
	static BOOT: std::sync::LazyLock<Option<u64>> = std::sync::LazyLock::new(|| {
		let stat = std::fs::read_to_string("/proc/stat").ok()?;
		stat
			.lines()
			.find_map(|line| line.strip_prefix("btime "))?
			.trim()
			.parse()
			.ok()
	});
	let boot = (*BOOT)?;
	// SAFETY: plain query.
	let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
		.ok()
		.filter(|&hz| hz > 0)?;
	Some(boot + birth / hz)
}

/// `starttime` (field 22) of a `/proc/<pid>/stat` line.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn stat_birth(stat: &str) -> Option<u64> {
	// The name (field 2) is in parentheses and may hold anything, these
	// too; field 22 is the 20th after its last.
	let rest = &stat[stat.rfind(')')? + 1..];
	rest.split_ascii_whitespace().nth(19)?.parse().ok()
}

/// Process `pid`'s birth ([`birth`] on Linux): its start in microseconds
/// since the epoch.
#[cfg(target_os = "macos")]
pub fn birth(pid: u32) -> Option<u64> {
	let info = bsd_info(pid)?;
	Some(
		info
			.pbi_start_tvsec
			.saturating_mul(1_000_000)
			.saturating_add(info.pbi_start_tvusec),
	)
}

/// The unix second `birth` ([`birth`]) falls in.
#[cfg(target_os = "macos")]
pub const fn birth_secs(birth: u64) -> Option<u64> {
	Some(birth / 1_000_000)
}

/// The unix second `birth` ([`birth`]) falls in.
#[cfg(windows)]
pub const fn birth_secs(birth: u64) -> Option<u64> {
	/// Seconds from 1601 to 1970.
	const UNIX_EPOCH: u64 = 11_644_473_600;
	(birth / 10_000_000).checked_sub(UNIX_EPOCH)
}

/// Process `pid`'s birth ([`birth`] on Linux): its creation time in 100 ns
/// ticks since 1601.
#[cfg(windows)]
pub fn birth(pid: u32) -> Option<u64> {
	use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};

	use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

	// SAFETY: opens a query-only handle; checked below.
	let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
	if process.is_null() {
		return None;
	}
	// SAFETY: a fresh handle nothing else owns.
	let process = unsafe { OwnedHandle::from_raw_handle(process) };
	created(process.as_raw_handle())
}

/// No birth token on this platform.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android", target_os = "macos"))))]
pub const fn birth(_pid: u32) -> Option<u64> {
	None
}

/// No birth token on this platform, so no second of one.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android", target_os = "macos"))))]
pub const fn birth_secs(_birth: u64) -> Option<u64> {
	None
}

/// Sends `signal` to process `pid` only if it is the process born at
/// `birth` ([`birth`]): one that ended, whose id the system gave another
/// process since, is left alone.
///
/// How firmly depends on the platform:
/// - Linux 5.3 and later: a pidfd pins the process first, its birth is read
///   while pinned and the signal goes through that same descriptor, so it
///   reaches the process checked or none.
/// - Windows: one handle, opened to query and terminate, is checked for its
///   creation time and terminated through.
/// - Older Linux kernels, Android and macOS have no such handle (or it can't be
///   counted on): the birth is read right before `kill`. Between the two the
///   process could end and its id go to a new one, which then gets the signal;
///   that takes the system handing out every other id in between, in the time
///   of two system calls.
///
/// # Errors
/// [`io::ErrorKind::NotFound`] when there is no such process or it isn't
/// the one born at `birth`; else as [`signal`].
#[cfg(target_os = "linux")]
pub fn signal_born(pid: u32, birth: u64, signal: Signal) -> io::Result<()> {
	use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};

	let target = process_id(pid)?;
	// SAFETY: plain syscall; a new descriptor or -1.
	let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, target, 0) };
	if fd < 0 {
		let err = io::Error::last_os_error();
		return match err.raw_os_error() {
			Some(libc::ENOSYS) => checked_kill(pid, birth, signal),
			_ => Err(refusal(err)),
		};
	}
	let fd = libc::c_int::try_from(fd).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
	// SAFETY: a fresh descriptor nothing else owns.
	let fd = unsafe { OwnedFd::from_raw_fd(fd) };
	// The process named `birth` existed before the descriptor was opened:
	// if the id holds that birth now, the descriptor was opened on it (an id
	// isn't given again while its process exists, and no later process
	// shares its birth).
	if self::birth(pid) != Some(birth) {
		return Err(not_found());
	}
	// SAFETY: plain syscall on a pidfd this function holds; no siginfo.
	let sent = unsafe {
		libc::syscall(
			libc::SYS_pidfd_send_signal,
			fd.as_raw_fd(),
			signal.number(),
			std::ptr::null::<libc::siginfo_t>(),
			0,
		)
	};
	if sent == 0 {
		return Ok(());
	}
	let error = refusal(io::Error::last_os_error());
	tracing::warn!(pid, signal = ?signal, error = %error, "cannot signal the process");
	Err(error)
}

/// Sends `signal` to process `pid` only if it is the process born at
/// `birth` ([`signal_born`] on Linux, whose list says how firmly).
///
/// # Errors
/// As [`signal_born`] on Linux.
#[cfg(all(unix, not(target_os = "linux")))]
pub fn signal_born(pid: u32, birth: u64, signal: Signal) -> io::Result<()> {
	checked_kill(pid, birth, signal)
}

/// [`signal`] right after reading that `pid` is still the process born at
/// `birth`: the race [`signal_born`] names, where no handle pins it.
#[cfg(unix)]
fn checked_kill(pid: u32, birth: u64, signal: Signal) -> io::Result<()> {
	if self::birth(pid) != Some(birth) {
		return Err(not_found());
	}
	self::signal(pid, signal)
}

/// Sends `signal` to process `pid`.
///
/// # Errors
///
/// - [`io::ErrorKind::NotFound`]: no such process.
/// - [`io::ErrorKind::PermissionDenied`]: not permitted to signal it.
/// - [`io::ErrorKind::InvalidInput`]: `pid` is 0 or beyond the platform's pid
///   range (`kill` would address a process group).
/// - Any other OS error the call reports.
#[cfg(unix)]
pub fn signal(pid: u32, signal: Signal) -> io::Result<()> {
	let result = process_id(pid).and_then(|target| kill(target, signal));
	if let Err(error) = &result {
		tracing::warn!(pid, signal = ?signal, error = %error, "cannot signal the process");
	}
	result
}

/// Sends `signal` to process `pid`.
///
/// # Errors
///
/// - [`io::ErrorKind::NotFound`]: no such process.
/// - [`io::ErrorKind::PermissionDenied`]: not permitted to terminate it.
/// - [`io::ErrorKind::Unsupported`]: [`Signal::Interrupt`], [`Signal::Hangup`],
///   [`Signal::Stop`] and [`Signal::Continue`] (only [`Signal::Terminate`] and
///   [`Signal::Kill`] exist, both `TerminateProcess`).
/// - Any other OS error the calls report.
#[cfg(windows)]
pub fn signal(pid: u32, signal: Signal) -> io::Result<()> {
	terminate(pid, signal, None)
}

/// Sends `signal` to process `pid` only if it is the process born at
/// `birth` ([`birth`]): the handle that is checked for its creation time is
/// the one terminated through, so it reaches the process checked or none.
///
/// # Errors
/// [`io::ErrorKind::NotFound`] when there is no such process or it isn't
/// the one born at `birth`; else as [`signal`].
#[cfg(windows)]
pub fn signal_born(pid: u32, birth: u64, signal: Signal) -> io::Result<()> {
	terminate(pid, signal, Some(birth))
}

/// [`signal`] and [`signal_born`]: terminates `pid` through one handle,
/// first checking its creation time is `birth` when given (asking only the
/// query access that takes besides terminating).
#[cfg(windows)]
fn terminate(pid: u32, signal: Signal, birth: Option<u64>) -> io::Result<()> {
	use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};

	use windows_sys::Win32::{
		Foundation::ERROR_INVALID_PARAMETER,
		System::Threading::{
			OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
		},
	};

	if !matches!(signal, Signal::Terminate | Signal::Kill) {
		tracing::warn!(
			pid,
			signal = ?signal,
			error = "signal unsupported on Windows",
			"cannot signal the process"
		);
		return Err(io::Error::new(
			io::ErrorKind::Unsupported,
			stencil_i18n::tr!("process.windows_signal").into_owned(),
		));
	}
	let access = if birth.is_some() {
		PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION
	} else {
		PROCESS_TERMINATE
	};
	// SAFETY: opens a terminate (and query) handle; checked below.
	let process = unsafe { OpenProcess(access, 0, pid) };
	if process.is_null() {
		let err = io::Error::last_os_error();
		let err = if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
			not_found()
		} else {
			err
		};
		tracing::warn!(pid, signal = ?signal, error = %err, "cannot open the process");
		return Err(err);
	}
	// SAFETY: a fresh handle nothing else owns.
	let process = unsafe { OwnedHandle::from_raw_handle(process) };
	if let Some(birth) = birth
		&& created(process.as_raw_handle()) != Some(birth)
	{
		return Err(not_found());
	}
	// SAFETY: a live process handle with terminate access.
	if unsafe { TerminateProcess(process.as_raw_handle(), 1) } != 0 {
		return Ok(());
	}
	let error = io::Error::last_os_error();
	tracing::warn!(pid, signal = ?signal, error = %error, "cannot terminate the process");
	Err(error)
}

/// Sends `signal` to process group `group`: a child spawned with
/// `process_group(0)` (or [`in_new_session`]) and whatever it started. Call
/// it only while that child is unreaped, so the id is not reused yet.
///
/// # Errors
///
/// - [`io::ErrorKind::NotFound`]: no such process group.
/// - [`io::ErrorKind::PermissionDenied`]: not permitted to signal any of it.
/// - [`io::ErrorKind::InvalidInput`]: `group` is 0 or beyond the platform's pid
///   range.
/// - Any other OS error the call reports.
#[cfg(unix)]
pub fn signal_group(group: u32, signal: Signal) -> io::Result<()> {
	kill(-process_id(group)?, signal)
}

/// Whether process `pid` exists and this process may signal it (an unreaped
/// zombie counts; another user's process, which took the pid over, does not).
#[cfg(unix)]
pub fn alive(pid: u32) -> bool {
	let Ok(pid) = process_id(pid) else {
		return false;
	};
	// SAFETY: signal 0 sends nothing; `kill` only checks that `pid` exists.
	unsafe { libc::kill(pid, 0) == 0 }
}

/// Whether process `pid` runs and this process may open it.
#[cfg(windows)]
pub fn alive(pid: u32) -> bool {
	!exited_within(pid, Duration::ZERO)
}

/// Whether process `pid` is gone within `wait` (one this process may not
/// signal counts as gone: another user's process took the pid over).
#[cfg(unix)]
pub fn exited_within(pid: u32, wait: Duration) -> bool {
	let deadline = std::time::Instant::now() + wait;
	while alive(pid) {
		if std::time::Instant::now() >= deadline {
			return false;
		}
		std::thread::sleep(Duration::from_millis(10));
	}
	true
}

/// Whether process `pid` is gone within `wait` (one that cannot be opened
/// counts as gone).
#[cfg(windows)]
pub fn exited_within(pid: u32, wait: Duration) -> bool {
	use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};

	use windows_sys::Win32::{
		Foundation::WAIT_TIMEOUT,
		System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
	};
	// SAFETY: opens a wait-only handle; checked below.
	let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
	if process.is_null() {
		return true;
	}
	// SAFETY: a fresh handle nothing else owns.
	let process = unsafe { OwnedHandle::from_raw_handle(process) };
	let ms = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX - 1);
	// SAFETY: a live process handle with synchronize access.
	unsafe { WaitForSingleObject(process.as_raw_handle(), ms) != WAIT_TIMEOUT }
}

/// A `FILETIME`'s count of 100 ns ticks since 1601.
#[cfg(windows)]
fn ticks(time: windows_sys::Win32::Foundation::FILETIME) -> u64 {
	(u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

/// When `process` (a handle with query access) was created, in ticks
/// ([`ticks`]); `None` when the system does not say.
#[cfg(windows)]
fn created(process: windows_sys::Win32::Foundation::HANDLE) -> Option<u64> {
	use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetProcessTimes};

	let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
	let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
	// SAFETY: a process handle the caller holds open, and writable
	// out-parameters.
	let ok = unsafe {
		GetProcessTimes(process, &raw mut created, &raw mut exited, &raw mut kernel, &raw mut user)
	};
	(ok != 0).then(|| ticks(created))
}

/// How long ago this process was created: before `main`, the loader and
/// antivirus scans of its executable take their time. `None` when the
/// system does not say.
#[cfg(windows)]
pub fn age() -> Option<Duration> {
	use windows_sys::Win32::{
		Foundation::FILETIME,
		System::{SystemInformation::GetSystemTimeAsFileTime, Threading::GetCurrentProcess},
	};
	// SAFETY: returns this process's pseudo handle, which needs no closing.
	let created = created(unsafe { GetCurrentProcess() })?;
	let mut now = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
	// SAFETY: a writable out-parameter.
	unsafe { GetSystemTimeAsFileTime(&raw mut now) };
	let elapsed = ticks(now).checked_sub(created)?;
	Some(Duration::from_nanos(elapsed.saturating_mul(100)))
}

/// When process `pid` was created. `None` when it cannot be opened (gone,
/// or another user's) or the system does not say.
#[cfg(windows)]
pub fn started(pid: u32) -> Option<std::time::SystemTime> {
	use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};

	use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

	// SAFETY: opens a query-only handle; checked below.
	let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
	if process.is_null() {
		return None;
	}
	// SAFETY: a fresh handle nothing else owns.
	let process = unsafe { OwnedHandle::from_raw_handle(process) };
	crate::fs::file_time(created(process.as_raw_handle())?)
}

/// Process `pid`'s BSD record (`proc_pidinfo` with `PROC_PIDTBSDINFO`): its
/// parent, state, flags, owner and start (which `exec` keeps). `None` when
/// there is no such process, it is a zombie, or it may not be read.
#[cfg(target_os = "macos")]
pub fn bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
	let pid = libc::c_int::try_from(pid).ok()?;
	let size = libc::c_int::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
	// SAFETY: plain data, valid all zeroes.
	let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
	// SAFETY: `info` is writable for `size` bytes, what PROC_PIDTBSDINFO
	// fills.
	let written =
		unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
	(written == size).then_some(info)
}

/// The children of process `pid` (`proc_listpids` with `PROC_PPID_ONLY`),
/// listed into `room`: as many as fit there.
#[cfg(target_os = "macos")]
pub fn children(pid: u32, room: &mut [libc::pid_t]) -> impl Iterator<Item = u32> + '_ {
	/// `PROC_PPID_ONLY` (`sys/proc_info.h`), which libc does not name.
	const PPID_ONLY: u32 = 6;
	let size = libc::c_int::try_from(size_of_val(room)).unwrap_or(libc::c_int::MAX);
	// SAFETY: `room` is valid for writes of `size` bytes.
	let written = unsafe { libc::proc_listpids(PPID_ONLY, pid, room.as_mut_ptr().cast(), size) };
	let count = usize::try_from(written).unwrap_or(0) / size_of::<libc::pid_t>();
	room[..count.min(room.len())]
		.iter()
		.filter_map(|&child| u32::try_from(child).ok())
		.filter(|&child| child > 0)
}

/// The executables of every process this user can see (`proc_listallpids`,
/// then `proc_pidpath` each; processes that ended meanwhile are skipped).
#[cfg(target_os = "macos")]
pub fn executables() -> Vec<std::path::PathBuf> {
	// SAFETY: a null buffer asks for the count only.
	let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
	let Ok(count) = usize::try_from(count) else {
		return Vec::new();
	};
	// Room for processes started since the count.
	let mut pids = vec![0 as libc::pid_t; count + 64];
	let size = libc::c_int::try_from(size_of_val(pids.as_slice())).unwrap_or(libc::c_int::MAX);
	// SAFETY: `pids` is valid for writes of `size` bytes.
	let written = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
	pids.truncate(usize::try_from(written).unwrap_or(0).min(pids.len()));
	let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
	pids
		.into_iter()
		.filter(|&pid| pid > 0)
		.filter_map(|pid| {
			// SAFETY: `buf` is valid for writes of its length, which is passed.
			let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
			let len = usize::try_from(len).ok().filter(|&n| n > 0)?;
			Some(std::path::PathBuf::from(String::from_utf8_lossy(&buf[..len]).into_owned()))
		})
		.collect()
}

/// Makes this process the leader of a new session and of a new process group
/// in it, without a controlling terminal (`setsid`). Async-signal-safe, so a
/// `pre_exec` hook may call it between fork and exec.
///
/// # Errors
///
/// The OS error of `setsid`: `EPERM` when this process already leads a
/// process group.
#[cfg(unix)]
pub fn new_session() -> io::Result<()> {
	// SAFETY: plain syscall.
	if unsafe { libc::setsid() } < 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

/// Has `command`'s child start a session of its own before it execs
/// ([`new_session`]): it leaves this process's controlling terminal, and its
/// pid names a process group [`signal_group`] reaches.
#[cfg(unix)]
pub fn in_new_session(command: &mut std::process::Command) -> &mut std::process::Command {
	use std::os::unix::process::CommandExt as _;

	// SAFETY: `new_session` is async-signal-safe and touches no memory of
	// this process, so it may run between fork and exec.
	unsafe { command.pre_exec(new_session) }
}

/// Starts `command` so that it outlives this process and the login it runs
/// in.
///
/// On Unix it starts a session of its own ([`in_new_session`]); on Windows
/// it has no console and leaves this process's job where the job lets it go
/// (`CREATE_BREAKAWAY_FROM_JOB`: an `ssh` session's job, which Windows
/// OpenSSH closes with the session, ending everything still in it).
///
/// # Errors
///
/// The process could not be started.
#[cfg(unix)]
pub fn spawn_detached(command: &mut std::process::Command) -> io::Result<std::process::Child> {
	in_new_session(command).spawn()
}

/// Starts `command` so that it outlives this process and the login it runs
/// in.
///
/// On Unix it starts a session of its own; on Windows it has no console and
/// leaves this process's job where the job lets it go
/// (`CREATE_BREAKAWAY_FROM_JOB`: an `ssh` session's job, which Windows
/// OpenSSH closes with the session, ending everything still in it). This
/// process's own standard handles stop being inheritable first, so the child
/// holds none of them (an `ssh` session's pipes) but those `command` hands
/// it.
///
/// # Errors
///
/// The process could not be started.
#[cfg(windows)]
pub fn spawn_detached(command: &mut std::process::Command) -> io::Result<std::process::Child> {
	use std::os::windows::process::CommandExt as _;

	use windows_sys::Win32::{
		Foundation::ERROR_ACCESS_DENIED,
		System::Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, DETACHED_PROCESS},
	};
	keep_std_handles();
	// No new process group: its programs would start ignoring Ctrl+C.
	let flags = DETACHED_PROCESS | CREATE_NO_WINDOW;
	command.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB);
	match command.spawn() {
		// A job that forbids breaking away refuses the flag itself.
		Err(error) if error.raw_os_error() == i32::try_from(ERROR_ACCESS_DENIED).ok() => {
			command.creation_flags(flags);
			command.spawn()
		},
		spawned => spawned,
	}
}

/// Whether what a process in a job starts leaves the job.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leaving {
	/// It stays in the job and ends with it.
	Never,
	/// It leaves the job and outlives it.
	Silently,
}

/// Ends the process behind `child` when the job returned closes, which this
/// process's exit does however it exits.
///
/// `leaving` says what becomes of the processes `child` starts; any it
/// started before this call were never in the job. `None` when the job can't
/// be set up.
#[cfg(windows)]
#[must_use = "dropping the job ends the process in it"]
pub fn kill_on_close(
	child: std::os::windows::io::BorrowedHandle<'_>,
	leaving: Leaving,
) -> Option<std::os::windows::io::OwnedHandle> {
	use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};

	use windows_sys::Win32::System::JobObjects::{
		AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
		JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
		JobObjectExtendedLimitInformation, SetInformationJobObject,
	};

	// SAFETY: no attributes, no name.
	let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
	if job.is_null() {
		return None;
	}
	// SAFETY: `job` is a fresh handle this function owns.
	let job = unsafe { OwnedHandle::from_raw_handle(job) };
	let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
	limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
		| match leaving {
			Leaving::Never => 0,
			Leaving::Silently => JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
		};
	// SAFETY: `limits` is the extended limit information the class names,
	// alive for the call; both handles are open.
	let joined = unsafe {
		SetInformationJobObject(
			job.as_raw_handle(),
			JobObjectExtendedLimitInformation,
			(&raw const limits).cast(),
			size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
		) != 0
			&& AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) != 0
	};
	joined.then_some(job)
}

/// Makes this process's standard handles ones its children do not inherit
/// unasked: a child handed them (`Stdio::inherit`) gets copies of its own,
/// but every child would otherwise inherit them besides its own standard
/// handles, and a detached one would hold `ssh`'s pipes open after this
/// process exits, so the session waiting for their end never ends.
#[cfg(windows)]
fn keep_std_handles() {
	use windows_sys::Win32::{
		Foundation::{HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation},
		System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
	};
	for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
		// SAFETY: reads this process's handle table.
		let handle = unsafe { GetStdHandle(which) };
		if handle.is_null() || handle == INVALID_HANDLE_VALUE {
			continue;
		}
		// SAFETY: a handle this process holds; only its inherit flag changes.
		// A failure (a pseudo console handle) leaves it as it was.
		unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
	}
}

#[cfg(all(test, unix))]
mod tests {
	use std::process::{Command, Stdio};

	use super::*;

	#[cfg(any(target_os = "linux", target_os = "macos"))]
	#[test]
	fn a_signal_bound_to_a_birth_spares_any_other_process_under_its_id() {
		let mut child = Command::new("sleep")
			.arg("30")
			.stdin(Stdio::null())
			.spawn()
			.unwrap();
		let pid = child.id();
		let born = birth(pid).expect("a live child has a birth");
		assert_eq!(birth(pid), Some(born), "the same process, the same birth");
		// What a confirmed target looks like once its id names another
		// process: the birth differs.
		let other = signal_born(pid, born + 1, Signal::Terminate).unwrap_err();
		assert_eq!(other.kind(), io::ErrorKind::NotFound);
		assert!(child.try_wait().unwrap().is_none(), "left running");
		let now = std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.unwrap()
			.as_secs();
		let secs = birth_secs(born).expect("a birth's second");
		assert!(now.abs_diff(secs) <= 2, "born just now: {secs} vs {now}");
		signal_born(pid, born, Signal::Terminate).expect("the process born then");
		child.wait().unwrap();
		// Expired: gone (and reaped), nothing to signal.
		let gone = signal_born(pid, born, Signal::Terminate).unwrap_err();
		assert_eq!(gone.kind(), io::ErrorKind::NotFound);
	}

	#[cfg(target_os = "linux")]
	#[test]
	fn a_birth_reads_past_a_name_with_spaces_and_parentheses() {
		assert!(birth(std::process::id()).is_some_and(|own| own > 0));
		// A name that looks like more fields doesn't shift field 22.
		let stat = "42 (a) b (c) d) S 1 42 42 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 98765 0";
		assert_eq!(stat_birth(stat), Some(98765));
		assert_eq!(stat_birth("42 (cut"), None);
	}

	#[test]
	fn reaped_pid_is_not_found() {
		let mut child = Command::new("true").stdin(Stdio::null()).spawn().unwrap();
		let pid = child.id();
		child.wait().unwrap();
		let err = signal(pid, Signal::Terminate).unwrap_err();
		assert_eq!(err.kind(), io::ErrorKind::NotFound);
	}

	#[test]
	fn stop_then_kill() {
		let mut child = Command::new("sleep")
			.arg("30")
			.stdin(Stdio::null())
			.spawn()
			.unwrap();
		signal(child.id(), Signal::Stop).unwrap();
		signal(child.id(), Signal::Kill).unwrap();
		let status = child.wait().unwrap();
		assert!(!status.success());
	}
}
