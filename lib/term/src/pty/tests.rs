//! Pseudoterminal tests. These start real programs and read what they print
//! back through the screen, so they need a Unix host and a `sh`.

use std::{
	fmt::Write as _,
	path::{Path, PathBuf},
	thread,
	time::{Duration, Instant},
};

use super::*;
use crate::{Key, KeyAction, Mods, MouseAction, MouseEvent, Prompt};

/// Pumps `term` until `check` holds or `timeout` passes.
fn wait_until(
	term: &mut Terminal,
	timeout: Duration,
	mut check: impl FnMut(&mut Terminal) -> bool,
) -> bool {
	let deadline = Instant::now() + timeout;
	loop {
		term.pump();
		if check(term) {
			return true;
		}
		if Instant::now() >= deadline {
			return false;
		}
		thread::sleep(Duration::from_millis(20));
	}
}

/// The whole visible grid, rows joined by newlines.
fn screen_text(term: &Terminal) -> String {
	(0..term.screen().rows())
		.map(|row| {
			term
				.screen()
				.runs(row)
				.into_iter()
				.map(|run| run.text)
				.collect::<String>()
		})
		.collect::<Vec<_>>()
		.join("\n")
}

/// A tee taking the output raw.
fn raw_tee() -> Tee {
	Tee { raw: Some(Vec::new()), ..Tee::default() }
}

/// The raw output `tee` took.
fn raw(tee: &Tee) -> &[u8] {
	tee.raw.as_deref().unwrap_or_default()
}

/// Pumps `term` until the screen text contains `needle`.
fn wait_for_text(term: &mut Terminal, needle: &str, timeout: Duration) -> bool {
	wait_until(term, timeout, |term| screen_text(term).contains(needle))
}

/// An Escape press.
const fn escape() -> KeyEvent<'static> {
	KeyEvent {
		key:             Key::Escape,
		mods:            Mods::EMPTY,
		action:          KeyAction::Press,
		shifted_key:     None,
		base_layout_key: None,
		text:            "",
	}
}

/// A Control+letter press.
const fn ctrl(c: char) -> KeyEvent<'static> {
	KeyEvent { key: Key::Char(c), mods: Mods::CTRL, ..escape() }
}

/// A left-button press in cell (`col`, `row`).
const fn press(col: u16, row: u16) -> MouseEvent {
	MouseEvent {
		action: MouseAction::Press,
		button: Some(crate::MouseButton::Left),
		mods: Mods::EMPTY,
		col,
		row,
		x: 0,
		y: 0,
	}
}

/// A program that puts its terminal in raw mode and echoes, `cat -v` style,
/// everything the terminal writes to it; `setup` runs after `stty`. Prints
/// `GO` once the terminal is raw and `cat` is about to run, which is the point
/// from which input reaches it verbatim.
fn echo_back(setup: &str, cols: u16) -> Terminal {
	let script = format!("stty raw -echo; {setup} printf 'GO\\n'; exec cat -v");
	Terminal::spawn_command(
		"/bin/sh",
		&["-c", &script],
		&std::env::temp_dir(),
		cols,
		8,
		stencil_thread::Wake::Noop,
	)
	.expect("spawn /bin/sh")
}

/// Waits until an [`echo_back`] program is ready to echo.
fn ready(term: &mut Terminal) {
	assert!(wait_for_text(term, "GO", Duration::from_secs(10)), "{}", screen_text(term));
}

#[test]
fn line_editing_erases_whole_utf8_characters() {
	let script = "stty -echo; printf 'GO\\n'; read l; printf 'LINE[%s]\\n' \"$l\"";
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", script],
		&std::env::temp_dir(),
		80,
		8,
		stencil_thread::Wake::Noop,
	)
	.expect("spawn /bin/sh");
	ready(&mut term);
	term.paste("é\x7f\n", Vec::new());
	assert!(wait_for_text(&mut term, "LINE[", Duration::from_secs(10)), "{}", screen_text(&term));
	let text = screen_text(&term);
	assert!(text.contains("LINE[]"), "{text}");
}

#[test]
fn program_output_reaches_the_screen_and_exit_is_reported() {
	let dir = std::env::temp_dir();
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", "printf 'hello\\n'"],
		&dir,
		40,
		5,
		stencil_thread::Wake::Noop,
	)
	.unwrap();
	assert!(wait_for_text(&mut term, "hello", Duration::from_secs(10)));
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| term.exit_status().is_some()));
	assert_eq!(term.exit_status(), Some(0));
}

/// A program that exited before its last output was read tells its exit
/// only once that output is on the screen, so a host that waits for the
/// exit and then reads the screen sees what it printed. Linux keeps a
/// hung-up pseudoterminal's unread output (macOS drops it).
#[cfg(target_os = "linux")]
#[test]
fn an_exit_is_told_after_the_output_written_before_it() {
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", "read x; printf 'last-words'"],
		&std::env::temp_dir(),
		40,
		5,
		stencil_thread::Wake::Noop,
	)
	.expect("spawn /bin/sh");
	term.stop_reading();
	term.write(b"\n");
	let pid = libc::id_t::try_from(term.child_pid().expect("a child")).expect("a pid");
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		// SAFETY: zero is valid for `siginfo_t`.
		let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
		// SAFETY: `info` is writable; WNOWAIT leaves the child to the
		// terminal to reap.
		let probed = unsafe {
			libc::waitid(
				libc::P_PID,
				pid,
				&raw mut info,
				libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
			)
		};
		assert_eq!(probed, 0, "{}", std::io::Error::last_os_error());
		// SAFETY: `waitid` filled a child-status record or left it zero.
		if unsafe { info.si_pid() } != 0 {
			break;
		}
		assert!(Instant::now() < deadline, "the program exits");
		thread::sleep(Duration::from_millis(5));
	}
	assert_eq!(term.exit_status(), None, "exited, its output unread");
	term.resume_reading().expect("reads again");
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| term.exit_status().is_some()));
	assert!(screen_text(&term).contains("last-words"), "{}", screen_text(&term));
	assert_eq!(term.exit_status(), Some(0));
}

#[test]
fn a_program_exiting_after_pty_eof_wakes_the_terminal_again() {
	use std::process::{Command, Stdio};

	let (master, slave) = spawn::open(80, 5).expect("a PTY");
	// The slave is only stdout, not the shell's controlling terminal.
	// Closing it produces EOF while the shell waits on a separate pipe.
	let mut child = Command::new("/bin/sh")
		.args(["-c", "exec >/dev/null; read line; exit 23"])
		.stdin(Stdio::piped())
		.stdout(Stdio::from(slave))
		.stderr(Stdio::null())
		.spawn()
		.expect("a shell");
	let gate = child.stdin.take().expect("the shell's input");
	let (wake, wakes) = flume::unbounded();
	let mut term = Terminal::adopt(
		master,
		child.id(),
		None,
		Screen::new(80, 5),
		stencil_thread::Wake::Channel(wake),
	)
	.expect("a shell");
	let deadline = Instant::now() + Duration::from_secs(10);
	while !term.output_closed() {
		wakes.recv_deadline(deadline).expect("the PTY closes");
	}
	assert_eq!(term.exit_status(), None, "EOF is not the child's exit");
	while wakes.try_recv().is_ok() {}
	drop(gate);
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		wakes
			.recv_deadline(deadline)
			.expect("the child exits without more output");
		if let Some(status) = term.exit_status() {
			assert_eq!(status, 23);
			break;
		}
	}
	// The terminal reaped the shell; this only releases the handle.
	let _ = child.wait();
}

#[test]
fn adoption_requires_a_positive_process_id() {
	let (master, _slave) = spawn::open(80, 5).expect("a PTY");
	// With an already-known status even a broken implementation that
	// accepted zero cannot signal or wait for this test's process group.
	let adopted =
		Terminal::adopt(master, 0, Some(0), Screen::new(80, 5), stencil_thread::Wake::Noop);
	assert!(matches!(adopted, Err(TermError::Io(_))));
}

#[test]
fn an_adopted_program_runs_on_with_its_input_output_size_and_exit() {
	let dir = std::env::temp_dir();
	let script = "stty raw -echo; printf 'GO\\n'; head -c 2; stty size; exit 3";
	let mut first = Terminal::spawn_with(
		SpawnOptions {
			program:           "/bin/sh",
			args:              &["-c", script],
			launcher:          &[],
			cwd:               &dir,
			cols:              40,
			rows:              8,
			config:            Config::default(),
			shell_integration: ShellIntegration::Disabled,
			base_env:          None,
			env:               &[],
			resume:            false,
		},
		stencil_thread::Wake::Noop,
	)
	.expect("spawn /bin/sh");
	assert!(wait_for_text(&mut first, "GO", Duration::from_secs(10)), "{}", screen_text(&first));
	let mut term = hand_over(first, Screen::new(40, 8));
	term.resize(50, 9);
	term.write(b"hi");
	assert!(wait_for_text(&mut term, "9 50", Duration::from_secs(10)), "{}", screen_text(&term));
	assert!(screen_text(&term).contains("hi"), "{}", screen_text(&term));
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| term.exit_status().is_some()));
	assert_eq!(term.exit_status(), Some(3));
}

/// A program another process started (a session daemon handing its
/// programs to a new process) is no child of the one adopting it: it runs
/// on while the system has it, and once it is gone it ends with 0, its
/// status told to its parent alone.
#[test]
fn a_handed_over_program_of_another_process_ends_once_it_is_gone() {
	use std::process::{Command, Stdio};

	let dir = std::env::temp_dir().join(format!("stencil-handed-over-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(&dir).expect("a fixture directory");
	let (gate, pid_file) = (dir.join("gate"), dir.join("pid"));
	fifo(&gate);
	let (master, slave) = spawn::open(80, 5).expect("a PTY");
	// The outer shell starts the program (holding the PTY until the gate
	// opens) and exits: the program is its, not this process's.
	let started = Command::new("/bin/sh")
		.args(["-c", "(exec sh -c 'read x <\"$1\"; exit 23' sh \"$1\") & echo $! >\"$2\""])
		.args(["sh", &gate.to_string_lossy(), &pid_file.to_string_lossy()])
		.stdin(Stdio::null())
		.stdout(Stdio::from(slave))
		.status()
		.expect("the outer shell");
	assert!(started.success());
	let pid: u32 = std::fs::read_to_string(&pid_file)
		.expect("the program's pid")
		.trim()
		.parse()
		.expect("a pid");
	let (wake, wakes) = flume::unbounded();
	let mut term =
		Terminal::adopt(master, pid, None, Screen::new(80, 5), stencil_thread::Wake::Channel(wake))
			.expect("adopts");
	thread::sleep(Duration::from_millis(100));
	assert_eq!(term.exit_status(), None, "it runs on");
	std::fs::write(&gate, b"go\n").expect("opens the gate");
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		wakes
			.recv_deadline(deadline)
			.expect("its end wakes the terminal");
		if let Some(status) = term.exit_status() {
			assert_eq!(status, 0, "its own status (23) is its parent's to hear");
			break;
		}
	}
	let _ = std::fs::remove_dir_all(&dir);
}

/// Makes a named pipe at `path`: a command that reads it runs until the test
/// writes it, however long the test takes to look.
fn fifo(path: &Path) {
	let made = std::process::Command::new("mkfifo")
		.arg(path)
		.status()
		.expect("runs mkfifo");
	assert!(made.success(), "mkfifo {}", path.display());
}

/// What a daemon's upgrade does with `first`: stops its reader, leaves it
/// without hanging up on its program (as `exec` does) and adopts the
/// program again showing `screen`.
fn hand_over(mut first: Terminal, screen: Screen) -> Terminal {
	use std::os::fd::{FromRawFd as _, OwnedFd};

	first.stop_reading();
	let fd = first.pty_fd().expect("a pseudoterminal");
	let pid = first.child_pid().expect("a process");
	// SAFETY: duplicates an open descriptor into a fresh one this test owns.
	let master = unsafe { OwnedFd::from_raw_fd(libc::dup(fd)) };
	std::mem::forget(first);
	Terminal::adopt(master, pid, None, screen, stencil_thread::Wake::Noop).expect("adopts")
}

#[test]
fn stopping_the_reader_loses_none_of_the_output() {
	const LINES: usize = 180_000;
	let script = format!("stty raw -echo; seq 1 {LINES}; printf END; exec cat");
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", &script],
		&std::env::temp_dir(),
		40,
		5,
		stencil_thread::Wake::Noop,
	)
	.expect("spawn /bin/sh");
	let mut tee = raw_tee();
	// Stopped mid-stream: what it read is queued, the rest still in the
	// pseudoterminal for when it reads on.
	for _ in 0..5 {
		thread::sleep(Duration::from_millis(2));
		term.stop_reading();
		term.pump_tee(&mut tee);
		term.resume_reading().expect("reads on");
	}
	term.stop_reading();
	term.pump_tee(&mut tee);
	// And handed over: the next owner reads what is left.
	let mut term = hand_over(term, Screen::new(40, 5));
	let deadline = Instant::now() + Duration::from_secs(60);
	while !raw(&tee).ends_with(b"END") {
		assert!(Instant::now() < deadline, "{} bytes", tee.parsed);
		thread::sleep(Duration::from_millis(5));
		term.pump_tee(&mut tee);
	}
	let out = tee.raw.unwrap_or_default();
	let mut expected = String::new();
	for n in 1..=LINES {
		writeln!(expected, "{n}").expect("formats");
	}
	expected.push_str("END");
	let got = String::from_utf8_lossy(&out).replace('\r', "");
	let at = got
		.bytes()
		.zip(expected.bytes())
		.take_while(|(a, b)| a == b)
		.count();
	assert!(
		got == expected,
		"{} bytes, differ at {at}: {:?} vs {:?}",
		out.len(),
		&got[at.saturating_sub(20)..(at + 20).min(got.len())],
		&expected[at.saturating_sub(20)..(at + 20).min(expected.len())]
	);
}

#[test]
fn a_flood_nobody_parses_stays_bounded_and_finishes_once_parsed() {
	const TOTAL: usize = 8 << 20;
	let script = format!("stty raw -echo; head -c {TOTAL} /dev/zero | tr '\\0' x");
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", &script],
		&std::env::temp_dir(),
		80,
		5,
		stencil_thread::Wake::Noop,
	)
	.expect("spawn /bin/sh");
	let deadline = Instant::now() + Duration::from_secs(10);
	let Backend::Pty(local) = &term.backend else {
		panic!("expected a local PTY")
	};
	while local.out().queued() < reader::QUEUE_CAP {
		assert!(Instant::now() < deadline, "{} bytes queued", local.out().queued());
		thread::sleep(Duration::from_millis(10));
	}
	thread::sleep(Duration::from_millis(200));
	let queued = local.out().queued();
	assert!(queued <= reader::QUEUE_CAP + reader::BATCH, "{queued} bytes queued");
	assert_eq!(term.exit_status(), None, "the program is held back");
	let mut tee = raw_tee();
	let deadline = Instant::now() + Duration::from_secs(20);
	while !term.output_closed() || term.exit_status().is_none() {
		assert!(Instant::now() < deadline, "{} bytes parsed", tee.parsed);
		term.pump_tee(&mut tee);
		thread::sleep(Duration::from_millis(1));
	}
	term.pump_tee(&mut tee);
	assert_eq!(tee.parsed, TOTAL);
	assert_eq!(raw(&tee).len(), TOTAL);
	assert!(raw(&tee).iter().all(|&b| b == b'x'));
	assert_eq!(term.exit_status(), Some(0));
}

#[test]
fn input_larger_than_the_programs_queue_arrives_whole_and_in_order() {
	let script = "stty raw -echo; printf 'GO\\n'; exec cat";
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", script],
		&std::env::temp_dir(),
		80,
		8,
		stencil_thread::Wake::Noop,
	)
	.expect("spawn /bin/sh");
	ready(&mut term);
	let input: Vec<u8> = (0..1 << 19).map(|i: u32| b'a' + (i % 26) as u8).collect();
	term.write(&input);
	let mut tee = raw_tee();
	let deadline = Instant::now() + Duration::from_secs(30);
	while raw(&tee).len() < input.len() {
		assert!(Instant::now() < deadline, "{} of {} bytes", raw(&tee).len(), input.len());
		term.pump_tee(&mut tee);
		thread::sleep(Duration::from_millis(1));
	}
	assert!(raw(&tee) == input.as_slice(), "{} bytes, out of order", raw(&tee).len());
}

#[test]
fn a_key_overtakes_a_clipboard_answer_the_program_has_no_room_for() {
	let script = "stty raw -echo; printf 'GO\\n'; sleep 1; exec cat";
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", script],
		&std::env::temp_dir(),
		80,
		8,
		stencil_thread::Wake::Noop,
	)
	.expect("spawn /bin/sh");
	ready(&mut term);
	// A multi-megabyte answer to a program that is not reading: most of it
	// waits for room.
	let packet = [b"\x1b]P".as_slice(), &[b'x'; 8192], b"\x1b\\"].concat();
	let count = 256;
	term.send_bulk(vec![packet.clone(); count]);
	term.write(b"Z");
	let total = packet.len() * count + 1;
	let mut tee = raw_tee();
	let deadline = Instant::now() + Duration::from_secs(30);
	while raw(&tee).len() < total {
		assert!(Instant::now() < deadline, "{} of {total} bytes", raw(&tee).len());
		term.pump_tee(&mut tee);
		thread::sleep(Duration::from_millis(1));
	}
	let out = raw(&tee);
	let key = out
		.iter()
		.position(|&b| b == b'Z')
		.expect("the key arrives");
	// It waits for the packet the program's queue cut into, not for the rest.
	assert!(key < packet.len() * 8, "the key came after {key} of {total} bytes");
	// Every packet arrives whole around it.
	let mut packets = out.to_vec();
	packets.remove(key);
	assert!(packets == packet.repeat(count), "the packets arrived split or out of order");
}

#[test]
fn a_program_starts_with_the_open_file_limit_this_process_inherited() {
	let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
	// SAFETY: getrlimit fills the struct the pointer names.
	assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) }, 0);
	let inherited = limit.rlim_cur.min(256);
	limit.rlim_cur = inherited;
	// SAFETY: lowers this test process's own soft limit.
	assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) }, 0);
	stencil_os::open_files::raise();
	let script = "printf 'LIMIT[%s]\\n' \"$(ulimit -n)\"";
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", script],
		&std::env::temp_dir(),
		40,
		5,
		stencil_thread::Wake::Noop,
	)
	.expect("spawn /bin/sh");
	let expected = format!("LIMIT[{inherited}]");
	assert!(wait_for_text(&mut term, &expected, Duration::from_secs(10)), "{}", screen_text(&term));
}

#[test]
fn a_program_inherits_no_descriptor_but_its_terminal() {
	use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};

	// Left open across `exec`, as a library may leave one. Allocate a fresh
	// slot so parallel tests can hold their own descriptors.
	let null = std::fs::File::open("/dev/null").expect("open /dev/null");
	// SAFETY: `null` is open and F_DUPFD returns a fresh descriptor.
	let fd = unsafe { libc::fcntl(null.as_raw_fd(), libc::F_DUPFD, 64) };
	assert!(fd >= 64, "F_DUPFD: {}", std::io::Error::last_os_error());
	let script = format!(
		"if [ -e /dev/fd/{fd} ]; then echo LEAKED; elif [ -t 0 ] && [ -t 1 ] && [ -t 2 ]; then echo \
		 READY; else echo NOTTY; fi"
	);
	let started = Terminal::spawn_command(
		"/bin/sh",
		&["-c", &script],
		&std::env::temp_dir(),
		40,
		5,
		stencil_thread::Wake::Noop,
	);
	// SAFETY: checks whether the descriptor we opened is still ours after
	// spawning.
	assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, 0, "parent lost descriptor {fd}");
	// SAFETY: F_DUPFD returned a fresh descriptor and it is still open.
	let _held = unsafe { OwnedFd::from_raw_fd(fd) };
	let mut term = started.expect("spawn /bin/sh");
	let answered = wait_until(&mut term, Duration::from_secs(10), |term| {
		let text = screen_text(term);
		["READY", "LEAKED", "NOTTY"]
			.iter()
			.any(|word| text.contains(word))
	});
	assert!(answered && screen_text(&term).contains("READY"), "{}", screen_text(&term));
}

#[test]
fn a_program_that_cannot_start_is_an_error() {
	// Failing in the child, at `exec`, and before it, in the search of `PATH`.
	for program in ["/nonexistent/program", "no-such-program-anywhere"] {
		let started = Terminal::spawn_command(
			program,
			&[],
			&std::env::temp_dir(),
			40,
			5,
			stencil_thread::Wake::Noop,
		);
		assert!(matches!(started, Err(TermError::Spawn { .. })), "{program}: {started:?}");
	}
}

#[test]
fn a_program_whose_directory_is_gone_starts_at_home() {
	let home = PathBuf::from(std::env::var("HOME").expect("HOME"));
	let home = home.canonicalize().unwrap_or(home);
	let script = "printf 'PWD[%s]\\n' \"$(pwd -P)\"";
	let gone = Path::new("/nonexistent-directory");
	let mut term =
		Terminal::spawn_command("/bin/sh", &["-c", script], gone, 200, 5, stencil_thread::Wake::Noop)
			.expect("spawn");
	let expected = format!("PWD[{}]", home.display());
	assert!(wait_for_text(&mut term, &expected, Duration::from_secs(10)), "{}", screen_text(&term));
}

#[cfg(target_os = "linux")]
#[test]
fn a_program_inherits_no_descriptor_when_linux_close_range_is_limited() {
	for flags_only in [true, false] {
		// A seccomp filter applies to this thread and the processes it
		// starts, not to other tests. It cannot be removed from the thread.
		stencil_thread::Builder::new("seccomp-close-range", stencil_thread::Qos::User)
			.spawn(move || {
				let insn = |code: u32, jt, jf, k| libc::sock_filter { code: code as u16, jt, jf, k };
				let load = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
				let equal = libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K;
				let ret = libc::BPF_RET | libc::BPF_K;
				let errno = if flags_only {
					libc::EINVAL
				} else {
					libc::ENOSYS
				};
				// struct seccomp_data: syscall number at 0, args[2] at 32.
				// `close_range` reads only the low word of the flags argument.
				let flags_offset = if cfg!(target_endian = "little") {
					32
				} else {
					36
				};
				let mut filter = [
					insn(load, 0, 0, 0),
					insn(equal, 0, 3, libc::SYS_close_range as u32),
					insn(load, 0, 0, flags_offset),
					insn(equal, u8::from(flags_only), 0, 0),
					insn(ret, 0, 0, libc::SECCOMP_RET_ERRNO | errno as u32),
					insn(ret, 0, 0, libc::SECCOMP_RET_ALLOW),
				];
				let program = libc::sock_fprog {
					len:    u16::try_from(filter.len()).unwrap(),
					filter: filter.as_mut_ptr(),
				};
				// SAFETY: both prctl calls affect only this thread; `program`
				// names a live filter that PR_SET_SECCOMP copies.
				unsafe {
					let zero: libc::c_ulong = 0;
					assert_eq!(
						libc::prctl(libc::PR_SET_NO_NEW_PRIVS, zero + 1, zero, zero, zero),
						0,
						"PR_SET_NO_NEW_PRIVS: {}",
						std::io::Error::last_os_error(),
					);
					assert_eq!(
						libc::prctl(
							libc::PR_SET_SECCOMP,
							libc::c_ulong::from(libc::SECCOMP_MODE_FILTER),
							&raw const program,
							zero,
							zero,
						),
						0,
						"PR_SET_SECCOMP: {}",
						std::io::Error::last_os_error(),
					);
				}
				a_program_inherits_no_descriptor_but_its_terminal();
			})
			.expect("spawn")
			.join()
			.unwrap();
	}
}

#[test]
fn a_clear_reaches_mirrors_after_the_output_before_it() {
	let dir = std::env::temp_dir();
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", "seq 1 30; exec cat"],
		&dir,
		20,
		5,
		stencil_thread::Wake::Noop,
	)
	.unwrap();
	let mut mirror = Screen::new(20, 5);
	let mut tee = Tee { imageless: Some(Vec::new()), ..Tee::default() };
	let deadline = Instant::now() + Duration::from_secs(10);
	while !screen_text(&term).contains("30") {
		assert!(Instant::now() < deadline, "{}", screen_text(&term));
		term.pump_tee(&mut tee);
		thread::sleep(Duration::from_millis(20));
	}
	assert!(term.screen().history_len() > 0);
	term.clear();
	term.pump_tee(&mut tee);
	mirror.feed(tee.imageless.as_deref().unwrap_or_default());
	for screen in [term.screen(), &mirror] {
		assert_eq!(screen.history_len(), 0);
		let text: String = (0..5)
			.flat_map(|row| screen.runs(row))
			.map(|run| run.text)
			.collect();
		assert!(!text.contains("30"), "{text}");
	}
}

#[test]
fn written_input_runs_in_the_shell() {
	let dir = std::env::temp_dir();
	let mut term =
		Terminal::spawn_command("/bin/sh", &[], &dir, 60, 10, stencil_thread::Wake::Noop).unwrap();
	// Where /bin/sh is bash, an interactive one saves its history to the
	// user's ~/.bash_history when it exits: keep it in memory.
	term.write(b"unset HISTFILE; echo example-$((40 + 2))\n");
	assert!(wait_for_text(&mut term, "example-42", Duration::from_secs(10)));
	term.resize(30, 4);
	assert_eq!((term.screen().cols(), term.screen().rows()), (30, 4));
}

#[test]
fn child_gets_kitty_environment() {
	let dir = std::env::temp_dir();
	// The braces in the script are shell parameter expansion, not a format
	// argument.
	#[expect(
		clippy::literal_string_with_formatting_args,
		reason = "`${TERMINFO:+set}` is shell syntax, not a format argument"
	)]
	let script = "printf 'TERM=%s\\nCOLORTERM=%s\\nTERMINFO=%s\\nTERMINFO_X=%s\\nWINDOW=%s\\n' \
	              \"$TERM\" \"$COLORTERM\" \"$TERMINFO\" \"${TERMINFO:+set}\" \"$KITTY_WINDOW_ID\"";
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", script],
		&dir,
		200,
		10,
		stencil_thread::Wake::Noop,
	)
	.expect("spawn /bin/sh");
	assert!(wait_for_text(&mut term, "WINDOW=", Duration::from_secs(10)));
	let text = screen_text(&term);
	assert!(text.contains("TERM=xterm-kitty"), "{text}");
	assert!(!text.contains("xterm-256color"), "{text}");
	assert!(text.contains("COLORTERM=truecolor"), "{text}");
	let terminfo = terminfo_dir().expect("the terminfo entry is installed");
	assert!(text.contains(&format!("TERMINFO={}", terminfo.display())), "{text}");
	assert!(text.contains("TERMINFO_X=set"), "{text}");
	let window = text
		.lines()
		.find_map(|line| line.strip_prefix("WINDOW="))
		.expect("a WINDOW line");
	assert!(window.trim().parse::<u64>().is_ok_and(|id| id > 0), "{text}");
}

#[test]
fn a_named_host_sets_term_program() {
	let dir = std::env::temp_dir();
	let script = "printf 'PROGRAM=%s/%s.\\n' \"$TERM_PROGRAM\" \"$TERM_PROGRAM_VERSION\"";
	let config = Config {
		term_program: Some(crate::TermProgram { name: "tern".into(), version: "0.1.0".into() }),
		..Config::default()
	};
	let options = SpawnOptions {
		program: "/bin/sh",
		args: &["-c", script],
		launcher: &[],
		cwd: &dir,
		cols: 80,
		rows: 5,
		config,
		shell_integration: ShellIntegration::Disabled,
		base_env: None,
		env: &[],
		resume: false,
	};
	let mut term = Terminal::spawn_with(options, stencil_thread::Wake::Noop).expect("spawn /bin/sh");
	assert!(
		wait_for_text(&mut term, "PROGRAM=tern/0.1.0.", Duration::from_secs(10)),
		"{}",
		screen_text(&term)
	);
}

/// A program that asks for the surface `hello` in raw mode and prints
/// whether the reply came before the DA1 answer; it never gets other input.
const HELLO_PROBE: &str = "stty raw -echo; printf \
                           '\\033_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"probe\"}\\033\\\\\\\
                           033[c'; reply=$(dd bs=1 count=8 2>/dev/null); stty sane; case \
                           \"$reply\" in *'tsp;r;'*) echo \"HELLO-OK $TERM_PROGRAM\" ;; *) echo \
                           NO-HELLO ;; esac";

#[test]
fn the_hello_reply_reaches_the_program_without_further_input() {
	let dir = std::env::temp_dir();
	let config = Config {
		surfaces: true,
		term_program: Some(crate::TermProgram { name: "tern".into(), version: "0.1.0".into() }),
		..Config::default()
	};
	let options = SpawnOptions {
		program: "/bin/sh",
		args: &["-c", HELLO_PROBE],
		launcher: &[],
		cwd: &dir,
		cols: 80,
		rows: 5,
		config,
		shell_integration: ShellIntegration::Disabled,
		base_env: None,
		env: &[],
		resume: false,
	};
	let mut term = Terminal::spawn_with(options, stencil_thread::Wake::Noop).expect("spawn /bin/sh");
	// Only pumps, as the UI loop does: nothing is ever written to the program.
	assert!(
		wait_until(&mut term, Duration::from_secs(10), |t| screen_text(t).contains("HELLO")),
		"the program never heard back: {}",
		screen_text(&term)
	);
	assert!(screen_text(&term).contains("HELLO-OK tern"), "{}", screen_text(&term));
}

#[test]
fn purged_shell_integration_is_written_again() {
	// macOS purges ~/Library/Caches while the terminal runs: the next spawn
	// must find the scripts again, or zsh reads a `ZDOTDIR` that is gone.
	let dir = std::env::temp_dir().join(format!("stencil-pty-purged-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	let scripts = |dir: &Path| {
		CacheFiles::new(
			"shell integration",
			Some(dir.to_path_buf()),
			shell::installed,
			shell::install,
		)
	};
	let files = scripts(&dir);
	assert_eq!(files.dir(), Some(dir.as_path()));
	assert!(shell::installed(&dir));
	std::fs::remove_dir_all(dir.join("zsh")).expect("purge one shell");
	assert_eq!(files.dir(), Some(dir.as_path()));
	assert!(shell::installed(&dir), "a missing script was not written again");
	std::fs::remove_dir_all(&dir).expect("purge everything");
	assert_eq!(files.dir(), Some(dir.as_path()));
	assert!(shell::installed(&dir), "the purged directory was not written again");
	// Where nothing can be written there is no directory, and so no integration.
	let blocked = dir.join("file");
	std::fs::write(&blocked, "").expect("write file");
	assert_eq!(scripts(&blocked.join("sub")).dir(), None);
	let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn terminfo_entry_resolves_with_infocmp() {
	let dir = terminfo_dir().expect("the terminfo entry is installed");
	assert!(dir.join("x").join("xterm-kitty").is_file());
	if std::process::Command::new("infocmp")
		.arg("-V")
		.output()
		.is_err()
	{
		return; // ncurses is not installed, nothing to check against
	}
	let out = std::process::Command::new("infocmp")
		.env("TERMINFO", dir)
		.arg("xterm-kitty")
		.output()
		.expect("run infocmp");
	assert!(
		out.status.success(),
		"infocmp could not read the entry: {}",
		String::from_utf8_lossy(&out.stderr)
	);
}

#[test]
fn key_encoding_follows_the_programs_flags() {
	let mut term = echo_back("printf '\\033[>1u';", 80);
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| term.screen().key_flags() == 1));
	assert!(term.key(&escape()));
	assert!(wait_for_text(&mut term, "^[[27u", Duration::from_secs(10)), "{}", screen_text(&term));
}

#[test]
fn key_encoding_is_legacy_without_flags() {
	let mut term = echo_back("", 80);
	ready(&mut term);
	assert!(term.key(&escape()));
	assert!(wait_for_text(&mut term, "^[", Duration::from_secs(10)));
	let text = screen_text(&term);
	assert!(!text.contains("27u"), "the key protocol was used without its flags: {text}");
}

#[test]
fn mouse_reports_reach_the_program() {
	let mut term = echo_back("printf '\\033[?1000;1006h';", 80);
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| term.screen().mouse_encoding()
		== crate::mouse::MouseEncoding::Sgr));
	assert!(term.mouse(&press(3, 2)));
	assert!(
		wait_for_text(&mut term, "^[[<0;4;3M", Duration::from_secs(10)),
		"{}",
		screen_text(&term)
	);
}

#[test]
fn mouse_is_not_consumed_when_the_program_does_not_track() {
	let mut term = echo_back("", 80);
	ready(&mut term);
	assert!(!term.mouse(&press(3, 2)));
}

#[test]
fn handover_defers_keys_and_paste_but_not_terminal_reports() {
	struct Queue(flume::Sender<Vec<u8>>);
	impl DeferredInput for Queue {
		fn write(&mut self, bytes: &[u8]) {
			self.0.send(bytes.to_vec()).unwrap();
		}

		fn paste(&mut self, text: &str, flavors: Vec<(String, Vec<u8>)>) {
			assert_eq!(flavors, [("image/png".to_owned(), vec![7, 8])]);
			self.0.send(text.as_bytes().to_vec()).unwrap();
		}
	}

	let mut screen = Screen::with_config(80, 24, Config::default());
	screen.feed(b"\x1b[?1004h");
	let mut term = Terminal::remote(screen, Silent, &Inbox::new());
	let (tx, rx) = flume::unbounded();
	term.defer_input(Some(Box::new(Queue(tx))));
	term.write(b"first");
	assert!(term.focus(true));
	term.paste("middle", vec![("image/png".into(), vec![7, 8])]);
	assert!(term.key(&escape()));
	term.defer_input(None);
	term.write(b"live");
	assert_eq!(rx.try_iter().collect::<Vec<_>>(), [b"first".as_slice(), b"middle", b"\x1b"]);
}

#[test]
fn focus_reports_are_edge_triggered() {
	let mut term = echo_back("printf '\\033[?1004h';", 80);
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| term.screen().focus_events()));
	assert!(term.focus(true));
	assert!(!term.focus(true), "focus-in was reported twice");
	assert!(term.focus(false));
	assert!(wait_for_text(&mut term, "^[[I^[[O", Duration::from_secs(10)), "{}", screen_text(&term));
}

#[test]
fn a_focus_report_leaves_a_scrolled_back_view_where_it_is() {
	// Windows' ConPTY turns mode 1004 on in every pane: switching windows
	// must not take a reader back to the live end as typing does.
	let mut term = echo_back("printf '\\033[?1004h'; seq 1 40;", 80);
	ready(&mut term);
	assert!(term.screen().focus_events());
	term.scroll(5);
	assert_eq!(term.screen().display_offset(), 5);
	assert!(term.focus(true));
	assert!(term.focus(false));
	assert_eq!(term.screen().display_offset(), 5, "a focus report scrolled the view");
}

#[test]
fn visibility_reports_follow_mode_2033() {
	let mut term = echo_back("printf '\\033[?2033h';", 80);
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| term
		.screen()
		.visibility_reports()));
	term.set_visible(true);
	assert!(
		wait_for_text(&mut term, "^[[?999;1n", Duration::from_secs(10)),
		"{}",
		screen_text(&term)
	);
	term.set_visible(false);
	assert!(
		wait_for_text(&mut term, "^[[?999;2n", Duration::from_secs(10)),
		"{}",
		screen_text(&term)
	);
}

#[test]
fn paste_is_bracketed_when_the_program_asks() {
	let mut term = echo_back("printf '\\033[?2004h';", 80);
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| term.screen().bracketed_paste()));
	term.paste("hi", vec![(String::from("image/png"), vec![0x89])]);
	assert!(
		wait_for_text(&mut term, "^[[200~hi^[[201~", Duration::from_secs(10)),
		"{}",
		screen_text(&term)
	);
}

#[test]
fn a_pasted_host_event_is_text_and_arrives_whole() {
	let mut term = echo_back("printf 'ready';", 80);
	assert!(wait_for_text(&mut term, "ready", Duration::from_secs(10)));
	term.paste("a\x1b_tsp;e;{\"ev\":\"ack\",\"sf\":\"s:1\"}\x1b\\b", Vec::new());
	assert!(
		wait_for_text(&mut term, "{\"ev\":\"ack\",\"sf\":\"s:1\"}", Duration::from_secs(10)),
		"{}",
		screen_text(&term)
	);
}

#[test]
fn paste_announces_an_event_in_mode_5522() {
	let mut term = echo_back("printf '\\033[?5522h';", 80);
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| term.screen().paste_events()));
	// Spaces and `!` never occur in the base64 of the event's random password.
	term.paste("hi there!", Vec::new());
	assert!(
		wait_for_text(&mut term, "5522;type=read:status=OK", Duration::from_secs(10)),
		"{}",
		screen_text(&term)
	);
	assert!(
		!screen_text(&term).contains("hi there!"),
		"the pasted text was sent instead of the event: {}",
		screen_text(&term)
	);
}

#[test]
fn a_paste_event_offers_the_clipboards_other_flavors() {
	let png = (String::from("image/png"), vec![0x89, b'P']);
	let plain = |text: &str| (String::from("text/plain"), text.as_bytes().to_vec());
	assert_eq!(paste_data("hi", vec![png.clone()]), [plain("hi"), png.clone()]);
	// An image alone is no empty text; nothing at all still is one.
	assert_eq!(paste_data("", vec![png.clone()]), [png]);
	assert_eq!(paste_data("", Vec::new()), [plain("")]);
}

#[test]
fn synchronized_updates_hold_the_draw_and_time_out() {
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", "printf '\\033[?2026hhidden\\n'; sleep 30"],
		&std::env::temp_dir(),
		40,
		5,
		stencil_thread::Wake::Noop,
	)
	.unwrap();
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| term.screen().synchronized()));
	// Parsed but not drawn: renderers get the frame before it, and nothing new.
	assert!(screen_text(&term).contains("hidden"));
	let shown = term.screen().shown();
	assert!((0..5).all(|row| {
		shown
			.runs(row)
			.iter()
			.all(|run| !run.text.contains("hidden"))
	}));
	let (frame, start) = term.held_update.expect("a held update");
	assert_eq!(term.sync_deadline(), Some(start + SYNC_TIMEOUT));
	term.held_update = Some((
		frame,
		Instant::now()
			.checked_sub(SYNC_TIMEOUT)
			.expect("a past instant"),
	));
	assert!(term.pump(), "the synchronized update never timed out");
	assert!(!term.screen().synchronized());
	assert_eq!(term.sync_deadline(), None, "an ended update keeps no deadline");
}

#[test]
fn termios_signal_mode_signals_the_foreground_group() {
	let script = "printf '\\033[?19997h'; trap 'printf \"GOT-INT\\n\"' INT; printf 'READY\\n'; \
	              while true; do sleep 1; done";
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", script],
		&std::env::temp_dir(),
		40,
		5,
		stencil_thread::Wake::Noop,
	)
	.unwrap();
	assert!(wait_for_text(&mut term, "READY", Duration::from_secs(10)));
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| term.screen().termios_signals()));
	assert!(term.key(&ctrl('c')));
	assert!(wait_for_text(&mut term, "GOT-INT", Duration::from_secs(10)), "{}", screen_text(&term));
	// The byte itself must not reach the program: the terminal produced the
	// signal instead of letting the line discipline see `^C`.
	assert!(!screen_text(&term).contains("^C"), "{}", screen_text(&term));
}

#[test]
fn only_line_and_sudo_reads_without_echo_are_password_prompts() {
	// Each step prints its name once its modes are set, then waits for a line
	// (raw: a byte) before the next.
	// SUDO is sudo's half-cooked password read; PYREPL, LIBEDIT, ZLE and
	// FISH are those line editors at a prompt, the same but for OPOST,
	// INLCR, IEXTEN or ICRNL.
	let script = "printf 'ECHOING\\n'; read l; stty -echo; printf 'HIDDEN\\n'; read l; stty \
	              -icanon -iexten isig; printf 'SUDO\\n'; head -c 1 >/dev/null; stty -opost; \
	              printf 'PYREPL\\r\\n'; head -c 1 >/dev/null; stty opost inlcr; printf \
	              'LIBEDIT\\n'; head -c 1 >/dev/null; stty -inlcr iexten; printf 'ZLE\\n'; head -c \
	              1 >/dev/null; stty -iexten -icrnl; printf 'FISH\\n'; head -c 1 >/dev/null; stty \
	              raw; printf 'RAW\\n'; head -c 1 >/dev/null; stty sane; printf 'SANE\\n'; read l";
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", script],
		&std::env::temp_dir(),
		40,
		8,
		stencil_thread::Wake::Noop,
	)
	.unwrap();
	let step = |term: &mut Terminal, name: &str| {
		assert!(wait_for_text(term, name, Duration::from_secs(10)), "{}", screen_text(term));
		term.password_input()
	};
	assert!(!step(&mut term, "ECHOING"));
	term.write(b"\r");
	assert!(step(&mut term, "HIDDEN"));
	term.write(b"\r");
	assert!(step(&mut term, "SUDO"));
	term.write(b"x");
	assert!(!step(&mut term, "PYREPL"));
	term.write(b"x");
	assert!(!step(&mut term, "LIBEDIT"));
	term.write(b"x");
	assert!(!step(&mut term, "ZLE"));
	term.write(b"x");
	assert!(!step(&mut term, "FISH"));
	term.write(b"x");
	// A full-screen program reads raw without echo too.
	assert!(!step(&mut term, "RAW"));
	term.write(b"x");
	assert!(!step(&mut term, "SANE"));
}

#[test]
fn a_burst_is_asked_about_a_password_once_its_output_stops() {
	// Back-to-back APC strings (as kitty image chunks come) of 200 KiB, 4 MiB
	// in all, then a password prompt.
	const STRINGS: usize = 20;
	let string = r"printf '\033_X'; head -c 204800 /dev/zero | tr '\0' A; printf '\033\\'";
	let burst = format!("i=0; while [ $i -lt {STRINGS} ]; do {string}; i=$((i+1)); done");
	let script = format!("{burst}; stty -echo; printf PW; read l");
	let (woke, wakes) = flume::unbounded();
	let wake = stencil_thread::Wake::Channel(woke);
	let mut term =
		Terminal::spawn_command("/bin/sh", &["-c", &script], &std::env::temp_dir(), 80, 5, wake)
			.expect("spawn /bin/sh");
	// The daemon's discipline: on each wake parse what came, and ask only
	// when nothing more is on its way. A batch that ends inside a string
	// never asks, however the reader cut the stream.
	let mut tee = raw_tee();
	let (mut batches, mut asked) = (0_usize, 0_usize);
	loop {
		let wake = wakes.recv_timeout(Duration::from_secs(30));
		assert!(wake.is_ok(), "missed the prompt: {asked} asks, {} bytes", tee.parsed);
		let parsed = tee.parsed;
		term.pump_tee(&mut tee);
		if tee.parsed == parsed {
			continue;
		}
		batches += 1;
		if !term.output_pending() {
			asked += 1;
			if term.password_input() && raw(&tee).ends_with(b"PW") {
				break;
			}
		}
	}
	assert!(asked <= STRINGS + 1, "{asked} asks over {batches} batches");
	assert!(batches > STRINGS + 1, "{batches} batches");
}

/// Whether zsh would read a startup file in `home`, which is what makes
/// [`crate::shell::inject`] apply to it.
fn zsh_has_startup_files(home: &Path) -> bool {
	[".zshrc", ".zshenv", ".zprofile", ".zlogin"]
		.iter()
		.any(|name| home.join(name).exists())
}

#[test]
fn zsh_shell_integration_is_sourced_when_spawned() {
	let zsh = Path::new("/bin/zsh");
	if !zsh.exists() {
		return;
	}
	let Some(home) = std::env::var_os("HOME")
		.map(PathBuf::from)
		.filter(|h| !h.is_empty())
	else {
		return;
	};
	if !zsh_has_startup_files(&home) {
		return; // zsh would not read the integration; injection is declined
	}
	let dir = std::env::temp_dir();
	let mut term = Terminal::spawn_with(
		SpawnOptions {
			program:           "/bin/zsh",
			args:              &["-l"],
			launcher:          &[],
			cwd:               &dir,
			cols:              80,
			rows:              24,
			config:            Config::default(),
			shell_integration: ShellIntegration::Enabled,
			base_env:          None,
			env:               &[],
			resume:            false,
		},
		stencil_thread::Wake::Noop,
	)
	.expect("spawn zsh");
	// The integration marks the prompt with `OSC 133;A` as it draws it, so a
	// `Start` mark on a row means it was installed, sourced and run.
	assert!(
		wait_until(&mut term, Duration::from_secs(20), |term| {
			(0..term.screen().rows()).any(|row| term.screen().prompt_mark(row) == Prompt::Start)
		}),
		"no shell-integration prompt mark arrived: {}",
		screen_text(&term)
	);
}

#[test]
fn keys_typed_while_zsh_starts_land_in_its_first_prompt() {
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = std::env::temp_dir().join(format!("stencil-typed-ahead-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&fixture);
	std::fs::create_dir_all(&fixture).unwrap();
	// A startup that takes a while, as real ones do: typing gets ahead of it.
	std::fs::write(fixture.join(".zshrc"), "sleep 0.5\n").unwrap();
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Classic, 80);
	term.expect_prompt();
	term.write(b"echo typed ahead");
	assert!(
		wait_until(&mut term, Duration::from_secs(20), |term| {
			term.screen().prompt_bar_up() && screen_text(term).contains("echo typed ahead")
		}),
		"{}",
		drawn_text(&term)
	);
	let text = screen_text(&term);
	// The pseudoterminal never echoed it above the prompt, so zsh saw no
	// partial line to mark.
	assert!(!text.contains('%'), "{text}");
	assert_eq!(live_bar(&term).map(|(row, _)| row), Some(0), "{text}");
	assert!(
		text
			.lines()
			.next()
			.is_some_and(|row| row.contains("echo typed ahead")),
		"{text}"
	);
	let _ = std::fs::remove_dir_all(&fixture);
}

/// A startup directory for zsh with a stand-in for powerlevel10k: enabled,
/// with a precmd hook that draws `STUB-P10K>`, the teardown the native
/// prompt calls, and `swift_version` as one of its own segments (one the native
/// prompt can't draw). `.p10k.zsh` shows `dir` and `vcs` over `prompt_char` on
/// the left and `status`, `time` and the elements in `extra` on the right,
/// with no backgrounds (as p10k's lean style), a `╰─` … `─╯` frame around the
/// input line, and the transient prompt on. `.zshrc` first prints whether
/// p10k's instant prompt was turned off before it ran. The directory is a git
/// repository on branch `trunk` when git is installed.
fn p10k_fixture(name: &str, extra: &str) -> PathBuf {
	let dir = std::env::temp_dir().join(format!("stencil-npp-{name}-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(dir.join("p10k")).unwrap();
	let stub = [
		"typeset -gi __p9k_enabled=1",
		"_p9k_precmd() { PROMPT='STUB-P10K> ' }",
		"prompt_powerlevel9k_setup() { __p9k_enabled=1; precmd_functions+=(_p9k_precmd) }",
		"prompt_powerlevel9k_teardown() {",
		"\tprecmd_functions=(${precmd_functions:#_p9k_*})",
		"\tPROMPT='%m%# '",
		"\t__p9k_enabled=0",
		"}",
		"prompt_swift_version() { :; }",
		"precmd_functions+=(_p9k_precmd)",
	];
	std::fs::write(dir.join("p10k/p10k.zsh"), stub.join("\n") + "\n").unwrap();
	let config = [
		"typeset -g POWERLEVEL9K_LEFT_PROMPT_ELEMENTS=(dir vcs newline prompt_char)".to_owned(),
		format!("typeset -g POWERLEVEL9K_RIGHT_PROMPT_ELEMENTS=(status time {extra})"),
		"typeset -g POWERLEVEL9K_BACKGROUND=".to_owned(),
		"typeset -g POWERLEVEL9K_TIME_FORMAT=T42".to_owned(),
		"typeset -g POWERLEVEL9K_MULTILINE_LAST_PROMPT_PREFIX='%240F╰─'".to_owned(),
		"typeset -g POWERLEVEL9K_MULTILINE_LAST_PROMPT_SUFFIX='%240F─╯'".to_owned(),
		"typeset -g POWERLEVEL9K_TRANSIENT_PROMPT=always".to_owned(),
		"typeset -g POWERLEVEL9K_CONFIG_FILE=${${(%):-%x}:a}".to_owned(),
	];
	std::fs::write(dir.join(".p10k.zsh"), config.join("\n") + "\n").unwrap();
	let zshrc = [
		"print -r -- \"INSTANT-PROMPT-OFF=${+__p9k_instant_prompt_disabled}\"",
		"typeset -g __p9k_root_dir=$ZDOTDIR/p10k",
		"source $__p9k_root_dir/p10k.zsh",
		"source $ZDOTDIR/.p10k.zsh",
	];
	std::fs::write(dir.join(".zshrc"), zshrc.join("\n") + "\n").unwrap();
	let _ = std::process::Command::new("git")
		.args(["init", "-q", "-b", "trunk"])
		.current_dir(&dir)
		.status();
	dir
}

/// The variables a preset's state reports in these tests (the daemon passes
/// the segment catalog's): two the tests set, one nobody sets.
const PROMPT_ENV: &str = "HOME:PATH:NPP_TEST_VAR:NPP_TEST_ODD:NPP_TEST_UNSET";

/// Points the prompt of the zsh `fixture` spawned at `style` from its next
/// prompt on, as the daemon does when the user picks (or hovers) a style:
/// the control file (`TERN_PROMPT_FILE`) replaced at once, and the screen's
/// configuration.
fn switch_prompt_style(term: &mut Terminal, fixture: &Path, style: crate::PromptStyle) {
	let control = fixture.join("prompt-control");
	let staged = fixture.join("prompt-control.new");
	let columns = crate::PromptConfig { style, ..crate::PromptConfig::default() }.prompt_columns();
	std::fs::write(&staged, format!("{}\t{columns}\n", style.name())).unwrap();
	std::fs::rename(&staged, &control).unwrap();
	term
		.screen_mut()
		.set_prompt_config(crate::PromptConfig { style, ..crate::PromptConfig::default() });
}

/// An interactive zsh reading its startup files from `fixture`, drawing its
/// prompt in `style`, with its cache below `fixture` and the environment the
/// terminal exports for the style (the pty adds a preset's
/// `TERN_PROMPT_COLUMNS` and sets the screen's prompt configuration; the
/// daemon adds `TERN_PROMPT_ENV` and the control file, `TERN_PROMPT_FILE`,
/// written before the spawn: see [`switch_prompt_style`]).
fn spawn_native_prompt_zsh(fixture: &Path, style: crate::PromptStyle, cols: u16) -> Terminal {
	let control = fixture.join("prompt-control");
	let columns = crate::PromptConfig { style, ..crate::PromptConfig::default() }.prompt_columns();
	std::fs::write(&control, format!("{}\t{columns}\n", style.name())).unwrap();
	let env = [
		("ZDOTDIR".to_owned(), fixture.to_string_lossy().into_owned()),
		("XDG_CACHE_HOME".to_owned(), fixture.join("cache").to_string_lossy().into_owned()),
		("TERN_PROMPT_ENV".to_owned(), PROMPT_ENV.to_owned()),
		("TERN_PROMPT_FILE".to_owned(), control.to_string_lossy().into_owned()),
	];
	Terminal::spawn_with(
		SpawnOptions {
			program: "/bin/zsh",
			args: &["-i"],
			launcher: &[],
			cwd: fixture,
			cols,
			rows: 24,
			config: Config::default(),
			shell_integration: ShellIntegration::NativePrompt(style),
			base_env: None,
			env: &env,
			resume: false,
		},
		stencil_thread::Wake::Noop,
	)
	.expect("spawn zsh")
}

/// The bars on the screen, top to bottom, with the rows they stand above.
fn bars(term: &Terminal) -> Vec<(u16, crate::prompt_bar::RowBar)> {
	(0..term.screen().rows())
		.filter_map(|row| Some((row, term.screen().prompt_bar(row)?)))
		.collect()
}

/// The live bar on the screen, if any.
fn find_bar(term: &Terminal) -> Option<std::sync::Arc<crate::PromptBar>> {
	live_bar(term).map(|(_, bar)| bar)
}

/// The visible grid as the user sees it: on a prompt's row, the bar's prefix
/// (the prompt character the terminal draws) over the blank columns the
/// shell left for it; on a collapsed bar's row, its transient prompt.
fn drawn_text(term: &Terminal) -> String {
	screen_text(term)
		.lines()
		.enumerate()
		.map(|(row, line)| {
			let Some(row_bar) = term.screen().prompt_bar(row as u16) else {
				return line.to_owned();
			};
			let width = row_bar.bar.prefix.plain().chars().count();
			let prefix = match (&row_bar.state, &row_bar.bar.transient) {
				(crate::prompt_bar::BarState::Collapsed, Some(transient)) => {
					format!("{:width$}", transient.plain())
				},
				_ => row_bar.bar.prefix.plain(),
			};
			let rest: String = line.chars().skip(width).collect();
			prefix + &rest
		})
		.collect::<Vec<_>>()
		.join("\n")
}

/// The rows showing text that starts with `prefix`, after any blanks, as
/// drawn.
fn rows_starting_with(term: &Terminal, prefix: &str) -> Vec<u16> {
	drawn_text(term)
		.lines()
		.enumerate()
		.filter(|(_, line)| line.trim_start().starts_with(prefix))
		.map(|(row, _)| row as u16)
		.collect()
}

/// The rows with a bar and the state of each, top to bottom.
fn bar_states(term: &Terminal) -> Vec<(u16, crate::prompt_bar::BarState)> {
	bars(term)
		.into_iter()
		.map(|(row, row_bar)| (row, row_bar.state))
		.collect()
}

/// The live bar, if any.
fn live_bar(term: &Terminal) -> Option<(u16, std::sync::Arc<crate::PromptBar>)> {
	bars(term)
		.into_iter()
		.find(|(_, row_bar)| row_bar.live())
		.map(|(row, row_bar)| (row, row_bar.bar))
}

/// The plain text of a styled bar's left side.
fn styled_left(bar: &crate::PromptBar) -> String {
	match &bar.look {
		crate::prompt_bar::BarLook::Styled(styled) => {
			styled.left.iter().map(|entry| entry.plain()).collect()
		},
		other => panic!("not styled: {other:?}"),
	}
}

/// Whether the screen holds one prompt that is up, as p10k leaves it: one live
/// bar, standing above the input line, which shows its prompt character (`❯`)
/// and is the last text on the screen, follows the previous text (or the top)
/// with no row left over, and holds no prompt text the shell printed. Bars of
/// earlier prompts may stand above it.
fn one_live_prompt(term: &Terminal) -> bool {
	let live: Vec<_> = bars(term)
		.into_iter()
		.filter(|(_, row_bar)| row_bar.live())
		.collect();
	let [(row, row_bar)] = live.as_slice() else {
		return false;
	};
	let grid = screen_text(term);
	let drawn = drawn_text(term);
	let lines: Vec<&str> = drawn.lines().collect();
	let row = usize::from(*row);
	term.screen().prompt_bar_up()
		&& row_bar.bar.prefix.plain().contains('❯')
		&& !grid.contains('❯')
		&& (row == 0 || !lines[row - 1].trim().is_empty())
		&& lines[row + 1..].iter().all(|line| line.trim().is_empty())
}

/// Pumps until `one_live_prompt` and `check` hold; the screen on failure.
fn settle(term: &mut Terminal, check: impl Fn(&Terminal) -> bool) -> Result<(), String> {
	wait_until(term, Duration::from_secs(10), |term| one_live_prompt(term) && check(term))
		.ok_or_else(|| format!("bars {:?}:\n{}", bar_states(term), drawn_text(term)))
}

#[test]
fn an_imported_p10k_config_is_drawn_as_a_prompt_bar_with_p10k_torn_down() {
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = p10k_fixture("imported", "");
	let name = fixture.file_name().unwrap().to_string_lossy().into_owned();
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Imported, 100);
	settle(&mut term, |_| true).unwrap();
	let bar = find_bar(&term).unwrap();
	assert!(bar.ephemeral, "{bar:?}");
	let crate::prompt_bar::BarLook::Styled(styled) = &bar.look else {
		panic!("{bar:?}")
	};
	let right: String = styled.right.iter().map(|entry| entry.plain()).collect();
	assert!(styled_left(&bar).contains(&name), "{bar:?}");
	assert!(right.contains("T42"), "{right:?}");
	assert_eq!(styled.indent, 1);
	assert!(!bar.spaced, "{bar:?}");
	// The input line's prefix (the frame's start and the prompt character)
	// and the frame's end travel with the bar for the terminal to draw; zsh
	// prints only blank columns as wide as the prefix, and no right prompt.
	let prefix = bar.prefix.plain();
	assert!(prefix.starts_with("╰─") && prefix.contains('❯'), "{bar:?}");
	assert_eq!(styled.end.plain(), "─╯");
	// With p10k's transient prompt the bar carries what its row shows once
	// it collapses: the prompt character alone, no frame.
	assert_eq!(bar.transient.as_ref().map(|t| t.plain().trim().to_owned()), Some("❯".to_owned()));
	let text = screen_text(&term);
	assert!(!text.contains(['╰', '╯', '❯']), "{text}");
	assert_eq!(rows_starting_with(&term, "╰─"), [1], "{}", drawn_text(&term));
	assert!(text.lines().nth(1).unwrap().trim().is_empty(), "{text}");
	assert!(wait_for_text(&mut term, "INSTANT-PROMPT-OFF=1", Duration::from_secs(5)));
	// Enter keeps the bar, live, over the running command, which reads `g`
	// until the test opens it. (The quotes keep the command line from
	// matching its output.)
	fifo(&fixture.join("g"));
	term.write(
		b"print -r -- RUN''NING; read <g; print -r -- HOOKS=${(j:,:)precmd_functions}=$__p9k_enabled\n",
	);
	assert!(wait_for_text(&mut term, "RUNNING", Duration::from_secs(5)), "{text}");
	assert_eq!(bar_states(&term), [(1, crate::prompt_bar::BarState::Live)]);
	assert!(!term.screen().prompt_bar_up());
	std::fs::write(fixture.join("g"), "\n").expect("opens the gate");
	// The next prompt takes over; the transient one collapses to p10k's
	// transient prompt on its row (`❯`, no frame), before the command line.
	settle(&mut term, |term| {
		screen_text(term)
			.lines()
			.any(|line| line.starts_with("HOOKS="))
	})
	.unwrap();
	let states = bar_states(&term);
	assert_eq!(
		states,
		[(1, crate::prompt_bar::BarState::Collapsed), (4, crate::prompt_bar::BarState::Live)],
		"{}",
		drawn_text(&term)
	);
	let text = screen_text(&term);
	let accepted = text.lines().nth(1).unwrap();
	assert!(
		accepted
			.chars()
			.take(prefix.chars().count())
			.all(|c| c == ' ')
			&& accepted.trim_start().starts_with("print -r -- RUN''NING"),
		"{text}"
	);
	let drawn = drawn_text(&term);
	let collapsed = drawn.lines().nth(1).unwrap();
	assert!(
		collapsed.starts_with('❯') && !collapsed.contains('╰') && collapsed.contains("RUN''NING"),
		"{drawn}"
	);
	let hooks = text
		.lines()
		.find(|line| line.starts_with("HOOKS="))
		.unwrap()
		.trim_end();
	assert!(
		hooks.contains("_npp_precmd") && !hooks.contains("_p9k_") && hooks.ends_with("=0"),
		"{hooks}"
	);
	assert!(!text.contains("STUB-P10K>"), "{text}");
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn an_imported_p10k_config_on_backgrounds_is_drawn_as_native_shapes() {
	// With segments on backgrounds (p10k's classic and rainbow styles) the
	// terminal draws the backgrounds and the edges between them: zsh sends
	// blocks, without p10k's separator glyphs, and the edges those name.
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = p10k_fixture("shaped", "");
	let powerline = [
		"typeset -g POWERLEVEL9K_BACKGROUND=236",
		"typeset -g POWERLEVEL9K_TIME_BACKGROUND=24",
		"typeset -g POWERLEVEL9K_LEFT_SEGMENT_SEPARATOR='\\uE0B4'",
		"typeset -g POWERLEVEL9K_RIGHT_SEGMENT_SEPARATOR='\\uE0B6'",
		"typeset -g POWERLEVEL9K_LEFT_SUBSEGMENT_SEPARATOR='%244F\\uE0B5'",
		"typeset -g POWERLEVEL9K_RIGHT_SUBSEGMENT_SEPARATOR='%244F\\uE0B7'",
		"typeset -g POWERLEVEL9K_LEFT_PROMPT_LAST_SEGMENT_END_SYMBOL='\\uE0B0'",
		"typeset -g POWERLEVEL9K_RIGHT_PROMPT_FIRST_SEGMENT_START_SYMBOL='\\uE0B2'",
	];
	let config = fixture.join(".p10k.zsh");
	let mut text = std::fs::read_to_string(&config).unwrap();
	text.push_str(&(powerline.join("\n") + "\n"));
	std::fs::write(&config, text).unwrap();
	let git = fixture.join(".git").is_dir();
	let name = fixture.file_name().unwrap().to_string_lossy().into_owned();
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Imported, 100);
	/// One side's blocks: background and plain text.
	type Side = Vec<(crate::Color, String)>;
	let blocks = |bar: &crate::PromptBar| -> Option<(Side, Side)> {
		let crate::prompt_bar::BarLook::Shaped(shaped) = &bar.look else {
			return None;
		};
		let side = |blocks: &[crate::prompt_bar::Block]| {
			blocks
				.iter()
				.map(|block| (block.bg, block.text.plain()))
				.collect::<Vec<_>>()
		};
		Some((side(&shaped.left), side(&shaped.right)))
	};
	settle(&mut term, |term| {
		find_bar(term)
			.and_then(|bar| blocks(&bar))
			.is_some_and(|(left, _)| !git || left.iter().any(|(_, text)| text.contains("trunk")))
	})
	.unwrap();
	let bar = find_bar(&term).unwrap();
	let (left, right) = blocks(&bar).expect("a shaped bar");
	let gray = crate::Color::Indexed(236);
	assert!(
		matches!(left.first(), Some((bg, text)) if *bg == gray && text.contains(&name)),
		"{left:?}"
	);
	assert!(
		right
			.iter()
			.any(|(bg, text)| *bg == crate::Color::Indexed(24) && text.contains("T42")),
		"{right:?}"
	);
	// No separator, subseparator or end symbol is in any text: the terminal
	// draws the edges.
	let crate::prompt_bar::BarLook::Shaped(shaped) = &bar.look else {
		unreachable!()
	};
	let texts = left
		.iter()
		.chain(&right)
		.map(|(_, text)| text.clone())
		.chain([shaped.prefix.plain(), shaped.suffix.plain(), shaped.end.plain()])
		.collect::<String>();
	assert!(!texts.contains(|c| ('\u{e0b0}'..='\u{e0b7}').contains(&c)), "{texts:?}");
	// The round separators between blocks, the sharp head at the end; no
	// start symbol (p10k's default) keeps the terminal's rounded start.
	let edges = crate::prompt_bar::Edges {
		start:   crate::prompt_bar::Cap::Round,
		divider: crate::prompt_bar::Divider::Round,
		end:     crate::prompt_bar::Cap::Arrow,
	};
	assert_eq!(shaped.form, crate::prompt_bar::Form::Strip(edges));
	assert!(
		shaped
			.left
			.iter()
			.chain(&shaped.right)
			.all(|block| !block.joined)
	);
	// The frame and the input line's prefix travel as before.
	assert_eq!(shaped.end.plain(), "─╯");
	assert!(bar.prefix.plain().starts_with("╰─") && bar.prefix.plain().contains('❯'), "{bar:?}");
	assert!(bar.ephemeral && bar.transient.is_some(), "{bar:?}");
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn an_imported_p10k_config_with_separators_the_terminal_cannot_shape_keeps_its_glyphs() {
	// A flame on the right side only: the terminal draws no edges of its own
	// for any side, p10k's glyphs come through as they are.
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = p10k_fixture("glyphs", "");
	let config = fixture.join(".p10k.zsh");
	let mut text = std::fs::read_to_string(&config).unwrap();
	text.push_str("typeset -g POWERLEVEL9K_BACKGROUND=236\n");
	text.push_str("typeset -g POWERLEVEL9K_TIME_BACKGROUND=24\n");
	text.push_str("typeset -g POWERLEVEL9K_RIGHT_SEGMENT_SEPARATOR='\\uE0C2'\n");
	std::fs::write(&config, text).unwrap();
	let name = fixture.file_name().unwrap().to_string_lossy().into_owned();
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Imported, 100);
	settle(&mut term, |term| {
		find_bar(term).is_some_and(|bar| {
			matches!(&bar.look, crate::prompt_bar::BarLook::Styled(_))
				&& styled_left(&bar).contains(&name)
		})
	})
	.unwrap();
	let bar = find_bar(&term).unwrap();
	let crate::prompt_bar::BarLook::Styled(styled) = &bar.look else {
		unreachable!()
	};
	let right: String = styled.right.iter().map(|entry| entry.plain()).collect();
	assert!(right.contains('\u{e0c2}') && right.contains("T42"), "{right:?}");
	// The left side's default arrows are p10k's glyphs too, on the blocks'
	// backgrounds.
	assert!(styled_left(&bar).contains('\u{e0b0}'), "{bar:?}");
	assert!(
		styled.left[0]
			.0
			.iter()
			.any(|run| run.bg == crate::Color::Indexed(236))
	);
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn a_git_status_answer_redraws_the_bar_without_running_the_users_own_segments_again() {
	// The user's own segments (p10k's custom segment API) run once per
	// prompt: the git status arrives while the user types, and p10k then
	// redraws only its vcs segment. Theirs may run programs.
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = p10k_fixture("replay", "runs");
	if !fixture.join(".git").is_dir() {
		let _ = std::fs::remove_dir_all(&fixture);
		return;
	}
	let zshrc = fixture.join(".zshrc");
	let mut rc = std::fs::read_to_string(&zshrc).unwrap();
	rc.push_str("prompt_runs() { (( ++RUNS )); p10k segment -t \"RUNS=$RUNS\" }\n");
	std::fs::write(&zshrc, rc).unwrap();
	let right = |bar: &crate::PromptBar| match &bar.look {
		crate::prompt_bar::BarLook::Styled(styled) => styled
			.right
			.iter()
			.map(|entry| entry.plain())
			.collect::<String>(),
		other => panic!("not styled: {other:?}"),
	};
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Imported, 100);
	// The first prompt asks git once its bar is out: the branch comes as an
	// update of the bar.
	settle(&mut term, |term| find_bar(term).is_some_and(|bar| styled_left(&bar).contains("trunk")))
		.unwrap();
	let bar = live_bar(&term).unwrap().1;
	assert!(right(&bar).contains("RUNS=1"), "{bar:?}");
	// The next prompt runs it again.
	term.write(b"true\n");
	settle(&mut term, |term| {
		bar_states(term).len() == 2
			&& live_bar(term).is_some_and(|(_, bar)| right(&bar).contains("RUNS=2"))
	})
	.unwrap();
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn an_imported_p10k_config_without_gitstatus_still_counts_changes() {
	// With DISABLE_GITSTATUS p10k falls back to vcs_info, which only knows
	// whether there are changes; the bar asks git itself and counts them.
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = p10k_fixture("no-gitstatus", "");
	if !fixture.join(".git").is_dir() {
		let _ = std::fs::remove_dir_all(&fixture);
		return;
	}
	let config = fixture.join(".p10k.zsh");
	let mut text = std::fs::read_to_string(&config).unwrap();
	text.push_str(concat!(
		"typeset -g POWERLEVEL9K_DISABLE_GITSTATUS=true\n",
		"typeset -g POWERLEVEL9K_VCS_STAGED_MAX_NUM=-1\n",
		"typeset -g POWERLEVEL9K_VCS_STAGED_ICON=+\n",
	));
	std::fs::write(&config, text).unwrap();
	let staged = std::process::Command::new("git")
		.args(["add", ".p10k.zsh", ".zshrc"])
		.current_dir(&fixture)
		.status();
	assert!(staged.is_ok_and(|s| s.success()));
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Imported, 100);
	settle(&mut term, |term| find_bar(term).is_some_and(|bar| styled_left(&bar).contains("trunk")))
		.unwrap();
	let left = styled_left(&find_bar(&term).unwrap());
	assert!(left.contains("+2"), "{left:?}");
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn one_prompt_stays_on_screen_through_resizes_git_updates_interrupts_and_clears() {
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = p10k_fixture("single", "");
	let git = fixture.join(".git").is_dir();
	// Spawned at one width and fitted to another at once, as the terminal does.
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Imported, 80);
	term.resize(100, 24);
	// The git status arrives after the prompt, as an update of its bar.
	settle(&mut term, |term| {
		!git || find_bar(term).is_some_and(|bar| styled_left(&bar).contains("trunk"))
	})
	.unwrap();
	assert_eq!(rows_starting_with(&term, "╰─"), [1], "{}", drawn_text(&term));
	let cursor = term.screen().cursor();
	// A storm of resizes whose redraws are read only afterwards, some back to
	// back: each is written for a width the screen no longer has.
	for (step, cols) in [70, 120, 60, 100].repeat(6).into_iter().enumerate() {
		term.resize(cols, 24);
		thread::sleep(Duration::from_millis([0, 10, 40, 100][step % 4]));
	}
	// Once zsh has redrawn for the last size, the prompt and the cursor are
	// where they were before.
	settle(&mut term, |term| {
		bar_states(term) == [(1, crate::prompt_bar::BarState::Live)]
			&& term.screen().cursor() == cursor
	})
	.unwrap();
	// Ctrl+C collapses the prompt to its transient line like Enter does.
	// (Typed first: the tty discards unread input on the interrupt.)
	term.write(b"abc");
	assert!(wait_for_text(&mut term, "abc", Duration::from_secs(5)), "{}", screen_text(&term));
	term.write(b"\x03");
	settle(&mut term, |term| {
		bar_states(term)
			== [(1, crate::prompt_bar::BarState::Collapsed), (2, crate::prompt_bar::BarState::Live)]
	})
	.unwrap();
	let drawn = drawn_text(&term);
	let interrupted = drawn.lines().nth(1).unwrap();
	assert!(interrupted.contains('❯') && interrupted.trim_end().ends_with("abc"), "{drawn}");
	// `clear` leaves the next prompt alone at the top.
	term.write(b"clear\n");
	settle(&mut term, |term| {
		bar_states(term) == [(0, crate::prompt_bar::BarState::Live)]
			&& !screen_text(term).contains("abc")
	})
	.unwrap();
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn an_unsupported_p10k_element_leaves_p10k_alone_and_later_shells_keep_its_instant_prompt() {
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = p10k_fixture("fallback", "swift_version");
	for instant_prompt_off in ["INSTANT-PROMPT-OFF=1", "INSTANT-PROMPT-OFF=0"] {
		let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Imported, 100);
		assert!(
			wait_for_text(&mut term, "STUB-P10K>", Duration::from_secs(20)),
			"p10k did not draw its prompt: {}",
			screen_text(&term)
		);
		assert!(screen_text(&term).contains(instant_prompt_off), "{}", screen_text(&term));
		assert!(find_bar(&term).is_none());
		let verdicts =
			std::fs::read_to_string(fixture.join("cache/stencil-term/native-prompt-fallback"))
				.expect("the fallback is cached");
		assert!(verdicts.contains("element:swift_version"), "{verdicts}");
	}
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn a_preset_takes_over_a_zsh_without_powerlevel10k() {
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = std::env::temp_dir().join(format!("stencil-npp-preset-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&fixture);
	std::fs::create_dir_all(&fixture).unwrap();
	std::fs::write(fixture.join(".zshrc"), "PROMPT='PLAIN> '\n").unwrap();
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Lean, 100);
	settle(&mut term, |_| true).unwrap();
	assert!(!screen_text(&term).contains("PLAIN>"), "{}", screen_text(&term));
	let _ = std::fs::remove_dir_all(&fixture);
}

/// The row of the live prompt's input line and the color the terminal draws
/// its prompt character (`❯`) in.
fn live_prompt_char(term: &Terminal) -> Option<(u16, crate::Color)> {
	let (row, bar) = live_bar(term)?;
	let fg = bar.prefix.0.iter().find(|run| run.text.contains('❯'))?.fg;
	Some((row, fg))
}

/// The shell state the live bar was drawn from.
fn live_state(term: &Terminal) -> Option<crate::ShellState> {
	live_bar(term)?.1.shell_state().cloned()
}

#[test]
fn a_preset_reports_the_shell_state_and_tern_draws_its_look() {
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = std::env::temp_dir().join(format!("stencil-npp-state-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&fixture);
	std::fs::create_dir_all(&fixture).unwrap();
	let zshrc = [
		"PROMPT='PLAIN> '",
		"export NPP_TEST_VAR=value",
		// Set but not exported, with what JSON has to escape.
		"NPP_TEST_ODD=$'tab\\there \"quoted\" \\\\ é'",
	];
	std::fs::write(fixture.join(".zshrc"), zshrc.join("\n") + "\n").unwrap();
	let name = fixture.file_name().unwrap().to_string_lossy().into_owned();
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Lean, 100);
	// Without segment values (no daemon here) the terminal still draws lean
	// from the state and the directory the shell reported (OSC 7).
	let drawn = |term: &Terminal| {
		find_bar(term).is_some_and(|bar| {
			let crate::prompt_bar::BarLook::Styled(styled) = &bar.look else {
				return false;
			};
			let left: String = styled.left.iter().map(|entry| entry.plain()).collect();
			left.contains(&name)
		})
	};
	settle(&mut term, drawn).unwrap();
	assert!(!screen_text(&term).contains("PLAIN>"), "{}", screen_text(&term));
	let state = live_state(&term).expect("a bar drawn from the shell's state");
	assert_eq!((state.status, state.duration_ms, state.jobs), (0, None, 0), "{state:?}");
	assert!(state.pipestatus.is_empty(), "{state:?}");
	assert_eq!(state.vi, "insert");
	use std::os::unix::fs::MetadataExt as _;
	assert_eq!(state.uid, Some(std::fs::metadata(&fixture).unwrap().uid()));
	// The TERN_PROMPT_ENV variables that are set, exported or not.
	let env = |name: &str| state.env.get(name).map(String::as_str);
	assert_eq!(env("NPP_TEST_VAR"), Some("value"));
	assert_eq!(env("NPP_TEST_ODD"), Some("tab\there \"quoted\" \\ é"));
	assert_eq!(env("NPP_TEST_UNSET"), None);
	assert!(env("PATH").is_some_and(|path| !path.is_empty()), "{state:?}");
	// zsh leaves the columns lean's `❯ ` takes blank.
	let (first_row, ok) = live_prompt_char(&term).expect("an input line with `❯`");
	let line = screen_text(&term)
		.lines()
		.nth(usize::from(first_row))
		.unwrap()
		.to_owned();
	assert!(line.trim().is_empty(), "{line:?}");
	// After a failure the prompt character takes the error color, and the
	// next success puts it back. The bar stays live over the running command
	// (which reads `g` until the test opens it) and is kept as a past bar once
	// the next prompt starts.
	fifo(&fixture.join("g"));
	term.write(b"print -r -- RUN''NING; read <g; sleep 0.1 || sleep 1; false\n");
	assert!(wait_for_text(&mut term, "RUNNING", Duration::from_secs(5)));
	assert_eq!(live_bar(&term).map(|(row, _)| row), Some(first_row));
	assert!(!term.screen().prompt_bar_up());
	std::fs::write(fixture.join("g"), "\n").expect("opens the gate");
	let failed = wait_until(&mut term, Duration::from_secs(10), |term| {
		live_prompt_char(term).is_some_and(|(row, fg)| row > first_row && fg != ok)
	});
	assert!(failed, "{}", drawn_text(&term));
	let (failed_row, _) = live_prompt_char(&term).unwrap();
	assert_eq!(bar_states(&term), [
		(first_row, crate::prompt_bar::BarState::Collapsed),
		(failed_row, crate::prompt_bar::BarState::Live)
	]);
	let state = live_state(&term).unwrap();
	assert_eq!(state.status, 1, "{state:?}");
	assert!(state.duration_ms.is_some_and(|ms| ms >= 90), "{state:?}");
	// TERN_PROMPT_COLUMNS, TERN_PROMPT_ENV and TERN_PROMPT_FILE are the
	// shell's alone: its commands don't see them.
	term.write(
		b"print -r -- VARS-${TERN_PROMPT_COLUMNS-unset}-${TERN_PROMPT_ENV-unset}-${TERN_PROMPT_FILE-unset}\n",
	);
	let recovered = wait_until(&mut term, Duration::from_secs(10), |term| {
		live_prompt_char(term).is_some_and(|(row, fg)| row > failed_row && fg == ok)
	});
	assert!(recovered, "{}", drawn_text(&term));
	assert!(screen_text(&term).contains("VARS-unset-unset-unset"), "{}", screen_text(&term));
	// Background jobs; a pipeline's statuses.
	term.write(b"sleep 5 &\n");
	let jobs = wait_until(&mut term, Duration::from_secs(10), |term| {
		live_state(term).is_some_and(|state| state.jobs == 1)
	});
	assert!(jobs, "{:?}", live_state(&term));
	term.write(b"true | false | true\n");
	let piped = wait_until(&mut term, Duration::from_secs(10), |term| {
		live_state(term).is_some_and(|state| state.pipestatus == [0, 1, 0])
	});
	assert!(piped, "{:?}", live_state(&term));
	assert_eq!(live_state(&term).unwrap().status, 0);
	// An empty line keeps the last status.
	term.write(b"false\n");
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| {
		live_state(term).is_some_and(|state| state.status == 1)
	}));
	let (row, _) = live_bar(&term).unwrap();
	term.write(b"\n");
	let kept = wait_until(&mut term, Duration::from_secs(10), |term| {
		live_bar(term).is_some_and(|(next, _)| next > row)
	});
	assert!(kept, "{}", drawn_text(&term));
	let state = live_state(&term).unwrap();
	assert_eq!((state.status, state.duration_ms), (1, None), "{state:?}");
	// The vi mode, while the prompt is up.
	term.write(b"bindkey -v\n");
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| {
		live_state(term).is_some_and(|state| state.status == 0) && term.screen().prompt_bar_up()
	}));
	term.write(b"\x1b");
	let normal = wait_until(&mut term, Duration::from_secs(10), |term| {
		live_state(term).is_some_and(|state| state.vi == "normal")
	});
	assert!(normal, "{:?}", live_state(&term));
	term.write(b"i");
	let insert = wait_until(&mut term, Duration::from_secs(10), |term| {
		live_state(term).is_some_and(|state| state.vi == "insert")
	});
	assert!(insert, "{:?}", live_state(&term));
	term.write(b"kill %1\n");
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn a_failed_programs_exit_status_reaches_the_native_prompts_state() {
	// oh-my-zsh's key bindings: zle-line-finish bound to a function of its
	// own, which drops add-zle-hook-widget's dispatcher and every hook the
	// integration put on it before .zshrc.
	const OWN_LINE_FINISH: &str = "zle-line-finish() { : }\nzle -N zle-line-finish\n";
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	for style in [crate::PromptStyle::Classic, crate::PromptStyle::Lean] {
		let fixture = std::env::temp_dir().join(format!(
			"stencil-npp-exit-{}-{}",
			style.name(),
			std::process::id()
		));
		let _ = std::fs::remove_dir_all(&fixture);
		std::fs::create_dir_all(&fixture).unwrap();
		std::fs::write(fixture.join(".zshrc"), format!("PROMPT='PLAIN> '\n{OWN_LINE_FINISH}"))
			.unwrap();
		let mut term = spawn_native_prompt_zsh(&fixture, style, 100);
		settle(&mut term, |term| live_state(term).is_some()).unwrap();
		let (row, _) = live_bar(&term).unwrap();
		// A program, not a builtin: zsh forks and waits for it.
		term.write(b"sh -c 'exit 101'\n");
		settle(&mut term, |term| live_bar(term).is_some_and(|(next, _)| next > row)).unwrap();
		assert_eq!(term.screen().last_exit_status(), 101, "OSC 133;D");
		let state = live_state(&term).unwrap();
		assert_eq!(state.status, 101, "{style:?}: {state:?}");
		// The bar it ran at keeps it too.
		let ran = term.screen().prompt_bar(row).and_then(|bar| bar.status());
		assert_eq!(ran, Some(101), "{style:?}");
		let _ = std::fs::remove_dir_all(&fixture);
	}
}

/// The plain text of a styled bar's right side.
fn styled_right(bar: &crate::PromptBar) -> String {
	match &bar.look {
		crate::prompt_bar::BarLook::Styled(styled) => {
			styled.right.iter().map(|entry| entry.plain()).collect()
		},
		other => panic!("not styled: {other:?}"),
	}
}

#[test]
fn a_style_picked_in_settings_reaches_a_running_zsh_with_powerlevel10k_both_ways() {
	// Settings apply to the shells already running: a preset and the user's
	// own p10k configuration (`imported`, which zsh draws) take turns at
	// each prompt, whichever the shell started with.
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = p10k_fixture("live-switch", "");
	let name = fixture.file_name().unwrap().to_string_lossy().into_owned();
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Lean, 100);
	let lean = |term: &Terminal| {
		find_bar(term).is_some_and(|bar| {
			bar.shell_state().is_some()
				&& matches!(&bar.look, crate::prompt_bar::BarLook::Styled(_))
				&& styled_left(&bar).contains(&name)
				&& !styled_right(&bar).contains("T42")
		})
	};
	settle(&mut term, lean).unwrap();
	let imported = |term: &Terminal| {
		find_bar(term).is_some_and(|bar| {
			matches!(&bar.look, crate::prompt_bar::BarLook::Styled(_))
				&& styled_right(&bar).contains("T42")
				&& bar.prefix.plain().starts_with("╰─")
		})
	};
	// To the p10k configuration: zsh draws it from the next prompt on, and
	// still reports its state. (Until then the prompt that is up has no bar
	// of zsh's to show.)
	let (row, _) = live_bar(&term).unwrap();
	switch_prompt_style(&mut term, &fixture, crate::PromptStyle::Imported);
	assert!(live_bar(&term).is_none());
	term.write(b"\n");
	// (The earlier prompt keeps no bar under `imported`: a blank row.)
	let drawn = wait_until(&mut term, Duration::from_secs(10), |term| {
		term.screen().prompt_bar_up()
			&& imported(term)
			&& live_bar(term).is_some_and(|(next, _)| next > row)
	});
	assert!(drawn, "bars {:?}:\n{}", bar_states(&term), drawn_text(&term));
	let text = screen_text(&term);
	assert!(!text.contains("STUB-P10K>") && !text.contains(['╰', '❯']), "{text}");
	assert!(find_bar(&term).unwrap().shell_state().is_some());
	// Back to lean, which the terminal draws at once from zsh's state, and at
	// the next prompt with the columns lean leaves; p10k stays off.
	let (row, _) = live_bar(&term).unwrap();
	switch_prompt_style(&mut term, &fixture, crate::PromptStyle::Lean);
	assert!(lean(&term), "{:?}", find_bar(&term));
	term.write(b"print -r -- P10K-$__p9k_enabled\n");
	settle(&mut term, |term| lean(term) && live_bar(term).is_some_and(|(next, _)| next > row))
		.unwrap();
	assert!(screen_text(&term).contains("P10K-0"), "{}", screen_text(&term));
	let (row, _) = live_bar(&term).unwrap();
	let line = screen_text(&term)
		.lines()
		.nth(usize::from(row))
		.unwrap()
		.to_owned();
	assert!(line.trim().is_empty(), "{line:?}");
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn a_style_picked_in_settings_reaches_a_running_zsh_without_powerlevel10k() {
	// Without p10k, `imported` is the user's own prompt; zsh keeps reporting
	// its state there, so a preset picked later shows the right status.
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture =
		std::env::temp_dir().join(format!("stencil-npp-live-plain-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&fixture);
	std::fs::create_dir_all(&fixture).unwrap();
	std::fs::write(fixture.join(".zshrc"), "PROMPT='PLAIN> '\n").unwrap();
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Lean, 100);
	settle(&mut term, |_| true).unwrap();
	// The prompts zsh printed itself.
	let plain_rows = |term: &Terminal| {
		screen_text(term)
			.lines()
			.filter(|line| line.starts_with("PLAIN>"))
			.count()
	};
	assert_eq!(plain_rows(&term), 0, "{}", screen_text(&term));
	switch_prompt_style(&mut term, &fixture, crate::PromptStyle::Imported);
	term.write(b"\n");
	let plain = wait_until(&mut term, Duration::from_secs(10), |term| {
		plain_rows(term) == 1 && live_bar(term).is_none()
	});
	assert!(plain, "{}", drawn_text(&term));
	term.write(b"false\n");
	assert!(wait_until(&mut term, Duration::from_secs(10), |term| plain_rows(term) == 2));
	switch_prompt_style(&mut term, &fixture, crate::PromptStyle::Pure);
	term.write(b"\n");
	settle(&mut term, |term| live_state(term).is_some_and(|state| state.status == 1)).unwrap();
	assert_eq!(plain_rows(&term), 2, "{}", screen_text(&term));
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn the_first_prompt_is_native_and_marked_when_a_zshrc_hook_sets_ps1_after_ours() {
	// Debian's recommended .zshrc runs `prompt adam1`, whose precmd hook sets
	// PS1 at every prompt. Added after the integration's hooks, it ran after
	// them on the first prompt: that prompt showed the theme, unmarked.
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = std::env::temp_dir().join(format!("stencil-npp-theme-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&fixture);
	std::fs::create_dir_all(&fixture).unwrap();
	std::fs::write(
		fixture.join(".zshrc"),
		"theme_precmd() { PROMPT='THEME> ' }\nprecmd_functions+=(theme_precmd)\n",
	)
	.unwrap();
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Lean, 100);
	settle(&mut term, |_| true).unwrap();
	assert!(!screen_text(&term).contains("THEME>"), "{}", screen_text(&term));

	let env = [("ZDOTDIR".to_owned(), fixture.to_string_lossy().into_owned())];
	let mut term = Terminal::spawn_with(
		SpawnOptions {
			program:           "/bin/zsh",
			args:              &["-i"],
			launcher:          &[],
			cwd:               &fixture,
			cols:              100,
			rows:              24,
			config:            Config::default(),
			shell_integration: ShellIntegration::Enabled,
			base_env:          None,
			env:               &env,
			resume:            false,
		},
		stencil_thread::Wake::Noop,
	)
	.expect("spawn zsh");
	let marked = wait_until(&mut term, Duration::from_secs(10), |term| {
		rows_starting_with(term, "THEME>")
			.first()
			.is_some_and(|&row| term.screen().prompt_mark(row) == Prompt::Start)
	});
	assert!(marked, "{}", screen_text(&term));
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn the_native_prompt_takes_over_whatever_aliases_the_zshrc_defines() {
	// The takeover runs at the first prompt, after `.zshrc`: when it read
	// code then, with `alias -g G=' | rg -i '` zsh read `for suf in B K M G
	// T …` as a pipe and the prompt never took over.
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = std::env::temp_dir().join(format!("stencil-npp-aliases-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&fixture);
	std::fs::create_dir_all(&fixture).unwrap();
	let zshrc = [
		"PROMPT='PLAIN> '",
		"for c in {A..Z}; do alias -g $c=' | rg -i '; done",
		"alias -g L='| less' NUL='>/dev/null 2>&1' ...='../..'",
		"for c in local typeset print printf echo read return cd ls grep cat git sed awk sort head \
		 tail wc date zle setopt unsetopt emulate autoload zmodload zstyle source eval command test \
		 true false export trap shift unset exec; do alias $c=\"echo HOSTILE-$c\"; done",
		"alias -s zsh=cat txt=less",
		"alias npp_check='builtin print -r -- USER-ALIAS-$((6 * 7))'",
		// Options the hooks and what `sched` runs after them see too.
		"\\setopt ksh_arrays sh_word_split no_unset glob_subst ignore_braces",
		"alias '{'='echo HOSTILE-brace'",
	];
	std::fs::write(fixture.join(".zshrc"), zshrc.join("\n") + "\n").unwrap();
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Lean, 100);
	settle(&mut term, |_| true).unwrap();
	let text = screen_text(&term);
	assert!(!text.contains("PLAIN>"), "{text}");
	for broken in ["HOSTILE", "parse error", "not set", "bad math"] {
		assert!(!text.contains(broken), "{text}");
	}
	// The user's aliases are still theirs, and the prompt is drawn again after
	// a command (lean keeps the earlier bar above it).
	term.write(b"npp_check\n");
	let drawn_again = wait_until(&mut term, Duration::from_secs(10), |term| {
		screen_text(term).contains("USER-ALIAS-42")
			&& bars(term).last().is_some_and(|(_, row_bar)| row_bar.live())
	});
	let text = screen_text(&term);
	assert!(drawn_again, "{text}");
	assert!(!text.contains("PLAIN>") && !text.contains("HOSTILE"), "{text}");
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
#[expect(
	clippy::literal_string_with_formatting_args,
	reason = "zsh function bodies, not format arguments"
)]
fn a_zshrc_plugin_that_wraps_the_zle_hooks_leaves_accepted_lines_alone() {
	// fast-syntax-highlighting, loaded last, wraps zle-line-finish (by then
	// add-zle-hook-widget's dispatcher) in a widget that calls the dispatcher.
	// Hooks put in after it kept the wrapper as a hook of the dispatcher's,
	// which recursed until FUNCNEST on every accepted line.
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = std::env::temp_dir().join(format!("stencil-npp-fsh-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&fixture);
	std::fs::create_dir_all(&fixture).unwrap();
	let zshrc = [
		"PROMPT='PLAIN> '",
		"FUNCNEST=100",
		"autoload -Uz add-zle-hook-widget",
		"plugin_finish() { : }",
		"zle -N plugin_finish",
		"add-zle-hook-widget line-finish plugin_finish",
		"zle -N orig-fsh-zle-line-finish azhw:zle-line-finish",
		"fsh_wrapper() { zle orig-fsh-zle-line-finish -- \"$@\" }",
		"zle -N zle-line-finish fsh_wrapper",
	];
	std::fs::write(fixture.join(".zshrc"), zshrc.join("\n") + "\n").unwrap();
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Lean, 100);
	settle(&mut term, |_| true).unwrap();
	term.write(b"print -r -- DONE-$((6 * 7))\n");
	let done = wait_until(&mut term, Duration::from_secs(10), |term| {
		screen_text(term).contains("DONE-42")
			&& bars(term).last().is_some_and(|(_, row_bar)| row_bar.live())
	});
	let text = screen_text(&term);
	assert!(done, "{text}");
	for recursed in ["maximum nested function level", "recursion limit exceeded"] {
		assert!(!text.contains(recursed), "{text}");
	}
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn p10k_hooks_come_back_unchanged_by_the_aliases_the_zshrc_defines() {
	// The takeover leaves p10k's precmd hook a one-shot body that puts the
	// saved hook back at the next prompt, outside the integration: zsh
	// reparses the saved text there, and read with the user's aliases on
	// `typeset` became `echo HOSTILE-typeset`.
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = p10k_fixture("hostile-hooks", "");
	let stub_path = fixture.join("p10k/p10k.zsh");
	let stub = std::fs::read_to_string(&stub_path).unwrap().replace(
		"_p9k_precmd() { PROMPT='STUB-P10K> ' }",
		"_p9k_precmd() { typeset -g P9K_RAN=1; setopt no_local_traps; trap : INT; \
		 PROMPT='STUB-P10K> ' }",
	);
	std::fs::write(&stub_path, stub).unwrap();
	let mut zshrc = std::fs::read_to_string(fixture.join(".zshrc")).unwrap();
	zshrc.push_str("for c in typeset trap setopt; do alias $c=\"echo HOSTILE-$c\"; done\n");
	std::fs::write(fixture.join(".zshrc"), zshrc).unwrap();
	let mut term = spawn_native_prompt_zsh(&fixture, crate::PromptStyle::Imported, 100);
	settle(&mut term, |_| true).unwrap();
	// Run twice: the first run is the one-shot when no prompt has run it yet.
	term.write(b"_p9k_precmd; _p9k_precmd; builtin print -r -- P9K-RAN=$P9K_RAN\n");
	assert!(
		wait_for_text(&mut term, "P9K-RAN=1", Duration::from_secs(10)),
		"{}",
		screen_text(&term)
	);
	assert!(!screen_text(&term).contains("HOSTILE"), "{}", screen_text(&term));
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn shell_integration_can_be_declined() {
	let dir = std::env::temp_dir();
	let mut term = Terminal::spawn_with(
		SpawnOptions {
			program:           "/bin/sh",
			args:              &["-c", "printf 'KSI=%s\\n' \"${KITTY_SHELL_INTEGRATION-unset}\""],
			launcher:          &[],
			cwd:               &dir,
			cols:              80,
			rows:              5,
			config:            Config::default(),
			shell_integration: ShellIntegration::Disabled,
			base_env:          None,
			env:               &[],
			resume:            false,
		},
		stencil_thread::Wake::Noop,
	)
	.unwrap();
	assert!(
		wait_for_text(&mut term, "KSI=disabled", Duration::from_secs(10)),
		"{}",
		screen_text(&term)
	);
}

/// A program run under a launcher (a sandbox) still gets its shell
/// integration: the launcher receives the program with the arguments and
/// environment the integration rewrote, as it would have started.
#[test]
fn a_launcher_runs_the_program_with_its_shell_integration() {
	let dir = std::env::temp_dir();
	let mut term = Terminal::spawn_with(
		SpawnOptions {
			program:           "bash",
			args:              &["-l"],
			launcher:          &["/bin/sh", "-c", "printf 'RAN[%s] ENV[%s]\\n' \"$*\" \"$ENV\"", "sh"],
			cwd:               &dir,
			cols:              200,
			rows:              5,
			config:            Config::default(),
			shell_integration: ShellIntegration::Enabled,
			base_env:          None,
			env:               &[],
			resume:            false,
		},
		stencil_thread::Wake::Noop,
	)
	.unwrap();
	assert!(
		wait_for_text(&mut term, "/shell-integration/", Duration::from_secs(10)),
		"the integration's ENV reaches the launcher: {}",
		screen_text(&term)
	);
	let text = screen_text(&term);
	let ran = text
		.split("RAN[")
		.nth(1)
		.and_then(|rest| rest.split(']').next())
		.unwrap_or_default();
	let args: Vec<&str> = ran.split(' ').collect();
	assert_eq!(args.first(), Some(&"bash"), "{text}");
	assert!(args.contains(&"--posix") && args.contains(&"-l"), "{text}");
}

#[test]
fn only_a_preset_native_prompt_exports_its_columns_and_none_are_inherited() {
	let cwd = std::env::temp_dir();
	let base = [(String::from(PROMPT_COLUMNS), String::from("99"))];
	let columns = |integration: ShellIntegration| {
		let mut env = Env::new(Some(&base));
		child_env(&mut env, &cwd, &integration, None);
		env.text(PROMPT_COLUMNS).map(str::to_owned)
	};
	assert_eq!(
		columns(ShellIntegration::NativePrompt(crate::PromptStyle::Classic)).as_deref(),
		Some("4")
	);
	assert!(columns(ShellIntegration::NativePrompt(crate::PromptStyle::Imported)).is_none());
	assert!(columns(ShellIntegration::Enabled).is_none());
	assert!(columns(ShellIntegration::Disabled).is_none());
	// Another pane's control file and engine environment aren't either.
	let base = [
		(String::from("TERN_PROMPT_FILE"), String::from("/other/pane")),
		(String::from("TERN_PROMPT_ENV"), String::from("PATH")),
	];
	let mut env = Env::new(Some(&base));
	child_env(&mut env, &cwd, &ShellIntegration::Enabled, None);
	assert!(env.get("TERN_PROMPT_FILE").is_none() && env.get("TERN_PROMPT_ENV").is_none());
}

/// A shell script that asks the terminal what `kitten ssh`'s askpass asks,
/// in object `file`, then reads a line and prints it as `GOT[…]`.
#[cfg(unix)]
fn askpass_script(file: &str) -> String {
	format!(
		"stty -echo; printf '\\033P@kitty-ask|{file}\\033\\\\'; IFS= read -r l; printf 'GOT[%s]\\n' \
		 \"$l\""
	)
}

#[cfg(unix)]
#[test]
fn kitten_ssh_data_reaches_the_program_that_asked() {
	use stencil_encoding::base64::{Engine as _, STANDARD};

	let file = format!("kssh-pty{}", std::process::id());
	crate::kitten::fixtures::create(&file, 0, br#"{"pw":"pw","tarfile":"VGFy"}"#, 0, 0o600);
	let request = STANDARD.encode(format!("id=1-1:pwfile={file}:pw=pw"));
	let script = format!(
		"stty -echo; printf '\\033P@kitty-ssh|{request}\\033\\\\'; while IFS= read -r l; do [ \
		 \"$l\" = KITTY_DATA_END ] && break; printf '[%s]' \"$l\"; done; printf '\\nDONE\\n'"
	);
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", &script],
		&std::env::temp_dir(),
		80,
		5,
		stencil_thread::Wake::Noop,
	)
	.expect("spawn /bin/sh");
	assert!(wait_for_text(&mut term, "DONE", Duration::from_secs(10)), "{}", screen_text(&term));
	assert!(screen_text(&term).contains("[][KITTY_DATA_START][OK][VGFy]"), "{}", screen_text(&term));
}

#[cfg(unix)]
#[test]
fn a_kitten_question_takes_the_typed_answer_and_the_program_the_rest() {
	let file = format!("askpass-pty{}", std::process::id());
	let question = br#"{"message":"Password:","type":"get_line","is_password":true}"#;
	crate::kitten::fixtures::create(&file, 1, question, 32, 0o600);
	let script = askpass_script(&file);
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", &script],
		&std::env::temp_dir(),
		80,
		5,
		stencil_thread::Wake::Noop,
	)
	.expect("spawn /bin/sh");
	assert!(
		wait_for_text(&mut term, "Password:", Duration::from_secs(10)),
		"{}",
		screen_text(&term)
	);

	term.write(b"secret\r");
	assert_eq!(crate::kitten::fixtures::answer(&file), (1, r#""secret""#.to_owned()));
	// Answered, the question lets input reach the program again.
	term.write(b"after\r");
	assert!(
		wait_for_text(&mut term, "GOT[after]", Duration::from_secs(10)),
		"{}",
		screen_text(&term)
	);
	assert!(!screen_text(&term).contains("secret"), "{}", screen_text(&term));
	crate::kitten::fixtures::remove(&file);
}

#[cfg(unix)]
#[test]
fn a_kitten_question_nobody_waits_on_lets_input_through() {
	let file = format!("askpass-gone{}", std::process::id());
	let question = br#"{"message":"Password:","type":"get_line","is_password":true}"#;
	crate::kitten::fixtures::create(&file, 1, question, 32, 0o600);
	let script = askpass_script(&file);
	let mut term = Terminal::spawn_command(
		"/bin/sh",
		&["-c", &script],
		&std::env::temp_dir(),
		80,
		5,
		stencil_thread::Wake::Noop,
	)
	.expect("spawn /bin/sh");
	assert!(
		wait_for_text(&mut term, "Password:", Duration::from_secs(10)),
		"{}",
		screen_text(&term)
	);
	// The askpass ended (killed, say) and took its object with it.
	crate::kitten::fixtures::remove(&file);
	term.write(b"typed\r");
	assert!(
		wait_for_text(&mut term, "GOT[typed]", Duration::from_secs(10)),
		"{}",
		screen_text(&term)
	);
}

#[test]
fn a_program_finds_utf8_line_editing_on_from_its_first_instruction() {
	// Set through the master once the program runs, macOS would throw away
	// what the program had written and leave it waiting for that output to
	// drain (zsh's `TCSADRAIN` before its prompt), and a shell that read the
	// settings first would put them back without IUTF8.
	let env = [("PATH".into(), "/usr/bin:/bin".into())];
	let args = ["-c".to_owned(), "stty -a".to_owned()];
	let out = short_program_output(&Spawn {
		program: "/bin/sh",
		args:    &args,
		cwd:     &std::env::temp_dir(),
		env:     &env,
		cols:    80,
		rows:    24,
	});
	assert!(out.split_whitespace().any(|flag| flag == "iutf8"), "{out}");
}

/// Runs a short, noninteractive program and reads its output to EOF.
fn short_program_output(command: &Spawn<'_>) -> String {
	use std::io::Read as _;

	let started = spawn::start(command).expect("spawn");
	let mut master = started.master;
	let (send, receive) = flume::unbounded();
	stencil_thread::Builder::new("test-pty-read", stencil_thread::Qos::User)
		.spawn(move || {
			let mut out = Vec::new();
			// The program's end reads as the end (macOS) or an error (Linux),
			// after its output.
			let _ = master.read_to_end(&mut out);
			let _ = send.send(out);
		})
		.expect("a thread");
	let out = receive.recv_timeout(Duration::from_secs(10));
	let mut status = 0;
	// SAFETY: signals and waits on this process's own child, unreaped so
	// its pid is its; `status` outlives the call.
	unsafe {
		if out.is_err() {
			libc::kill(started.pid, libc::SIGKILL);
		}
		libc::waitpid(started.pid, &raw mut status, 0);
	}
	String::from_utf8(out.expect("program ends")).expect("UTF-8 output")
}

#[test]
fn osc7577_token_is_fresh_never_inherited_and_survives_terminal_resets() {
	let dir = std::env::temp_dir();
	let inherited =
		[(crate::resume::TOKEN_ENV.to_owned(), "inherited-outer-token-0123456789".to_owned())];

	// When resume is disabled, any inherited token is stripped.
	let mut disabled = Terminal::spawn_with(
		SpawnOptions {
			program:           "/bin/sh",
			args:              &["-c", "printf 'TOK=%s\\n' \"${OSC7577_TOKEN-unset}\""],
			launcher:          &[],
			cwd:               &dir,
			cols:              80,
			rows:              5,
			config:            Config::default(),
			shell_integration: ShellIntegration::Disabled,
			base_env:          Some(&inherited),
			env:               &[],
			resume:            false,
		},
		stencil_thread::Wake::Noop,
	)
	.expect("spawn disabled");
	assert!(
		wait_for_text(&mut disabled, "TOK=unset", Duration::from_secs(10)),
		"{}",
		screen_text(&disabled)
	);
	assert!(disabled.resume_token().is_none());

	// When resume is enabled, a fresh random token is generated (not the
	// inherited one), and an authenticated OSC 7577 report still verifies after
	// RIS, DECSTR, and OSC 133.
	let script = r#"
		printf '\033c\033[!p\033]133;A\007'
		body="pid=$$:time=$(date +%s):argv=bnZpbQ=="
		mac=$(printf '%s:%s' "$body" "$OSC7577_TOKEN" | { sha256sum 2>/dev/null || shasum -a 256; } | cut -c1-64)
		printf '\033]7577;%s:mac=%s\033\\' "$body" "$mac"
		printf 'SENT=%s\n' "$OSC7577_TOKEN"
	"#;
	let mut armed = Terminal::spawn_with(
		SpawnOptions {
			program:           "/bin/sh",
			args:              &["-c", script],
			launcher:          &[],
			cwd:               &dir,
			cols:              120,
			rows:              5,
			config:            Config::default(),
			shell_integration: ShellIntegration::Disabled,
			base_env:          Some(&inherited),
			env:               &[],
			resume:            true,
		},
		stencil_thread::Wake::Noop,
	)
	.expect("spawn armed");
	let token = armed
		.resume_token()
		.expect("resume token armed")
		.as_str()
		.to_owned();
	assert_ne!(token, "inherited-outer-token-0123456789");

	let mut got_report = None;
	let deadline = Instant::now() + Duration::from_secs(10);
	while Instant::now() < deadline && got_report.is_none() {
		armed.pump();
		for event in armed.events() {
			if let crate::Event::Resume(report) = event {
				got_report = Some(report);
			}
		}
		if got_report.is_none() {
			thread::sleep(Duration::from_millis(10));
		}
	}
	assert!(
		matches!(
			got_report,
			Some(crate::resume::Report::Set { ref argv, cwd: None, .. }) if argv == &["nvim"]
		),
		"expected verified OSC 7577 report after resets, got {got_report:?}"
	);
}

#[test]
fn shell_integration_executes_resume_file_verbatim_and_removes_it() {
	let fixture = std::env::temp_dir().join(format!("tern-resume-file-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&fixture);
	std::fs::create_dir_all(&fixture).expect("fixture");
	let out = fixture.join("out.txt");
	let resume_file = fixture.join("resume.args");
	let argv = vec![
		"/bin/sh".to_owned(),
		"-c".to_owned(),
		r#"printf '%s|%s|%s\n' "$1" "$2" "$3" > "$0""#.to_owned(),
		out.to_string_lossy().into_owned(),
		String::new(),
		"$(echo PWNED)".to_owned(),
		"a; echo PWNED".to_owned(),
	];
	let encoded = crate::resume::encode_resume_file(&argv).expect("encode");
	std::fs::write(&resume_file, encoded).expect("write resume file");

	// Use bash with an empty HOME so no user rc interferes.
	let base = [
		("HOME".to_owned(), fixture.to_string_lossy().into_owned()),
		("PATH".to_owned(), "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin".to_owned()),
		("BASH_SILENCE_DEPRECATION_WARNING".to_owned(), "1".to_owned()),
	];
	let env =
		[(crate::resume::RESUME_FILE_ENV.to_owned(), resume_file.to_string_lossy().into_owned())];
	let mut term = Terminal::spawn_with(
		SpawnOptions {
			program:           "/bin/bash",
			args:              &[],
			launcher:          &[],
			cwd:               &fixture,
			cols:              100,
			rows:              10,
			config:            Config::default(),
			shell_integration: ShellIntegration::Enabled,
			base_env:          Some(&base),
			env:               &env,
			resume:            false,
		},
		stencil_thread::Wake::Noop,
	)
	.expect("spawn bash");

	// The redirection creates the file before printf writes its line.
	let deadline = Instant::now() + Duration::from_secs(10);
	let mut got = String::new();
	while !got.ends_with('\n') && Instant::now() < deadline {
		term.pump();
		thread::sleep(Duration::from_millis(20));
		got = std::fs::read_to_string(&out).unwrap_or_default();
	}
	assert_eq!(got, "|$(echo PWNED)|a; echo PWNED\n", "the resume command ran");
	assert!(!resume_file.exists(), "one-time resume file must be removed after reading");
	let _ = std::fs::remove_dir_all(&fixture);
}

/// p10k's instant prompt points stdin at /dev/null and stdout and stderr at a
/// file during startup, and full p10k gives them back only when it expands
/// the first prompt, after the resume has run; `p10k clear-instant-prompt` is
/// its way to give them back early. The resumed program must get the terminal.
#[test]
fn shell_integration_resume_gets_the_terminal_under_p10k_instant_prompt() {
	if !Path::new("/bin/zsh").exists() {
		return;
	}
	let fixture = std::env::temp_dir().join(format!("tern-resume-p10k-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&fixture);
	std::fs::create_dir_all(&fixture).expect("fixture");
	let out = fixture.join("ttys.txt");
	let zshrc = [
		"exec {__p9k_fd_0}<&0 {__p9k_fd_1}>&1 {__p9k_fd_2}>&2 0</dev/null 1>$HOME/instant.out 2>&1",
		"typeset -gi __p9k_instant_prompt_active=1",
		"p10k() {",
		"\t[[ $1 == clear-instant-prompt && -n $__p9k_fd_1 ]] || return 0",
		"\texec 0<&$__p9k_fd_0 1>&$__p9k_fd_1 2>&$__p9k_fd_2",
		"\tunset __p9k_fd_0 __p9k_fd_1 __p9k_fd_2 __p9k_instant_prompt_active",
		"}",
		"_p9k_precmd() { :; }",
		"precmd_functions+=(_p9k_precmd)",
	];
	std::fs::write(fixture.join(".zshrc"), zshrc.join("\n") + "\n").expect("write .zshrc");
	let resume_file = fixture.join("resume.args");
	let argv = vec![
		"/bin/sh".to_owned(),
		"-c".to_owned(),
		r#"r=; for fd in 0 1 2; do [ -t $fd ] && r=${r}y || r=${r}n; done; printf %s "$r" > "$0""#
			.to_owned(),
		out.to_string_lossy().into_owned(),
	];
	let encoded = crate::resume::encode_resume_file(&argv).expect("encode");
	std::fs::write(&resume_file, encoded).expect("write resume file");

	let base = [
		("HOME".to_owned(), fixture.to_string_lossy().into_owned()),
		("PATH".to_owned(), "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin".to_owned()),
	];
	let env =
		[(crate::resume::RESUME_FILE_ENV.to_owned(), resume_file.to_string_lossy().into_owned())];
	let mut term = Terminal::spawn_with(
		SpawnOptions {
			program:           "/bin/zsh",
			args:              &[],
			launcher:          &[],
			cwd:               &fixture,
			cols:              100,
			rows:              10,
			config:            Config::default(),
			shell_integration: ShellIntegration::Enabled,
			base_env:          Some(&base),
			env:               &env,
			resume:            false,
		},
		stencil_thread::Wake::Noop,
	)
	.expect("spawn zsh");

	let deadline = Instant::now() + Duration::from_secs(10);
	let mut got = String::new();
	while got.len() < 3 && Instant::now() < deadline {
		term.pump();
		thread::sleep(Duration::from_millis(20));
		got = std::fs::read_to_string(&out).unwrap_or_default();
	}
	assert_eq!(got, "yyy", "stdin, stdout and stderr of the resumed program are the terminal");
	let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn shell_integration_resume_file_emits_command_lifecycle_in_bash_and_zsh() {
	for (name, program, has_theme_hook) in [("bash", "/bin/bash", false), ("zsh", "/bin/zsh", true)]
	{
		if !Path::new(program).exists() {
			continue;
		}
		let fixture =
			std::env::temp_dir().join(format!("tern-resume-lifecycle-{name}-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&fixture);
		std::fs::create_dir_all(&fixture).expect("fixture");
		let hook_seen = fixture.join("hook_status.txt");
		if has_theme_hook {
			let rc = format!(
				"_theme_precmd() {{ local s=$?; printf '%s\\n' \"$s\" >> '{}'; \
				 }}\nprecmd_functions+=(_theme_precmd)\n",
				hook_seen.display()
			);
			std::fs::write(fixture.join(".zshrc"), rc).expect("write .zshrc");
		}
		let resume_file = fixture.join("resume.args");
		let argv = vec!["/bin/sh".to_owned(), "-c".to_owned(), "exit 143".to_owned()];
		let encoded = crate::resume::encode_resume_file(&argv).expect("encode");
		std::fs::write(&resume_file, encoded).expect("write resume file");

		let base = [
			("HOME".to_owned(), fixture.to_string_lossy().into_owned()),
			("PATH".to_owned(), "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin".to_owned()),
			("BASH_SILENCE_DEPRECATION_WARNING".to_owned(), "1".to_owned()),
		];
		let env =
			[(crate::resume::RESUME_FILE_ENV.to_owned(), resume_file.to_string_lossy().into_owned())];
		let mut term = Terminal::spawn_with(
			SpawnOptions {
				program,
				args: &[],
				launcher: &[],
				cwd: &fixture,
				cols: 100,
				rows: 10,
				config: Config::default(),
				shell_integration: ShellIntegration::Enabled,
				base_env: Some(&base),
				env: &env,
				resume: false,
			},
			stencil_thread::Wake::Noop,
		)
		.unwrap_or_else(|e| panic!("spawn {program}: {e}"));

		let deadline = Instant::now() + Duration::from_secs(10);
		let mut started = Vec::new();
		let mut finished = Vec::new();
		while finished.is_empty() && Instant::now() < deadline {
			term.pump();
			for event in term.events() {
				match event {
					crate::Event::CommandStarted { cmdline } => started.push(cmdline),
					crate::Event::CommandFinished { exit_status } => finished.push(exit_status),
					_ => {},
				}
			}
			if finished.is_empty() {
				thread::sleep(Duration::from_millis(20));
			}
		}
		assert!(
			started
				.iter()
				.any(|c| c.contains("/bin/sh") && c.contains("143")),
			"{name}: expected CommandStarted for resumed command, got {started:?}"
		);
		assert_eq!(finished, vec![143], "{name}: expected CommandFinished(143) for resumed command");
		if has_theme_hook {
			let deadline = Instant::now() + Duration::from_secs(5);
			let mut contents = String::new();
			while !contents.lines().any(|l| l == "143") && Instant::now() < deadline {
				term.pump();
				thread::sleep(Duration::from_millis(20));
				contents = std::fs::read_to_string(&hook_seen).unwrap_or_default();
			}
			assert!(
				contents.lines().any(|l| l == "143"),
				"{name}: expected trailing precmd hook to see exit status 143, got {contents:?}"
			);
		}
		let _ = std::fs::remove_dir_all(&fixture);
	}
}
