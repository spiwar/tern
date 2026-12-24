//! Panes that sleep ([`Sleep`]): a pane idle long enough, or one its user
//! puts to sleep ([`Request::Hibernate`]), has its screen and its program's
//! surface written to a cold snapshot on disk ([`ColdSnapshot`]) and its
//! program stopped, so its memory goes back to the system; windows keep
//! showing what it showed ([`Reply::Hibernated`]) and page its surface from
//! the snapshot ([`Request::SurfaceChunk`], [`Request::SurfaceSearch`])
//! without waking it. A pane sleeps only when its program provably resumes
//! ([`ResumeRecipe`]): an OSC 7577 record, an omp session file or an ACP
//! chat, never a guess. Typing into it, or [`Request::Wake`], runs its
//! program again on a terminal of its own ([`WakingPane::staging`]) that
//! replaces the frozen one only once the program drew, so a wake never
//! flashes a blank pane; a wake that fails leaves the pane asleep, nothing
//! lost.

use std::{
	collections::HashSet,
	fs::File,
	io::{Seek as _, SeekFrom},
};

use serde::{Deserialize, Serialize};
use stencil_term::{
	Config, DEFAULT_BLOCKS_PER_CHUNK, DecodedChunk, FrozenSurfaceArchive, FrozenSurfaceHeader,
	Screen, Surface, SurfaceId, SurfaceState,
};

use super::{persist::Launch, *};
use crate::{
	attention::AttentionState,
	daemon::wire::SurfaceSearchHit,
	session::{
		attach::Structure,
		shell_events::{ACP_SESSION_VAR, OMP_SESSION_VAR},
	},
};

/// The first bytes of a cold snapshot file.
const MAGIC: &[u8; 8] = b"THIB0001";
/// How often idle panes are looked over ([`Daemon::scan_idle`]).
pub(super) const SCAN_EVERY: Duration = Duration::from_secs(30);
/// How long a program gets to leave when asked over TSP, and a kept shell to
/// prompt again once it left.
const GRACE: Duration = Duration::from_secs(4);
/// How long a program gets to leave on SIGTERM: an omp cleans up for ten
/// seconds at most, unless it says otherwise ([`LEAVE_GRACE`]).
const STOP_GRACE: Duration = Duration::from_secs(15);
/// How much longer a program gets that closed its surface, so is leaving: an
/// omp may take two minutes to save a renewed login, lost if it is killed.
const LEAVE_GRACE: Duration = Duration::from_mins(2);
/// How long another job may hold the terminal once the program left a shell
/// that proves no prompt: a prompt hook is done by then, a job that follows
/// on the same line (`chat; editor`) is not.
const HOOK_GRACE: Duration = Duration::from_millis(500);
/// Input addressed to the previous job must not reach its successor.
const JOB_CHANGED: &str =
	"Input rejected: the foreground job changed while the pane was going to sleep";
/// Why a sleeping pane whose shell stayed goes back to that shell.
const KEPT_SHELL_BUSY: &str = "its kept shell runs another job";
/// How long the resumed program gets to identify itself and draw.
const WAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum memory per pane for input held through a stop or resume.
pub(super) const HELD_LIMIT: usize = 8 << 20;
/// The most CPU an idle pane's processes use between scans: one part in
/// fifty (2%).
const IDLE_CPU_PARTS: u128 = 50;
/// The newest cold chunks windows get with the frozen screen.
const TAIL_CHUNKS: usize = 2;
/// The environment variable a woken program finds set: it resumes after a
/// hibernation, not a restart.
pub(super) const RESUME_ENV: &str = "TERN_HIBERNATE_RESUME";
/// The zstd level of a snapshot's metadata, screen and scrollback.
const ZSTD_LEVEL: i32 = 3;
/// The largest section a snapshot file may claim (corruption guard).
const MAX_SECTION: u64 = 4 << 30;

/// One accepted OSC 7577 record as a cold snapshot keeps it
/// ([`ResumeRecord`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Record {
	/// Owning process id.
	pub(super) pid:           u32,
	/// Resume command and arguments.
	pub(super) argv:          Vec<String>,
	/// Explicit working directory from the report.
	pub(super) cwd:           Option<String>,
	/// Working directory of the owning process at acceptance.
	pub(super) process_cwd:   Option<String>,
	/// The owning process was the first on the pseudoterminal.
	pub(super) first_process: bool,
	/// Ancestor pids up to the pane's initial child.
	pub(super) ancestors:     Vec<u32>,
	/// OS user identity that accepted the report.
	pub(super) user:          String,
	/// OS process start stamp at acceptance.
	pub(super) started:       Option<u64>,
	/// When the owning process was first observed dead.
	pub(super) exited_at_ms:  Option<u64>,
}

impl From<&ResumeRecord> for Record {
	fn from(r: &ResumeRecord) -> Self {
		Self {
			pid:           r.pid,
			argv:          r.argv.clone(),
			cwd:           r.cwd.clone(),
			process_cwd:   r.process_cwd.clone(),
			first_process: r.first_process,
			ancestors:     r.ancestors.clone(),
			user:          r.user.clone(),
			started:       r.started,
			exited_at_ms:  r.exited_at_ms,
		}
	}
}

impl From<&Record> for ResumeRecord {
	fn from(r: &Record) -> Self {
		Self {
			pid:           r.pid,
			argv:          r.argv.clone(),
			cwd:           r.cwd.clone(),
			process_cwd:   r.process_cwd.clone(),
			first_process: r.first_process,
			ancestors:     r.ancestors.clone(),
			user:          r.user.clone(),
			started:       r.started,
			exited_at_ms:  r.exited_at_ms,
		}
	}
}

/// How a sleeping pane's program runs again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum ResumeRecipe {
	/// Exactly the record selected for launch and when it was saved.
	Osc7577(Box<Record>, Option<u64>),
	/// The omp session file it resumes.
	OmpSession(String),
	/// The ACP chat (`<agent>:<session>`) it resumes.
	AcpSession(String),
}

impl ResumeRecipe {
	/// Its OSC 7577 records (none for a chat).
	pub(super) fn records(&self) -> Vec<ResumeRecord> {
		match self {
			Self::Osc7577(record, _) => vec![ResumeRecord::from(record.as_ref())],
			Self::OmpSession(_) | Self::AcpSession(_) => Vec::new(),
		}
	}

	/// Whether it resumes the omp session at `file`. An omp names its session
	/// from the start but writes it with the first answer: until then its
	/// command starts a new one.
	fn needs(&self, file: &str) -> bool {
		match self {
			Self::Osc7577(record, _) => record.argv.iter().any(|arg| arg == file),
			Self::OmpSession(_) => true,
			Self::AcpSession(_) => false,
		}
	}

	/// When its OSC 7577 records were taken.
	pub(super) const fn saved_at_ms(&self) -> Option<u64> {
		match self {
			Self::Osc7577(_, saved) => *saved,
			Self::OmpSession(_) | Self::AcpSession(_) => None,
		}
	}
}

/// What a cold snapshot says of its pane besides the screen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ColdMeta {
	/// Identity of this freeze, retained across daemon restarts.
	pub(super) snapshot:         u64,
	/// How its program runs again.
	pub(super) resume_recipe:    ResumeRecipe,
	/// The title its program set last.
	pub(super) title:            String,
	/// Its working directory.
	pub(super) cwd:              String,
	/// The program it ran.
	pub(super) program:          String,
	/// That program's arguments.
	pub(super) args:             Vec<String>,
	/// Columns, as its windows last asked.
	pub(super) cols:             u16,
	/// Rows, as its windows last asked.
	pub(super) rows:             u16,
	/// The pixel size of its grid (0: unknown).
	pub(super) pixels:           (u16, u16),
	/// The omp session file its program reported.
	pub(super) omp_session_file: Option<String>,
	/// That file's modification time (ms) and size when the pane went to
	/// sleep: unchanged, the waking omp adopts the frozen surface.
	pub(super) omp_file_stat:    Option<(u64, u64)>,
	/// The ACP chat its program reported.
	pub(super) acp_session:      Option<String>,
	/// It stays after its program exits.
	pub(super) keep_open:        bool,
	/// It is pinned awake.
	pub(super) keep_awake:       bool,
	/// The shell command it ran.
	pub(super) command:          Option<String>,
	/// The unsent text of its surface's composer.
	pub(super) draft:            Option<String>,
	/// Its program showed a session surface ([`ColdSnapshot`]'s archive).
	pub(super) has_surface:      bool,
	/// Its archived inline surface had a `dock` region.
	#[serde(default)]
	pub(super) has_dock:         bool,
	/// Its program showed the alternate screen.
	pub(super) alt_screen:       bool,
	/// Where paging the frozen screen's scrollback starts (`scrollback_end`).
	#[serde(default)]
	pub(super) history_lines:    u64,
	/// Restored lazily for a hidden tab: wakes automatically when first shown.
	#[serde(default)]
	pub(super) wake_on_show:     bool,
	/// Unix milliseconds when it went to sleep.
	pub(super) hibernated_at_ms: u64,
}

/// A cold snapshot file: [`MAGIC`], then four sections, each a u64
/// little-endian length and its bytes: the [`ColdMeta`] (JSON, zstd), the
/// screen ([`Screen::save`], or [`Screen::save_bare`] beside a surface
/// archive; zstd), the scrollback ([`Screen::save_history`]; zstd) and the
/// surface archive ([`FrozenSurfaceArchive::encode`]; empty without one),
/// whose chunks are read without the rest.
pub(super) struct ColdSnapshot;

/// What a whole cold snapshot holds: its metadata, screen, scrollback and
/// surface archive.
pub(super) type ColdParts = (ColdMeta, Vec<u8>, Vec<u8>, Option<FrozenSurfaceArchive>);

impl ColdSnapshot {
	/// Writes a snapshot to `path` at once and privately (a temporary file
	/// beside it, renamed).
	///
	/// # Errors
	/// When it cannot be encoded or written.
	pub(super) fn save(
		path: &Path,
		meta: &ColdMeta,
		screen: &[u8],
		history: &[u8],
		archive: &[u8],
	) -> io::Result<()> {
		let meta = serde_json::to_vec(meta).map_err(io::Error::other)?;
		let meta = zstd::encode_all(meta.as_slice(), ZSTD_LEVEL)?;
		let screen = zstd::encode_all(screen, ZSTD_LEVEL)?;
		let history = zstd::encode_all(history, ZSTD_LEVEL)?;
		let sections = [meta.as_slice(), &screen, &history, archive];
		let size = MAGIC.len() + sections.iter().map(|s| s.len() + 8).sum::<usize>();
		let mut out = Vec::with_capacity(size);
		out.extend_from_slice(MAGIC);
		for section in sections {
			let len = u64::try_from(section.len()).map_err(io::Error::other)?;
			out.extend_from_slice(&len.to_le_bytes());
			out.extend_from_slice(section);
		}
		state::write(path, &out)
	}

	/// The metadata of the snapshot at `path`.
	///
	/// # Errors
	/// When it cannot be read or is no snapshot.
	#[cfg(test)]
	pub(super) fn load_meta(path: &Path) -> io::Result<ColdMeta> {
		let mut file = open(path)?;
		meta_of(&read_section(&mut file)?)
	}

	/// The whole snapshot at `path`.
	///
	/// # Errors
	/// When it cannot be read or is no snapshot.
	pub(super) fn load_full(path: &Path) -> io::Result<ColdParts> {
		let mut file = open(path)?;
		let meta = meta_of(&read_section(&mut file)?)?;
		let screen = zstd::decode_all(read_section(&mut file)?.as_slice())?;
		let history = zstd::decode_all(read_section(&mut file)?.as_slice())?;
		let archive = archive_of(&read_section(&mut file)?)?;
		Ok((meta, screen, history, archive))
	}

	/// Reads only the indexed compressed chunk, skipping the other sections.
	pub(super) fn chunk(path: &Path, chunk: u32) -> io::Result<Option<Vec<u8>>> {
		let mut file = open(path)?;
		for _ in 0..3 {
			skip_section(&mut file)?;
		}
		let len = section_len(&mut file)?;
		if len == 0 {
			return Ok(None);
		}
		FrozenSurfaceArchive::read_chunk(&mut file, len, chunk)
	}

	/// The surface archive of an opened snapshot alone (`None`: the
	/// pane showed no surface), its screen and scrollback skipped.
	///
	/// # Errors
	/// When it cannot be read or is no snapshot.
	pub(super) fn load_archive(mut file: File) -> io::Result<Option<FrozenSurfaceArchive>> {
		for _ in 0..3 {
			skip_section(&mut file)?;
		}
		archive_of(&read_section(&mut file)?)
	}

	/// Removes the snapshot at `path`.
	pub(super) fn remove(path: &Path) {
		match std::fs::remove_file(path) {
			Ok(()) => {},
			Err(error) if error.kind() == io::ErrorKind::NotFound => {},
			Err(error) => {
				tracing::warn!(path = %path.display(), %error, "cannot remove a cold pane snapshot");
			},
		}
	}

	/// Removes the snapshots (and leftover temporary files) in `dir` whose
	/// names `keep` lacks: those of panes gone while the daemon was not
	/// there to remove them.
	pub(super) fn gc_orphans(dir: &Path, keep: &HashSet<String>) {
		let Ok(entries) = std::fs::read_dir(dir) else {
			return;
		};
		for entry in entries.flatten() {
			let name = entry.file_name();
			let Some(name) = name.to_str() else {
				continue;
			};
			if name.starts_with("pane-") && !keep.contains(name) {
				tracing::debug!(name, "removing an orphaned cold pane snapshot");
				Self::remove(&entry.path());
			}
		}
	}
}

/// The snapshot file at `path`, past its [`MAGIC`].
fn open(path: &Path) -> io::Result<File> {
	let mut file = File::open(path)?;
	let mut magic = [0; 8];
	io::Read::read_exact(&mut file, &mut magic)?;
	if &magic == MAGIC {
		Ok(file)
	} else {
		Err(io::Error::new(io::ErrorKind::InvalidData, "not a cold pane snapshot"))
	}
}

/// The length of the next section of `file`.
fn section_len(file: &mut File) -> io::Result<u64> {
	let mut len = [0; 8];
	io::Read::read_exact(file, &mut len)?;
	let len = u64::from_le_bytes(len);
	if len > MAX_SECTION {
		return Err(io::Error::new(io::ErrorKind::InvalidData, "a cold snapshot section too large"));
	}
	Ok(len)
}

/// The next section of `file`.
fn read_section(file: &mut File) -> io::Result<Vec<u8>> {
	let len = section_len(file)?;
	let mut bytes = Vec::new();
	io::Read::read_to_end(&mut io::Read::take(file, len), &mut bytes)?;
	if u64::try_from(bytes.len()).ok() == Some(len) {
		Ok(bytes)
	} else {
		Err(io::Error::new(io::ErrorKind::UnexpectedEof, "a cold snapshot cut short"))
	}
}

/// Skips the next section of `file`.
fn skip_section(file: &mut File) -> io::Result<()> {
	let len = i64::try_from(section_len(file)?).map_err(io::Error::other)?;
	file.seek(SeekFrom::Current(len))?;
	Ok(())
}

/// The [`ColdMeta`] a snapshot's first section holds.
fn meta_of(section: &[u8]) -> io::Result<ColdMeta> {
	let json = zstd::decode_all(section)?;
	serde_json::from_slice(&json).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// The surface archive a snapshot's last section holds.
fn archive_of(section: &[u8]) -> io::Result<Option<FrozenSurfaceArchive>> {
	if section.is_empty() {
		return Ok(None);
	}
	FrozenSurfaceArchive::decode(section)
		.map(Some)
		.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "a malformed surface archive"))
}

/// The generation-unique file name of pane `pane`'s cold snapshot `snapshot`.
pub(super) fn snapshot_name(pane: u64, snapshot: u64) -> String {
	format!("pane-{pane}-{snapshot}.snap")
}

/// What windows show of a sleeping pane: its surface snapshot's header,
/// its last screen and the indices of chunks embedded in that screen.
#[derive(Clone)]
pub(super) struct Frozen {
	/// The surface snapshot's header ([`FrozenSurfaceArchive::encode_header`];
	/// empty without a surface).
	pub(super) header:        Bytes,
	/// Its last screen ([`Screen::save`]), the surface's newest chunks in it.
	pub(super) tail_screen:   Bytes,
	/// How many cold chunks the snapshot holds.
	pub(super) tail_chunks:   u32,
	/// Indices of the chunks already embedded in `tail_screen`.
	pub(super) loaded_chunks: Vec<u32>,
}

/// A pane on its way to sleep: its snapshot is written, its program asked
/// to stop; its output reaches nobody.
pub(super) struct HibernatingPane {
	/// The complete checkpoint, already safe to persist.
	pub(super) cold:     HibernatedPane,
	/// The job asked to stop.
	job:                 process::Job,
	/// The pane runs inside an interactive shell (catches replacement jobs in
	/// compound lines even when shell integration is absent).
	interactive:         bool,
	/// Its integrated interactive shell stays to run the resume command once
	/// OSC 133 proves it returned to its prompt.
	shell_kept:          bool,
	/// OS start stamp of the shell process captured before stopping the job.
	shell_started:       Option<u64>,
	/// OSC 133 prompt start count before stopping the job.
	prompts_before:      usize,
	/// Scrollback line push count before stopping the job.
	pushed_before:       u64,
	/// Whether the shell was already at an OSC 133 prompt when hibernate began.
	was_at_prompt:       bool,
	/// When to stop waiting for the program to exit voluntarily or, once it
	/// `left`, for its shell to settle.
	pub(super) deadline: Instant,
	/// The program was seen gone.
	left:                bool,
	/// The surface the program showed when it was asked to stop.
	surface:             Option<SurfaceId>,
	/// The program outlasted its time with that surface closed, and got
	/// [`LEAVE_GRACE`].
	leaving:             bool,
	/// We asked over TSP and have not yet sent SIGTERM.
	cooperative:         bool,
	/// Only explicit hibernation permits forcible termination.
	manual:              bool,
	/// A wake was requested while the job was stopping.
	wake:                bool,
}

/// A sleeping pane.
pub(super) struct HibernatedPane {
	/// The snapshot file.
	pub(super) snapshot_path:      PathBuf,
	/// Its name.
	pub(super) snapshot_name:      String,
	/// What the snapshot says of the pane (sizes follow its windows).
	pub(super) meta:               ColdMeta,
	/// What windows show.
	pub(super) frozen:             Frozen,
	/// Why the last wake failed.
	pub(super) wake_error:         Option<String>,
	/// Its integrated interactive shell, idle at its prompt, when it stayed.
	pub(super) kept_shell:         Option<Terminal>,
	/// OS start stamp of `kept_shell` for `exec`/PID-reuse verification.
	pub(super) kept_shell_started: Option<u64>,
	/// True only for panes lazily restored on a hidden tab: wake on first show.
	pub(super) wake_on_show:       bool,
	/// Input accepted since shutdown, including across failed wake attempts.
	pub(super) pending:            PendingInput,
}

/// One queued input request, tagged with whether its sender was a CLI script
/// at admission time so disconnected scripts are still retired on wake error.
struct QueuedInput {
	from:    u64,
	is_cli:  bool,
	request: Request,
}

/// Already-authorized input, in arrival order, charged for payload and
/// request storage (even mouse events must cost something).
#[derive(Default)]
pub(super) struct PendingInput {
	requests: Vec<QueuedInput>,
	bytes:    usize,
	/// Script Inspect calls waiting for delivery or explicit rejection.
	fences:   Vec<(u64, u64)>,
}

impl PendingInput {
	/// Whether handing off this pane would strand undelivered input.
	pub(super) const fn is_empty(&self) -> bool {
		self.requests.is_empty()
	}

	/// Holds this script's Inspect until its preceding input is resolved.
	pub(super) fn defer_inspect(&mut self, from: u64, id: u64) {
		self.fences.push((from, id));
	}

	fn cost(request: &Request) -> usize {
		let payload = match request {
			Request::Input { bytes, .. } => bytes.len(),
			Request::Key { key, .. } => key.len(),
			Request::Paste { text, flavors, .. } => {
				text.len()
					+ std::mem::size_of_val(flavors.as_slice())
					+ flavors
						.iter()
						.map(|(mime, bytes)| mime.len() + bytes.len())
						.sum::<usize>()
			},
			Request::Mouse { .. } => 0,
			_ => unreachable!("only input is held"),
		};
		size_of::<QueuedInput>() + payload
	}

	fn charge(&self, request: &Request) -> Result<usize, &'static str> {
		let charge = Self::cost(request);
		if charge > HELD_LIMIT - self.bytes {
			return Err("Cannot accept more input until the pane wakes");
		}
		Ok(charge)
	}
}

/// A pane whose program runs again, out of sight until it drew.
pub(super) struct WakingPane {
	/// The sleeping pane, intact: a wake that fails goes back to it.
	pub(super) hibernated:  HibernatedPane,
	/// The terminal the program runs on.
	pub(super) staging:     Terminal,
	/// When it started.
	pub(super) started:     Instant,
	/// The original draft was sent and awaits a composer update.
	redrafting:             bool,
	/// A login shell must have handed the terminal to a new foreground job.
	interactive:            bool,
	/// The line its fresh shell is typed at its first prompt.
	pub(super) typed:       Option<String>,
	/// The one-time `TERN_RESUME_FILE` it started with.
	pub(super) resume_file: Option<PathBuf>,
}

/// Whether and how a pane sleeps.
pub(super) enum Sleep {
	/// It runs.
	Awake,
	/// It is going to sleep.
	Hibernating(Box<HibernatingPane>),
	/// It sleeps.
	Hibernated(Box<HibernatedPane>),
	/// It is waking.
	Waking(Box<WakingPane>),
}

/// [`Sleep`] without what it holds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
	/// [`Sleep::Awake`].
	Awake,
	/// [`Sleep::Hibernating`].
	Hibernating,
	/// [`Sleep::Hibernated`]; whether pointer events wake it (its program
	/// showed the alternate screen or no surface: the window cannot scroll
	/// it alone).
	Hibernated(bool),
	/// [`Sleep::Waking`].
	Waking,
}

impl Sleep {
	/// Input this pane has not yet delivered for connection `from`.
	pub(super) fn held_by(&mut self, from: u64) -> Option<&mut PendingInput> {
		let pending = &mut self.input_target()?.pending;
		pending
			.requests
			.iter()
			.any(|entry| entry.from == from)
			.then_some(pending)
	}

	/// Removes queued input when its pane closes or is replaced.
	pub(super) fn take_pending(&mut self) -> Option<PendingInput> {
		self.input_target().map(|h| std::mem::take(&mut h.pending))
	}

	/// Checkpoint that owns input until the pane is live again, including
	/// during the interval between requesting and observing shutdown.
	fn input_target(&mut self) -> Option<&mut HibernatedPane> {
		match self {
			Self::Awake => None,
			Self::Hibernating(h) => Some(&mut h.cold),
			Self::Hibernated(h) => Some(h),
			Self::Waking(w) => Some(&mut w.hibernated),
		}
	}

	/// Which it is.
	pub(super) fn phase(&self) -> Phase {
		match self {
			Self::Awake => Phase::Awake,
			Self::Hibernating(_) => Phase::Hibernating,
			Self::Hibernated(h) => Phase::Hibernated(h.meta.alt_screen || !h.meta.has_surface),
			Self::Waking(_) => Phase::Waking,
		}
	}

	/// It runs.
	pub(super) const fn is_awake(&self) -> bool {
		matches!(self, Self::Awake)
	}

	/// It is going to sleep or waking: the loop checks it often.
	pub(super) const fn changing(&self) -> bool {
		matches!(self, Self::Hibernating(_) | Self::Waking(_))
	}

	/// Its cold snapshot's name, while it has one.
	pub(super) fn snapshot_name(&self) -> Option<&str> {
		match self {
			Self::Awake => None,
			Self::Hibernating(h) => Some(&h.cold.snapshot_name),
			Self::Hibernated(h) => Some(&h.snapshot_name),
			Self::Waking(w) => Some(&w.hibernated.snapshot_name),
		}
	}

	/// Its cold snapshot, while it has one.
	pub(super) fn snapshot_path(&self) -> Option<&Path> {
		match self {
			Self::Awake => None,
			Self::Hibernating(h) => Some(&h.cold.snapshot_path),
			Self::Hibernated(h) => Some(&h.snapshot_path),
			Self::Waking(w) => Some(&w.hibernated.snapshot_path),
		}
	}
}

/// The link of a sleeping pane's stand-in terminal ([`asleep_term`]):
/// nothing runs behind it, so what would reach a program goes nowhere (the
/// daemon routes a sleeping pane's input to its wake instead).
struct Asleep;

impl stencil_term::Link for Asleep {
	fn write(&mut self, _bytes: &[u8]) {}

	fn resize(&mut self, _cols: u16, _rows: u16, _width: u16, _height: u16) {}

	fn paste(&mut self, _text: &str, _flavors: Vec<(String, Vec<u8>)>) {}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}
}

/// The terminal a sleeping pane holds in place of its program's: one cell,
/// no process, no scrollback.
pub(super) fn asleep_term() -> Terminal {
	Terminal::remote(Screen::new(1, 1), Asleep, &Inbox::new())
}

/// What freezing a screen writes to disk.
pub(super) struct Freezing {
	/// The screen, excluding the archived surface's document only.
	pub(super) screen:  Vec<u8>,
	/// Its scrollback.
	pub(super) history: Vec<u8>,
	/// Its session surface, chunked.
	pub(super) archive: Option<FrozenSurfaceArchive>,
}

/// `screen` frozen: its session surface chunked apart from the rest at
/// `screen.surface_clock()`. Returns `None` if an active inline surface could
/// not be archived (e.g. a chunk or dock exceeded `MAX_UNPACKED`).
pub(super) fn freeze(screen: &Screen) -> Option<Freezing> {
	let archived = match screen.surfaces().active_inline() {
		Some(surface) => {
			let archive = FrozenSurfaceArchive::from_surface_at(
				surface,
				&HashMap::<String, f32>::new(),
				DEFAULT_BLOCKS_PER_CHUNK,
				screen.surface_clock(),
			)?;
			Some((surface.key(), archive))
		},
		None => None,
	};
	let saved = screen.save_hibernated(archived.as_ref().map(|(key, _)| *key));
	let archive = archived.map(|(_, archive)| archive);
	Some(Freezing { screen: saved, history: screen.save_history(), archive })
}

/// What windows show of a pane frozen as `screen` (its transcript in `archive`)
/// on a screen of `config`: the screen with the surface's newest chunks.
pub(super) fn tail(
	screen: &[u8],
	archive: Option<&FrozenSurfaceArchive>,
	config: Config,
) -> Frozen {
	let Some(archive) = archive else {
		return Frozen {
			header:        Bytes::new(),
			tail_screen:   Bytes::copy_from_slice(screen),
			tail_chunks:   0,
			loaded_chunks: Vec::new(),
		};
	};
	let chunks = &archive.header.chunks;
	let newest: Vec<u32> = chunks[chunks.len().saturating_sub(TAIL_CHUNKS)..]
		.iter()
		.map(|chunk| chunk.index)
		.collect();
	let decoded: Vec<DecodedChunk> = newest
		.iter()
		.filter_map(|&index| archive.decode_chunk(index))
		.collect();
	let (tail_screen, loaded_chunks) = match Screen::restore(screen, config) {
		Ok(mut tail) => {
			tail.load_hibernated_surface(&archive.header, &decoded);
			let loaded = decoded.iter().map(|c| c.index).collect();
			(Bytes::from(tail.save()), loaded)
		},
		Err(error) => {
			tracing::warn!(%error, "cannot read a frozen screen back");
			(Bytes::copy_from_slice(screen), Vec::new())
		},
	};
	Frozen {
		header: Bytes::from(archive.encode_header()),
		tail_screen,
		tail_chunks: u32::try_from(chunks.len()).unwrap_or(u32::MAX),
		loaded_chunks,
	}
}

/// `file`'s modification time (Unix ms) and size.
fn file_stat(file: &str) -> Option<(u64, u64)> {
	let meta = std::fs::metadata(file).ok()?;
	let modified = meta
		.modified()
		.ok()?
		.duration_since(SystemTime::UNIX_EPOCH)
		.ok()?;
	Some((u64::try_from(modified.as_millis()).ok()?, meta.len()))
}

/// Whether the omp session `meta` names is as it was when the pane went
/// to sleep: its frozen surface is still what the omp would draw.
fn session_unchanged(meta: &ColdMeta) -> bool {
	meta
		.omp_session_file
		.as_deref()
		.is_none_or(|file| meta.omp_file_stat.is_some() && file_stat(file) == meta.omp_file_stat)
}

fn interactive_shell(p: &Pane) -> bool {
	!p.args.iter().any(|arg| arg == "-c") && state::Flavor::of(&p.program).is_some()
}

fn foreground_group(term: &Terminal) -> Option<u32> {
	u32::try_from(term.foreground_pgid()?).ok()
}

/// The retained shell has handed the terminal to a new job.
fn shell_busy(shell: &Terminal) -> bool {
	foreground_group(shell).is_some_and(|group| group > 1 && Some(group) != shell.child_pid())
}

fn foreground(term: &Terminal, interactive: bool) -> Option<process::Job> {
	process::Job::foreground(term.child_pid()?, foreground_group(term)?, interactive)
}

/// The line a kept interactive shell (`program`) is typed to resume what
/// `launch` resumes, with [`RESUME_ENV`]`=1` scoped to that command: a chat's
/// typed reopen, else the OSC 7577 command quoted for that shell.
fn kept_line(program: &str, launch: &Launch) -> Option<String> {
	let flavor = state::Flavor::of(program)?;
	let line = launch
		.typed
		.clone()
		.or_else(|| flavor.argv_line(launch.resume_argv.as_deref()?))?;
	Some(flavor.with_env(RESUME_ENV, "1", &line))
}

/// Whether `arg` names a known script interpreter whose `argv[1]` identifies
/// the program running under it.
fn is_script_interpreter(arg: &str) -> bool {
	let Some(name) = Path::new(arg).file_name().and_then(|s| s.to_str()) else {
		return false;
	};
	matches!(name, "bun" | "node" | "nodejs" | "sh" | "bash" | "zsh") || name.starts_with("python")
}

/// Whether `actual_argv` is running the OSC 7577 program recorded in
/// `expected_argv`: exact basename match on `argv[0]` (and script `argv[1]` if
/// recorded via an interpreter), or a known script interpreter running
/// `expected_argv[0]` in `argv[1]`. Never matches arbitrary argument paths
/// such as `cat /tmp/myprog`.
pub(super) fn matches_osc7577_program(expected_argv: &[String], actual_argv: &[String]) -> bool {
	let Some(expected) = expected_argv.first() else {
		return false;
	};
	let Some(expected_name) = Path::new(expected).file_name() else {
		return false;
	};
	let Some(actual_first) = actual_argv.first() else {
		return false;
	};
	if Path::new(actual_first).file_name() == Some(expected_name) {
		if is_script_interpreter(expected)
			&& let Some(expected_script) = expected_argv.get(1).filter(|a| !a.starts_with('-'))
		{
			return actual_argv.get(1).and_then(|a| Path::new(a).file_name())
				== Path::new(expected_script).file_name();
		}
		return true;
	}
	is_script_interpreter(actual_first)
		&& actual_argv.get(1).and_then(|a| Path::new(a).file_name()) == Some(expected_name)
}

/// Latest OSC 1337 user variable value reported on `screen` for `name`.
fn screen_user_var<'a>(screen: &'a Screen, name: &str) -> Option<&'a str> {
	screen
		.user_vars()
		.iter()
		.rev()
		.find(|(k, _)| k == name)
		.map(|(_, v)| v.as_str())
}

/// Whether `screen` has reported the expected omp session file.
fn screen_has_omp_session(screen: &Screen, expected: &str) -> bool {
	let Some(reported) = screen_user_var(screen, OMP_SESSION_VAR).and_then(state::session_file)
	else {
		return false;
	};
	reported == expected
		|| std::fs::canonicalize(reported)
			.ok()
			.zip(std::fs::canonicalize(expected).ok())
			.is_some_and(|(a, b)| a == b)
}

/// Whether `screen` has reported the expected ACP session handle.
fn screen_has_acp_session(screen: &Screen, expected: &str) -> bool {
	screen_user_var(screen, ACP_SESSION_VAR).and_then(state::acp_session) == Some(expected)
}

/// Positive proof that `pid` is still the original shell executable (not
/// exited, PID-reused, or replaced via `exec`).
fn is_same_shell(pid: Option<u32>, started: Option<u64>, program: &str) -> bool {
	let Some(pid) = pid else {
		return false;
	};
	if !process::same_alive(pid, started) {
		return false;
	}
	let Some(expected) = state::Flavor::of(program) else {
		return false;
	};
	process::name(pid).and_then(|name| state::Flavor::of(&name)) == Some(expected)
}

/// Whether an integrated shell has reached a fresh OSC 133 prompt since
/// hibernation began.
fn fresh_prompt(screen: &Screen, h: &HibernatingPane) -> bool {
	state::at_prompt(screen)
		&& (!h.was_at_prompt
			|| screen.prompt_starts() > h.prompts_before
			|| screen.lines_pushed() > h.pushed_before)
}

/// Whether a retained shell has started a replacement foreground job or been
/// `exec`-replaced by another live executable.
fn kept_shell_replaced(shell: &Terminal, started: Option<u64>, program: &str) -> bool {
	shell_busy(shell)
		|| shell.screen().command_running()
		|| (shell
			.child_pid()
			.is_some_and(|pid| process::same_alive(pid, started))
			&& !is_same_shell(shell.child_pid(), started, program))
}

/// Whether a retained shell is still the original integrated shell waiting at
/// its OSC 133 prompt.
fn kept_shell_ready(shell: &Terminal, started: Option<u64>, program: &str) -> bool {
	shell.integrated()
		&& !shell.output_closed()
		&& is_same_shell(shell.child_pid(), started, program)
		&& !shell_busy(shell)
		&& state::at_prompt(shell.screen())
}

/// CPU time delta (ns) between two consecutive per-process samples.
///
/// Counts `cur_ns - prev_ns` for processes present in both samples with the
/// same `(pid, started)` and full `cur_ns` for newly spawned processes.
/// Returns `None` if any previously sampled process disappeared, had its PID
/// reused, or its counter went backwards (discontinuous / not calm).
pub(super) fn cpu_delta(prev: &[(u32, u64, u64)], cur: &[(u32, u64, u64)]) -> Option<u64> {
	for &(pid, started, _) in prev {
		if !cur
			.iter()
			.any(|&(cpid, cstarted, _)| cpid == pid && cstarted == started)
		{
			return None;
		}
	}
	let mut total = 0u64;
	for &(pid, started, cur_ns) in cur {
		if let Some(&(_, _, prev_ns)) = prev
			.iter()
			.find(|&&(ppid, pstarted, _)| ppid == pid && pstarted == started)
		{
			total = total.saturating_add(cur_ns.checked_sub(prev_ns)?);
		} else {
			total = total.saturating_add(cur_ns);
		}
	}
	Some(total)
}

/// Builds a [`Reply::Hibernated`] from its components (shared between live
/// broadcasts and pre-flight frame-size checks).
fn build_hibernated_reply(
	pane: u64,
	meta: &ColdMeta,
	frozen: &Frozen,
	keep_awake: bool,
	wake_error: Option<String>,
	instance: u64,
) -> Reply {
	Reply::Hibernated {
		pane,
		snapshot: meta.snapshot,
		title: meta.title.clone(),
		cwd: meta.cwd.clone(),
		cols: meta.cols,
		rows: meta.rows,
		omp_session_file: meta.omp_session_file.clone(),
		keep_awake,
		header: frozen.header.clone(),
		tail_screen: frozen.tail_screen.clone(),
		tail_chunks: frozen.tail_chunks,
		loaded_chunks: frozen.loaded_chunks.clone(),
		wake_error,
		instance,
		history_lines: meta.history_lines,
	}
}

/// The panes of `layouts` (window keys' structures) that only tabs not
/// shown hold: a restore may leave them asleep.
pub(super) fn background_panes(layouts: &BTreeMap<String, String>) -> HashSet<u64> {
	let (mut shown, mut hidden) = (HashSet::new(), HashSet::new());
	for layout in layouts.values() {
		let Ok(structure) = serde_json::from_str::<Structure>(layout) else {
			continue;
		};
		for tab in &structure.tabs {
			let into = if Some(tab.id) == structure.active {
				&mut shown
			} else {
				&mut hidden
			};
			into.extend(tab.root.leaves());
			into.insert(tab.focus);
		}
	}
	hidden.retain(|pane| !shown.contains(pane));
	hidden
}

impl Pane {
	/// The sleeping pane windows show, while it sleeps or wakes.
	pub(super) fn frozen(&self) -> Option<&HibernatedPane> {
		match &self.sleep {
			Sleep::Hibernated(h) => Some(h),
			Sleep::Waking(w) => Some(&w.hibernated),
			Sleep::Awake | Sleep::Hibernating(_) => None,
		}
	}

	/// The sleeping pane windows show, to change.
	pub(super) fn frozen_mut(&mut self) -> Option<&mut HibernatedPane> {
		match &mut self.sleep {
			Sleep::Hibernated(h) => Some(h),
			Sleep::Waking(w) => Some(&mut w.hibernated),
			Sleep::Awake | Sleep::Hibernating(_) => None,
		}
	}

	/// The title its program set last.
	pub(super) fn title(&self) -> &str {
		self
			.frozen()
			.map_or_else(|| self.term.screen().title(), |h| h.meta.title.as_str())
	}

	/// What a window at [`wire::HIBERNATE_LEVEL`] shows of it asleep.
	pub(super) fn hibernated_reply(&self, pane: u64) -> Option<Reply> {
		let h = self.frozen()?;
		Some(build_hibernated_reply(
			pane,
			&h.meta,
			&h.frozen,
			self.keep_awake,
			h.wake_error.clone(),
			self.instance,
		))
	}

	/// What an older window shows of it asleep: its last screen.
	pub(super) fn frozen_snapshot(&self, pane: u64) -> Option<Reply> {
		let h = self.frozen()?;
		Some(Reply::Snapshot {
			pane,
			cols: h.meta.cols,
			rows: h.meta.rows,
			exited: None,
			keep_open: self.keep_open,
			screen: h.frozen.tail_screen.clone(),
			instance: self.instance,
			restart_id: 0,
		})
	}

	/// Takes the size its windows ask while it sleeps or wakes, without
	/// waking it: false when it is not asleep.
	pub(super) fn resize_asleep(&mut self, cols: u16, rows: u16, width: u16, height: u16) -> bool {
		let Some(h) = self.frozen_mut() else {
			return false;
		};
		h.meta.cols = cols;
		h.meta.rows = rows;
		h.meta.pixels = (width, height);
		if let Some(shell) = &mut h.kept_shell {
			resize_term(shell, cols, rows, width, height);
		}
		if let Sleep::Waking(w) = &mut self.sleep {
			resize_term(&mut w.staging, cols, rows, width, height);
		}
		self.pixels = (width, height);
		self.state_dirty = true;
		true
	}
}

impl Daemon {
	/// Where cold snapshots go: beside the state file (`None` without one:
	/// no pane sleeps).
	fn hibernate_dir(&self) -> Option<PathBuf> {
		self.saves.store.hibernate_dir()
	}

	/// The configuration of screens read back from cold snapshots.
	fn cold_config(&self) -> Config {
		profile::config(
			self.defaults.looks.theme,
			self.defaults.looks.scrollback,
			self.mirror_lenses(),
		)
	}

	/// Whether a window shows pane `pane` of window key `window` (one that
	/// never said what it shows shows every pane it sees).
	fn pane_shown(&self, pane: u64, window: &str) -> bool {
		self.clients.values().any(|c| {
			c.conn.ready
				&& c.conn.kind.is_window()
				&& c.key.sees(window)
				&& (!c.view.said || c.view.shown.contains(&pane))
		})
	}

	/// The panes in front in some attached window: its shown tab's focused
	/// pane.
	fn focused_panes(&self) -> HashSet<u64> {
		self
			.clients
			.values()
			.filter(|c| c.conn.ready && c.conn.kind.is_window())
			.filter_map(|c| self.windows.layouts.get(&c.key.window))
			.filter_map(|layout| serde_json::from_str::<Structure>(layout).ok())
			.filter_map(|s| {
				let active = s.active?;
				s.tabs
					.iter()
					.find(|tab| tab.id == active)
					.map(|tab| tab.focus)
			})
			.collect()
	}

	/// Why pane `pane` may not go to sleep now (`manual`: its user asks),
	/// if anything keeps it awake.
	pub(super) fn sleep_blocker(&self, pane: u64, manual: bool) -> Option<&'static str> {
		let Some(p) = self.panes.get(&pane) else {
			return Some("no such pane");
		};
		let surfaces = p.term.screen().surfaces();
		let blocked = [
			(!p.sleep.is_awake(), "it sleeps or is changing"),
			(p.window == QUICK_WINDOW, "it is in the quick terminal"),
			(!manual && p.keep_awake, "it is pinned awake"),
			(p.exited.is_some() || !p.open, "its program ended"),
			(p.shadow.is_some(), "it mirrors a tmux pane"),
			(p.cc.is_some(), "it controls tmux"),
			(self.legacy_viewer(), "an attached window cannot show sleeping panes"),
			(p.plugin.is_some(), "it is a plugin block"),
			(self.casts.records(pane), "it is being recorded"),
			(self.waits.iter().any(|w| w.pane == pane), "a script waits on it"),
			(p.password_input(), "its program asks for a password"),
			(
				surfaces
					.active_inline()
					.and_then(|s| s.composer_draft())
					.is_some_and(|d| d.has_attachments),
				"its composer holds attachments",
			),
		];
		if let Some(&(_, reason)) = blocked.iter().find(|(on, _)| *on) {
			return Some(reason);
		}
		if manual {
			return None;
		}
		let idle = [
			(
				p.term
					.screen()
					.status()
					.current()
					.is_some_and(|record| record.state.under_way()),
				"its program works",
			),
			(
				matches!(p.attention.state(), AttentionState::Working | AttentionState::Waiting),
				"its program waits on its user",
			),
			(surfaces.page().is_some(), "its program shows a page"),
			(
				surfaces
					.live()
					.is_some_and(|s| s.state() == SurfaceState::Suspended),
				"its surface is suspended",
			),
		];
		idle.iter().find(|(on, _)| *on).map(|&(_, reason)| reason)
	}

	/// Can this host verify the foreground job both before and after sleep?
	fn supports_sleep() -> bool {
		HibernateSettings::supported_on(std::env::consts::OS)
	}

	/// How pane `p`'s program would run again, when it provably would: its
	/// OSC 7577 record, else the chat its program reported.
	fn resume_recipe(pane: u64, p: &Pane) -> Option<ResumeRecipe> {
		if !p.resume.is_empty()
			&& !stencil_os::user::is_elevated()
			&& let Some(user) = stencil_os::user::current_id()
		{
			let probe = Self::pane_state(pane, p, Bytes::new(), Bytes::new());
			if let Some(record) = state::select_resume(&probe, &user) {
				// Never fall through to a different record (or a stale chat)
				// once an owner has been selected.
				if record.exited_at_ms.is_some() || record.started.is_none() {
					return None;
				}
				return Some(ResumeRecipe::Osc7577(Box::new(Record::from(record)), probe.saved_at_ms));
			}
		}
		match p.handles.handle.as_ref()? {
			Handle::Omp(file) if Path::new(file).is_file() => {
				Some(ResumeRecipe::OmpSession(file.clone()))
			},
			Handle::Acp(session) => Some(ResumeRecipe::AcpSession(session.clone())),
			Handle::Omp(_) => None,
		}
	}

	/// How saved pane `saved`'s program would run again, when it provably
	/// would.
	fn saved_recipe(saved: &PaneState) -> Option<ResumeRecipe> {
		let user = (!stencil_os::user::is_elevated())
			.then(stencil_os::user::current_id)
			.flatten();
		if let Some(user) = user
			&& let Some(record) = state::select_resume(saved, &user)
		{
			return Some(ResumeRecipe::Osc7577(Box::new(Record::from(record)), saved.saved_at_ms));
		}
		if let Some(session) = &saved.acp_session {
			return Some(ResumeRecipe::AcpSession(session.clone()));
		}
		saved
			.omp_session_file
			.as_ref()
			.filter(|file| Path::new(file).is_file())
			.map(|file| ResumeRecipe::OmpSession(file.clone()))
	}

	/// `state` with what `meta` says of its sleeping pane.
	fn apply_meta(state: &mut PaneState, meta: &ColdMeta) {
		state.program.clone_from(&meta.program);
		state.args.clone_from(&meta.args);
		state.cwd.clone_from(&meta.cwd);
		state.cols = meta.cols;
		state.rows = meta.rows;
		(state.width, state.height) = meta.pixels;
		state.omp_session_file.clone_from(&meta.omp_session_file);
		state.acp_session.clone_from(&meta.acp_session);
		state.command.clone_from(&meta.command);
		state.cut_off = false;
		state.resume = meta.resume_recipe.records();
		state.saved_at_ms = meta.resume_recipe.saved_at_ms();
		state.exited = None;
		state.keep_open = meta.keep_open;
		state.keep_awake = meta.keep_awake;
	}

	/// Pane `pane` as a wake plans it from `meta`, with `screen` and
	/// `history` from its snapshot.
	pub(super) fn wake_state(
		pane: u64,
		p: &Pane,
		meta: &ColdMeta,
		screen: Bytes,
		history: Bytes,
	) -> PaneState {
		let mut state = Self::pane_state(pane, p, screen, history);
		Self::apply_meta(&mut state, meta);
		state
	}

	/// Sleeping pane `p` as the state file keeps it.
	pub(super) fn asleep_state(pane: u64, p: &Pane, h: &HibernatedPane) -> PaneState {
		let mut state = Self::pane_state(pane, p, h.frozen.tail_screen.clone(), Bytes::new());
		Self::apply_meta(&mut state, &h.meta);
		state.keep_open = p.keep_open;
		state.keep_awake = p.keep_awake;
		state.hibernated = true;
		state.hibernate_snapshot = Some(h.snapshot_path.to_string_lossy().into_owned());
		state.hibernate_draft.clone_from(&h.meta.draft);
		state
	}

	/// How `state`'s program runs again, when it does (not a login shell
	/// alone).
	fn launch_of(&self, state: &PaneState) -> Option<Launch> {
		Some(self.plan_launch(state, true)).filter(Launch::resumes)
	}

	/// What a cold snapshot says of pane `p`, about to sleep with `recipe`
	/// and `freezing`.
	fn cold_meta(p: &Pane, recipe: ResumeRecipe, freezing: &Freezing) -> ColdMeta {
		let screen = p.term.screen();
		let omp_session_file = match &p.handles.handle {
			Some(Handle::Omp(file)) => Some(file.clone()),
			_ => None,
		};
		ColdMeta {
			snapshot: epoch(),
			resume_recipe: recipe,
			title: screen.title().to_owned(),
			cwd: p.dir().to_string_lossy().into_owned(),
			program: p.program.clone(),
			args: p.args.clone(),
			cols: screen.cols(),
			rows: screen.rows(),
			pixels: p.pixels,
			omp_file_stat: omp_session_file.as_deref().and_then(file_stat),
			omp_session_file,
			acp_session: match &p.handles.handle {
				Some(Handle::Acp(session)) => Some(session.clone()),
				_ => None,
			},
			keep_open: p.keep_open,
			keep_awake: p.keep_awake,
			command: p.running.as_ref().map(|(line, _)| line.clone()),
			draft: screen
				.surfaces()
				.active_inline()
				.and_then(|s| s.composer_draft())
				.map(|d| d.text)
				.filter(|text| !text.is_empty()),
			has_surface: freezing.archive.is_some(),
			has_dock: freezing.archive.is_some()
				&& screen
					.surfaces()
					.active_inline()
					.is_some_and(|s| s.doc().get("dock").is_some()),
			alt_screen: screen.alt_screen(),
			history_lines: scrollback_end(screen),
			wake_on_show: false,
			hibernated_at_ms: state::unix_now_ms(),
		}
	}

	/// An older window cannot generate input from a quiet frozen surface.
	fn legacy_viewer(&self) -> bool {
		self.clients.values().any(|client| {
			client.conn.ready
				&& client.conn.kind.is_window()
				&& client.conn.version < wire::HIBERNATE_LEVEL
		})
	}

	/// Resolves the program, not merely its shell or any descendant that
	/// happened to publish a resume record.
	pub(super) fn sleep_candidate(
		&self,
		pane: u64,
		manual: bool,
	) -> Result<(ResumeRecipe, process::Job), &'static str> {
		let p = self.panes.get(&pane).ok_or("no such pane")?;
		if !self.defaults.hibernate.enabled {
			return Err("hibernation is off (Settings › Agents › Hibernation)");
		}
		if !Self::supports_sleep() {
			return Err("this platform cannot identify the foreground job for hibernation");
		}
		if p.resume.is_empty() && p.handles.handle.is_none() {
			return Err("nothing would resume its program");
		}
		if let Some(reason) = self.sleep_blocker(pane, manual) {
			return Err(reason);
		}
		let recipe = Self::resume_recipe(pane, p).ok_or("nothing would resume its program")?;
		let job = foreground(&p.term, interactive_shell(p))
			.ok_or("cannot identify a single foreground job")?;
		let owns = match &recipe {
			ResumeRecipe::Osc7577(r, _) => r.pid == job.pid && r.started == Some(job.started),
			ResumeRecipe::OmpSession(_) => {
				process::argv(job.pid).is_some_and(|args| state::runs_omp(&args))
			},
			ResumeRecipe::AcpSession(_) => {
				process::argv(job.pid).is_some_and(|args| state::runs_acp(&args))
			},
		};
		if !owns {
			return Err("the resume command does not belong to the foreground job");
		}
		Ok((recipe, job))
	}

	/// Whether a user can put the pane to sleep, independent of its idle timer.
	pub(super) fn can_sleep(&self, pane: u64) -> bool {
		self.sleep_candidate(pane, true).is_ok() && self.hibernate_dir().is_some()
	}

	/// Sends a changed capability or pin to windows, and remembers it for
	/// panes whose programs just lost their resume record.
	pub(super) fn update_sleep_state(&mut self, pane: u64) {
		let Some(p) = self.panes.get(&pane) else {
			return;
		};
		let state = (self.can_sleep(pane), p.keep_awake);
		if self.sleep_states.get(&pane).copied().unwrap_or_default() == state {
			return;
		}
		self.sleep_states.insert(pane, state);
		let (can_sleep, keep_awake) = state;
		self.tell_pane_at(pane, &Reply::SleepState { pane, can_sleep, keep_awake }, |level| {
			level >= wire::HIBERNATE_LEVEL
		});
	}

	/// Refresh capabilities whose blockers can change without pane output
	/// (e.g. a recording, another window, or a session file disappearing).
	pub(super) fn refresh_sleep_states(&mut self) {
		let ids: Vec<_> = self
			.panes
			.iter()
			.filter_map(|(&id, p)| {
				(p.keep_awake
					|| !p.resume.is_empty()
					|| p.handles.handle.is_some()
					|| self.sleep_states.contains_key(&id))
				.then_some(id)
			})
			.collect();
		for pane in ids {
			self.update_sleep_state(pane);
		}
	}

	/// Rereads the user's hibernation settings. Turning hibernation on or
	/// off changes every pane's sleep capability, which windows hear at once
	/// ([`Self::refresh_sleep_states`]).
	pub(super) fn reload_hibernate(&mut self) {
		let settings = Settings::load().hibernate;
		let toggled = settings.enabled != self.defaults.hibernate.enabled;
		self.defaults.hibernate = settings;
		if toggled {
			self.refresh_sleep_states();
		}
	}

	/// Looks the panes over ([`SCAN_EVERY`]): those idle past the user's
	/// settings, quiet and worth the memory go to sleep.
	pub(super) fn scan_idle(&mut self) {
		if !Self::supports_sleep() {
			return;
		}
		self.reload_hibernate();
		let settings = self.defaults.hibernate.clone();
		if !settings.enabled
			|| (settings.idle_minutes == 0 && settings.visible_idle_minutes == 0)
			|| self.legacy_viewer()
			|| self.life.upgrade.is_some()
		{
			return;
		}
		let focused = self.focused_panes();
		let pressure = process::memory_pressure_high();
		let ids: Vec<u64> = self.panes.keys().copied().collect();
		for pane in ids {
			if focused.contains(&pane) {
				if let Some(p) = self.panes.get_mut(&pane) {
					p.last_cpu = None;
				}
				continue;
			}
			let Some(p) = self.panes.get(&pane) else {
				continue;
			};
			let minutes = if self.pane_shown(pane, &p.window) {
				settings.visible_idle_minutes
			} else {
				settings.idle_minutes
			};
			let limit = Duration::from_secs(u64::from(minutes) * 60);
			if minutes == 0 || p.wrote_at.elapsed() < limit || p.last_input_at.elapsed() < limit {
				if let Some(p) = self.panes.get_mut(&pane) {
					p.last_cpu = None;
				}
				continue;
			}
			let Ok((recipe, job)) = self.sleep_candidate(pane, false) else {
				if let Some(p) = self.panes.get_mut(&pane) {
					p.last_cpu = None;
				}
				continue;
			};
			let Some(p) = self.panes.get_mut(&pane) else {
				continue;
			};
			let now = Instant::now();
			let (samples, rss) = process::tree_usage(job.pid, !pressure && settings.min_rss_mb != 0);
			let calm = match (&samples, p.last_cpu.as_ref()) {
				(Some(cur), Some((prev, at))) => {
					let elapsed = now.duration_since(*at).as_nanos();
					elapsed > 0
						&& cpu_delta(prev, cur)
							.is_some_and(|delta| u128::from(delta) * IDLE_CPU_PARTS < elapsed)
				},
				_ => false,
			};
			p.last_cpu = samples.map(|s| (s, now));
			if calm
				&& (pressure || rss >= u64::from(settings.min_rss_mb) << 20)
				&& let Err(reason) = self.put_to_sleep(pane, false, recipe, job)
			{
				tracing::debug!(pane, reason, "pane stays awake");
			}
		}
	}

	/// Requests manual hibernation, reporting refusal to the caller.
	pub(super) fn begin_hibernate(&mut self, pane: u64) -> Result<(), String> {
		let (recipe, job) = self.sleep_candidate(pane, true)?;
		self.put_to_sleep(pane, true, recipe, job)
	}

	/// Writes a complete checkpoint before asking the verified job to stop.
	pub(super) fn put_to_sleep(
		&mut self,
		pane: u64,
		manual: bool,
		recipe: ResumeRecipe,
		job: process::Job,
	) -> Result<(), String> {
		let dir = self
			.hibernate_dir()
			.ok_or("no state directory to put panes to sleep in")?;
		let clock = self.clock();
		if let Some(p) = self.panes.get_mut(&pane) {
			p.term.set_surface_clock(clock);
		}
		let p = self.panes.get(&pane).ok_or("no such pane")?;
		let freezing = freeze(p.term.screen()).ok_or("its surface cannot be archived")?;
		let meta = Self::cold_meta(p, recipe, &freezing);
		let probe = Self::wake_state(pane, p, &meta, Bytes::new(), Bytes::new());
		let launch = self
			.launch_of(&probe)
			.ok_or("its program cannot be started again")?;
		let interactive = interactive_shell(p);
		let shell_kept = interactive && p.term.integrated();
		if shell_kept && kept_line(&p.program, &launch).is_none() {
			return Err("its shell cannot resume this job in place".into());
		}
		let frozen = tail(&freezing.screen, freezing.archive.as_ref(), self.cold_config());
		let preview =
			build_hibernated_reply(pane, &meta, &frozen, p.keep_awake, None, p.instance + 1);
		if shared_frame(&preview, wire::MAX_FRAME + size_of::<u32>()).is_none() {
			return Err("its cold checkpoint exceeds the daemon frame limit".into());
		}
		let screen = p.term.screen();
		let prompts_before = screen.prompt_starts();
		let pushed_before = screen.lines_pushed();
		let was_at_prompt = state::at_prompt(screen);
		let shell_started = shell_kept
			.then(|| p.term.child_pid().and_then(process::started))
			.flatten();
		let surfaces = screen.surfaces();
		let surface = surfaces.live_id();
		let told = surfaces
			.live()
			.filter(|_| surfaces.features().hibernate)
			.map(|s| s.id().to_owned());
		let name = snapshot_name(pane, meta.snapshot);
		let path = dir.join(&name);
		let archive = freezing
			.archive
			.as_ref()
			.map_or_else(Vec::new, FrozenSurfaceArchive::encode);
		ColdSnapshot::save(&path, &meta, &freezing.screen, &freezing.history, &archive)
			.map_err(|error| format!("cannot write the pane snapshot: {error}"))?;
		drop(archive);
		drop(freezing);
		let p = self.panes.get_mut(&pane).expect("checkpointed pane");
		let cooperative = told.is_some();
		// Serialization can take time. Never send to a replacement job.
		if !job.alive() || foreground_group(&p.term) != Some(job.group) {
			ColdSnapshot::remove(&path);
			return Err("the foreground job changed while saving".into());
		}
		if let Some(sf) = told {
			let event = serde_json::json!({"ev": "hibernate", "sf": sf});
			p.term.respond(|s| s.surface_event(&event));
		} else if !job.signal(false) {
			ColdSnapshot::remove(&path);
			return Err("cannot stop the foreground job".into());
		}
		// From this point the original process may exit at any time. Input
		// can request a wake but must never cancel or discard the checkpoint.
		p.seq += 1;
		p.sent.invalidate(p.seq);
		p.state_dirty = true;
		p.sleep = Sleep::Hibernating(Box::new(HibernatingPane {
			cold: HibernatedPane {
				snapshot_path: path,
				snapshot_name: name,
				meta,
				frozen,
				wake_error: None,
				kept_shell: None,
				kept_shell_started: None,
				wake_on_show: false,
				pending: PendingInput::default(),
			},
			job,
			interactive,
			shell_kept,
			shell_started,
			prompts_before,
			pushed_before,
			was_at_prompt,
			deadline: Instant::now() + if cooperative { GRACE } else { STOP_GRACE },
			left: false,
			surface,
			leaving: false,
			cooperative,
			manual,
			wake: false,
		}));
		self.saves.dirty = true;
		self.saves.resume_dirty = true;
		tracing::info!(pane, manual, shell_kept, "pane going to sleep");
		Ok(())
	}

	/// Whether a pane is going to sleep or waking: the loop polls it often.
	pub(super) fn sleep_changing(&self) -> bool {
		self.panes.values().any(|p| p.sleep.changing())
	}

	/// Moves on the panes going to sleep or waking.
	pub(super) fn poll_sleepers(&mut self) {
		let changing: Vec<(u64, Phase)> = self
			.panes
			.iter()
			.filter(|(_, p)| p.sleep.changing())
			.map(|(&pane, p)| (pane, p.sleep.phase()))
			.collect();
		for (pane, phase) in changing {
			match phase {
				Phase::Hibernating => self.poll_hibernating(pane),
				Phase::Waking => self.poll_waking(pane),
				Phase::Awake | Phase::Hibernated(_) => {},
			}
		}
	}

	/// Waits for the actual program to leave, then for its shell to settle:
	/// prompt hooks may hold the terminal in between. Only a manual request
	/// can force a still-running job to exit after its grace period.
	fn poll_hibernating(&mut self, pane: u64) {
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		let Sleep::Hibernating(h) = &mut p.sleep else {
			return;
		};
		let _ = p.term.exit_status();
		let group = foreground_group(&p.term);
		let replaced = h.interactive
			&& group.is_some_and(|g| g > 1 && g != h.job.group && Some(g) != p.term.child_pid());
		if !h.job.alive() {
			if !h.left {
				h.left = true;
				h.deadline = Instant::now() + if h.shell_kept { GRACE } else { HOOK_GRACE };
			}
			if h.shell_kept {
				if p.term.output_closed() {
					h.shell_kept = false;
					self.finish_hibernate(pane);
					return;
				}
				if !is_same_shell(p.term.child_pid(), h.shell_started, &p.program) {
					if p
						.term
						.child_pid()
						.is_some_and(|pid| process::same_alive(pid, h.shell_started))
					{
						// Leave the other program live.
						self.cancel_sleep(pane, "its shell became another program");
						return;
					}
					h.shell_kept = false;
					self.finish_hibernate(pane);
					return;
				}
			}
			let settled = if h.shell_kept {
				group == p.term.child_pid() && fresh_prompt(p.term.screen(), h)
			} else {
				!replaced
			};
			if settled {
				self.finish_hibernate(pane);
			} else if Instant::now() >= h.deadline {
				// `chat; editor` did not return to a prompt. Do not stop the
				// editor, suppress its output or send it the chat's input.
				let reason = if replaced {
					"another job took its terminal"
				} else {
					"its shell did not prompt again"
				};
				self.cancel_sleep(pane, reason);
			}
			return;
		}
		if replaced {
			self.cancel_sleep(pane, "another job took its terminal");
			return;
		}
		if Instant::now() < h.deadline {
			return;
		}
		let surfaces = p.term.screen().surfaces();
		if !h.leaving
			&& h
				.surface
				.is_some_and(|key| !surfaces.get(key).is_some_and(Surface::is_open))
		{
			h.leaving = true;
			h.deadline = Instant::now() + LEAVE_GRACE;
			return;
		}
		if !h.cooperative && !h.manual {
			self.cancel_sleep(pane, "its program did not stop");
			return;
		}
		let force = !h.cooperative;
		h.cooperative = false;
		if force {
			h.manual = false;
		}
		h.deadline = Instant::now() + if force { GRACE } else { STOP_GRACE };
		if foreground_group(&p.term) != Some(h.job.group) || !h.job.signal(force) {
			tracing::warn!(pane, force, "cannot signal the stopping job");
		}
	}

	/// Return to the live stream, logging `reason`. Only the original job may
	/// receive pending input, never a shell prompt or a replacement
	/// foreground job.
	fn cancel_sleep(&mut self, pane: u64, reason: &str) {
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		tracing::info!(pane, reason, "pane sleep canceled");
		let (cold, original, was_asleep) = match std::mem::replace(&mut p.sleep, Sleep::Awake) {
			Sleep::Hibernating(h) => {
				let same = h.job.alive() && foreground_group(&p.term) == Some(h.job.group);
				(h.cold, same, false)
			},
			Sleep::Hibernated(mut h) => {
				p.term = h.kept_shell.take().expect("shell running another job");
				p.open = true;
				(*h, false, true)
			},
			_ => unreachable!("only a stopping job or a retained shell can cancel sleep"),
		};
		let now = Instant::now();
		p.wrote_at = now;
		p.last_input_at = now;
		p.instance += 1;
		p.seq += 1;
		p.sent.invalidate(p.seq);
		p.last_cpu = None;
		p.state_dirty = true;
		self.retire_snapshot(cold.snapshot_path);
		self.saves.dirty = true;
		self.saves.resume_dirty = true;
		// Theme changes passed it by while it was not awake.
		self.refresh_terminal_themes();
		self.answered(pane);
		self.publish_live(pane);
		self.update_sleep_state(pane);
		if was_asleep {
			self.emit(&Event::PaneWoke { pane });
			self.sync_panes();
		}
		self.resolve_input(pane, cold.pending, (!original).then_some(JOB_CHANGED));
	}

	/// Publishes pane `pane`'s live terminal after waking or canceling sleep:
	/// pulling windows receive a live checkpoint (`save_live`, metered through
	/// [`Self::sync_pane`]), and legacy push windows receive [`Self::announce`].
	fn publish_live(&mut self, pane: u64) {
		let Some(window) = self.panes.get(&pane).map(|p| p.window.clone()) else {
			return;
		};
		let pulling: Vec<u64> = self
			.clients
			.iter()
			.filter(|(_, c)| {
				c.conn.ready && c.conn.kind.is_window() && c.pulls() && c.key.sees(&window)
			})
			.map(|(&id, _)| id)
			.collect();
		let epoch = self.epoch;
		for client_id in pulling {
			self.sync_pane(client_id, pane, epoch, None, false);
		}
		self.announce(pane, None, |version| version < wire::PULL_LEVEL);
	}

	/// Delivers or rejects the whole batch before releasing any script
	/// inspections. Rechecking each fence also covers input to other panes.
	pub(super) fn resolve_input(&mut self, pane: u64, pending: PendingInput, error: Option<&str>) {
		if let Some(error) = error {
			let mut told = HashSet::new();
			for entry in pending.requests {
				if told.insert(entry.from) {
					self.send(entry.from, &Reply::SleepAnswer {
						id: 0,
						pane,
						error: Some(error.into()),
						input: true,
					});
				}
			}
		} else {
			for entry in pending.requests {
				self.deliver_input(entry.from, entry.request);
			}
		}
		for (from, id) in pending.fences {
			self.inspect(from, id);
		}
	}

	/// A script must receive a definitive failure, not leave a command
	/// behind to run on a future retry (even after disconnecting). Windows
	/// retain their pending edits.
	fn wake_error(&mut self, pane: u64, error: String) {
		let Some(h) = self.panes.get_mut(&pane).and_then(Pane::frozen_mut) else {
			return;
		};
		let pending = &mut h.pending;
		let mut told = HashSet::new();
		pending.requests.retain(|entry| {
			if !entry.is_cli {
				return true;
			}
			if told.insert(entry.from)
				&& let Some(client) = self.clients.get(&entry.from)
			{
				client.send(&Reply::SleepAnswer {
					id: 0,
					pane,
					error: Some(error.clone()),
					input: true,
				});
			}
			pending.bytes -= PendingInput::cost(&entry.request);
			false
		});
		let fences = std::mem::take(&mut pending.fences);
		h.wake_error = Some(error);
		self.tell_hibernated(pane);
		for (from, id) in fences {
			self.inspect(from, id);
		}
	}

	/// A fresh screen for pane `pane`'s kept shell, in place of the one its
	/// program filled, seeded at its OSC 133 prompt mark so wake can verify
	/// the shell remained idle at its prompt.
	fn kept_screen(&self, pane: u64) -> Option<Screen> {
		let p = self.panes.get(&pane)?;
		let screen = p.term.screen();
		let config = profile::daemon_config(
			self.defaults.looks.theme,
			self.defaults.looks.scrollback,
			self.lenses_for(pane),
		);
		let mut fresh = Screen::with_config(screen.cols(), screen.rows(), config);
		if let Some(token) = p.term.resume_token() {
			fresh.set_resume_token(token.clone());
		}
		self.dress(&mut fresh);
		fresh.feed(b"\x1b]133;A\x07");
		Some(fresh)
	}

	/// Pane `pane`'s program stopped: the pane sleeps, its terminal gone (or
	/// its shell kept, on a fresh screen) and its windows told.
	fn finish_hibernate(&mut self, pane: u64) {
		let keeps = matches!(
			self.panes.get(&pane).map(|p| &p.sleep),
			Some(Sleep::Hibernating(h)) if h.shell_kept
		);
		let fresh = keeps.then(|| self.kept_screen(pane)).flatten();
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		let Sleep::Hibernating(h) = std::mem::replace(&mut p.sleep, Sleep::Awake) else {
			return;
		};
		let HibernatingPane { mut cold, wake, shell_started, .. } = *h;
		let term = std::mem::replace(&mut p.term, asleep_term());
		let kept_shell = match fresh {
			Some(fresh) if !term.output_closed() => {
				let mut shell = term;
				drop(shell.events());
				*shell.screen_mut() = fresh;
				Some(shell)
			},
			_ => {
				drop(term);
				None
			},
		};
		let kept = kept_shell.is_some();
		p.open = false;
		p.exited = None;
		p.instance += 1;
		p.seq += 1;
		p.sent.invalidate(p.seq);
		p.typed = None;
		p.password = None;
		p.last_cpu = None;
		p.state_dirty = true;
		cold.kept_shell = kept_shell;
		cold.kept_shell_started = kept.then_some(shell_started).flatten();
		p.sleep = Sleep::Hibernated(Box::new(cold));
		p.attention.slept();
		self.saves.dirty = true;
		self.saves.resume_dirty = true;
		if !kept {
			self.prompts.close(pane);
		}
		tracing::info!(pane, kept, "pane asleep");
		self.tell_hibernated(pane);
		self.emit(&Event::PaneHibernated { pane });
		self.sync_panes();
		self.update_sleep_state(pane);
		if wake || self.legacy_viewer() {
			let _ = self.wake(pane);
		}
	}

	/// Tells pane `pane`'s windows at [`wire::HIBERNATE_LEVEL`] what it
	/// shows asleep.
	fn tell_hibernated(&mut self, pane: u64) {
		if let Some(reply) = self.panes.get(&pane).and_then(|p| p.hibernated_reply(pane)) {
			self.tell_pane_at(pane, &reply, |level| level >= wire::HIBERNATE_LEVEL);
		}
	}

	/// What a sleeping pane's program wrote while nobody listens: parsed
	/// on its terminal (a pane going to sleep, its kept shell, its waking
	/// program), never teed.
	pub(super) fn sleeper_output(&mut self, pane: u64) {
		let clock = self.clock();
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		match &mut p.sleep {
			Sleep::Awake => {},
			Sleep::Hibernating(_) => {
				p.term.set_surface_clock(clock);
				p.term.pump();
			},
			Sleep::Hibernated(h) => {
				if let Some(shell) = &mut h.kept_shell {
					shell.pump();
					if kept_shell_replaced(shell, h.kept_shell_started, &h.meta.program) {
						self.cancel_sleep(pane, KEPT_SHELL_BUSY);
						return;
					}
					drop(shell.events());
					if shell.output_closed()
						|| !shell
							.child_pid()
							.is_some_and(|pid| process::same_alive(pid, h.kept_shell_started))
					{
						tracing::debug!(pane, "a sleeping pane's kept shell ended");
						h.kept_shell = None;
						h.kept_shell_started = None;
					}
				}
			},
			Sleep::Waking(w) => {
				w.staging.set_surface_clock(clock);
				w.staging.pump();
				self.poll_waking(pane);
			},
		}
	}

	/// Accepts input exactly once, whether the program is stopping, asleep,
	/// waking, or already running. Accepted input survives failed resumes.
	pub(super) fn pane_input(&mut self, from: u64, pane: u64, request: Request) {
		let is_cli = self
			.clients
			.get(&from)
			.is_some_and(|c| c.conn.kind == ClientKind::Cli);
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		let mouse = matches!(request, Request::Mouse { .. });
		let Some(target) = p.sleep.input_target() else {
			self.deliver_input(from, request);
			return;
		};
		if mouse && target.meta.has_surface && !target.meta.alt_screen {
			return;
		}
		// Admission is atomic: a synchronous refusal must leave neither
		// input nor its byte charge behind for a later retry.
		let charge = match target.pending.charge(&request) {
			Ok(charge) => charge,
			Err(error) => {
				self.send(from, &Reply::SleepAnswer {
					id: 0,
					pane,
					error: Some(error.into()),
					input: true,
				});
				return;
			},
		};
		if let Err(error) = self.wake(pane) {
			self.send(from, &Reply::SleepAnswer { id: 0, pane, error: Some(error), input: true });
			return;
		}
		let target = self
			.panes
			.get_mut(&pane)
			.and_then(|p| p.sleep.input_target())
			.expect("accepted wake still pending until the next poll");
		target.pending.bytes += charge;
		target
			.pending
			.requests
			.push(QueuedInput { from, is_cli, request });
	}

	/// Wakes a pane, or schedules the wake immediately after shutdown.
	pub(super) fn wake(&mut self, pane: u64) -> Result<(), String> {
		let p = self.panes.get_mut(&pane).ok_or("no such pane")?;
		match &mut p.sleep {
			Sleep::Hibernating(h) => h.wake = true,
			Sleep::Hibernated(h)
				if h.kept_shell.as_ref().is_some_and(|shell| {
					kept_shell_replaced(shell, h.kept_shell_started, &h.meta.program)
				}) =>
			{
				self.cancel_sleep(pane, KEPT_SHELL_BUSY);
				return Err(JOB_CHANGED.into());
			},
			Sleep::Hibernated(_) => {
				if let Err(error) = self.begin_wake(pane) {
					tracing::warn!(pane, %error, "sleeping pane cannot wake");
					self.wake_error(pane, error.clone());
					return Err(error);
				}
			},
			Sleep::Waking(_) | Sleep::Awake => {},
		}
		Ok(())
	}

	/// [`Request::SetKeepAwake`].
	pub(super) fn set_keep_awake(&mut self, pane: u64, on: bool) {
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		self
			.sleep_states
			.entry(pane)
			.or_insert((false, p.keep_awake));
		p.keep_awake = on;
		if let Sleep::Hibernating(h) = &mut p.sleep {
			h.cold.meta.keep_awake = on;
		} else if let Some(h) = p.frozen_mut() {
			h.meta.keep_awake = on;
		}
		p.state_dirty = true;
		self.saves.dirty = true;
		self.sync_panes();
		self.update_sleep_state(pane);
	}

	/// Runs the saved program on a staging terminal, not yet visible to
	/// windows or eligible to receive input.
	fn begin_wake(&mut self, pane: u64) -> Result<(), String> {
		let p = self.panes.get(&pane).ok_or("no such pane")?;
		let h = p.frozen().ok_or("the pane is not asleep")?;
		if h
			.meta
			.omp_session_file
			.as_deref()
			.is_some_and(|file| h.meta.resume_recipe.needs(file) && !Path::new(file).is_file())
		{
			return Err("Session file was moved or deleted".into());
		}
		let (_, screen, history, archive) = ColdSnapshot::load_full(&h.snapshot_path)
			.map_err(|error| format!("Cannot read the sleeping pane: {error}"))?;
		let meta = &h.meta;
		let state = Self::wake_state(pane, p, meta, Bytes::from(screen), Bytes::from(history));
		let launch = self
			.launch_of(&state)
			.ok_or("Nothing resumes its program")?;
		let seed = state::seed(&state, self.cold_config());
		// Decode every chunk up front before touching the retained shell or
		// spawning: if any chunk is undecodable, skip adoption so the program
		// redraws cleanly rather than adopting a partial transcript.
		let adopt_chunks: Option<(FrozenSurfaceHeader, Vec<DecodedChunk>)> = archive
			.filter(|_| meta.has_surface && session_unchanged(meta))
			.and_then(|archive| {
				let mut chunks = Vec::with_capacity(archive.header.chunks.len());
				for chunk in &archive.header.chunks {
					let Some(decoded) = archive.decode_chunk(chunk.index) else {
						tracing::warn!(
							pane,
							chunk = chunk.index,
							"cannot decode cold chunk; skipping surface adoption"
						);
						return None;
					};
					chunks.push(decoded);
				}
				Some((archive.header, chunks))
			});
		let program = meta.program.clone();
		let line = kept_line(&program, &launch).and_then(|line| {
			let shell = h.kept_shell.as_ref()?;
			let cwd = shell.child_pid().and_then(process::cwd);
			if cwd.as_deref() == Some(&launch.cwd) {
				Some(line)
			} else {
				state::Flavor::of(&program)?.in_dir(&launch.cwd, &line)
			}
		});
		let (cols, rows, pixels, keep_open) = (meta.cols, meta.rows, meta.pixels, meta.keep_open);
		let (identity, window, prompt, limits) =
			(p.identity.clone(), p.window.clone(), p.prompt, p.limits);
		let kept_shell_started = h.kept_shell_started;
		if let Some(shell) = h.kept_shell.as_ref()
			&& kept_shell_replaced(shell, kept_shell_started, &program)
		{
			self.cancel_sleep(pane, KEPT_SHELL_BUSY);
			return Err(JOB_CHANGED.into());
		}
		let kept = self
			.panes
			.get_mut(&pane)
			.and_then(Pane::frozen_mut)
			.and_then(|h| {
				let shell = h.kept_shell.take()?;
				let started = h.kept_shell_started.take();
				(line.is_some() && kept_shell_ready(&shell, started, &program))
					.then_some((shell, started))
			});
		let interactive = kept.is_some() || launch.resume_argv.is_some() || launch.typed.is_some();
		let (mut staging, typed_now, kept_started, mut typed, resume_file) =
			if let Some((shell, started)) = kept {
				(shell, line, started, None, None)
			} else {
				let resume_file = launch
					.resume_argv
					.as_ref()
					.map(|argv| {
						self
							.resume_file_for(pane, argv)
							.ok_or("Cannot prepare the program's resume file")
					})
					.transpose()?;
				let spawn = Spawn {
					pane,
					cwd: launch.cwd.clone(),
					program: launch.program.clone(),
					args: launch.args.clone(),
					cols,
					rows,
					theme: None,
					keep_open,
					prompt,
					plugin: None,
					limits,
					reopens: None,
				};
				// Only the woken program finds `RESUME_ENV` set: a login shell's
				// typed line carries it, as a kept shell's does, so neither the
				// shell nor what it runs later takes itself for that program.
				let scoped = state::Flavor::of(&launch.program)
					.filter(|_| !launch.relaunched)
					.zip(launch.typed.as_deref())
					.map(|(flavor, line)| flavor.with_env(RESUME_ENV, "1", line));
				let env = if scoped.is_some() {
					Vec::new()
				} else {
					vec![(String::from(RESUME_ENV), String::from("1"))]
				};
				match self.spawn_term(&spawn, &identity, &window, resume_file.as_deref(), &env) {
					Ok(spawned) => (spawned.term, None, None, scoped.or(launch.typed), resume_file),
					Err(error) => {
						if let Some(path) = resume_file {
							let _ = std::fs::remove_file(path);
						}
						return Err(format!("Cannot start its program: {error}"));
					},
				}
			};
		resize_term(&mut staging, cols, rows, pixels.0, pixels.1);
		if let Some(seed) = seed {
			let screen = staging.screen_mut();
			screen.seed_surfaces(seed.surfaces.0, &seed.surfaces.1);
			if let Err(error) = screen.restore_history(&seed.history) {
				tracing::warn!(pane, %error, "cannot restore a waking pane's history");
			}
			let title: String = seed.title.chars().filter(|c| !c.is_control()).collect();
			if !title.is_empty() {
				screen.feed(format!("\x1b]2;{title}\x07").as_bytes());
			}
		}
		// An omp whose session is as it left it takes its frozen surface
		// back (`o` `adopt:true`) instead of drawing its transcript again.
		if let Some((header, chunks)) = adopt_chunks {
			staging
				.screen_mut()
				.load_hibernated_surface(&header, &chunks);
		}
		if let Some(line) = typed_now {
			// Re-verify the retained shell's identity and prompt state right
			// before typing into it. Never type into a replacement job.
			if kept_shell_replaced(&staging, kept_started, &program) {
				let h = self
					.panes
					.get_mut(&pane)
					.and_then(Pane::frozen_mut)
					.expect("retained shell still belongs to the sleeping pane");
				h.kept_shell = Some(staging);
				h.kept_shell_started = kept_started;
				self.cancel_sleep(pane, KEPT_SHELL_BUSY);
				return Err(JOB_CHANGED.into());
			}
			if !kept_shell_ready(&staging, kept_started, &program) {
				return Err("Retained shell is no longer at its prompt".into());
			}
			staging.write(format!("{line}\r").as_bytes());
		} else if !staging.integrated()
			&& let Some(line) = typed.take()
		{
			// Shells without OSC 133 integration never mark a prompt; match
			// `Pane::type_line` and write immediately on spawn.
			staging.write(format!("{line}\r").as_bytes());
		}
		let p = self.panes.get_mut(&pane).expect("waking pane");
		let Sleep::Hibernated(h) = std::mem::replace(&mut p.sleep, Sleep::Awake) else {
			unreachable!("only a sleeping pane starts waking")
		};
		let mut hibernated = *h;
		hibernated.wake_error = None;
		hibernated.wake_on_show = false;
		let instance = p.instance;
		p.sleep = Sleep::Waking(Box::new(WakingPane {
			hibernated,
			staging,
			started: Instant::now(),
			redrafting: false,
			interactive,
			typed,
			resume_file,
		}));
		tracing::info!(pane, "pane waking");
		self.tell_pane_at(pane, &Reply::Waking { pane, instance }, |level| {
			level >= wire::HIBERNATE_LEVEL
		});
		Ok(())
	}

	/// Commit only a live, identified program. An echoed command, a shell
	/// prompt, a successful exit and a timeout are not successful resumes.
	fn poll_waking(&mut self, pane: u64) {
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		let Sleep::Waking(w) = &mut p.sleep else {
			return;
		};
		if let Some(status) = w.staging.exit_status() {
			self.fail_wake(pane, format!("Resume exited with status {status}"));
			return;
		}
		if w.staging.output_closed() || w.started.elapsed() >= WAKE_TIMEOUT {
			self.fail_wake(pane, "The program did not resume".into());
			return;
		}
		if w.typed.is_some() {
			if (!w.staging.integrated() || state::at_prompt(w.staging.screen()))
				&& let Some(line) = w.typed.take()
			{
				w.staging.write(format!("{line}\r").as_bytes());
			}
			return;
		}
		let Some(job) = foreground(&w.staging, w.interactive) else {
			return;
		};
		let Some(argv) = process::argv(job.pid) else {
			return;
		};
		let meta = &w.hibernated.meta;
		let resumed = match &meta.resume_recipe {
			ResumeRecipe::Osc7577(record, _) => matches_osc7577_program(&record.argv, &argv),
			ResumeRecipe::OmpSession(expected) => {
				state::runs_omp(&argv) && screen_has_omp_session(w.staging.screen(), expected)
			},
			ResumeRecipe::AcpSession(expected) => {
				state::runs_acp(&argv) && screen_has_acp_session(w.staging.screen(), expected)
			},
		};
		if !resumed {
			return;
		}
		if meta.has_surface {
			let surfaces = w.staging.screen().surfaces();
			let Some(surface) = surfaces
				.live()
				.filter(|s| s.seq() >= 1 && (!meta.has_dock || s.doc().get("dock").is_some()))
			else {
				return;
			};
			// Restore an unsaved draft only when a writable prompt composer is
			// focused and empty — never paste into unfocused fields or open
			// login/ask dialogs.
			if let Some(text) = &meta.draft
				&& let Some(draft) = surface.composer_draft()
			{
				if draft.focused && draft.text.is_empty() && !w.redrafting {
					// A starting agent can prepend its own saved draft to early
					// input. Give it frame credit while no window draws staging.
					if surfaces.composer_unready() {
						let (key, seq) = (surface.key(), surface.seq());
						w.staging
							.respond(|screen| screen.surface_rendered(key, seq));
						return;
					}
					w.redrafting = true;
					w.staging.paste(text, Vec::new());
					return;
				}
				if w.redrafting && draft.text != *text {
					return;
				}
			}
		}
		self.finish_wake(pane);
	}

	/// Pane `pane`'s wake failed (`error`): it sleeps again as it did.
	fn fail_wake(&mut self, pane: u64, error: String) {
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		let Sleep::Waking(w) = std::mem::replace(&mut p.sleep, Sleep::Awake) else {
			return;
		};
		let WakingPane { hibernated, staging, resume_file, .. } = *w;
		drop(staging);
		if let Some(path) = resume_file {
			let _ = std::fs::remove_file(path);
		}
		tracing::warn!(pane, %error, "sleeping pane failed to wake");
		p.sleep = Sleep::Hibernated(Box::new(hibernated));
		self.wake_error(pane, error);
	}

	/// Pane `pane` is awake: its program's terminal takes the frozen one's
	/// place, its snapshot goes, its windows get its screen and its program
	/// what was held for it.
	fn finish_wake(&mut self, pane: u64) {
		let theme = self
			.panes
			.get(&pane)
			.and_then(|p| self.terminal_theme(pane, &p.window))
			.copied();
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		let Sleep::Waking(w) = std::mem::replace(&mut p.sleep, Sleep::Awake) else {
			return;
		};
		let WakingPane { hibernated, staging, resume_file, .. } = *w;
		drop(std::mem::replace(&mut p.term, staging));
		if let Some(theme) = theme {
			p.term.respond(|s| s.rebase_theme(theme));
		}
		let now = Instant::now();
		p.open = true;
		p.exited = None;
		p.wrote_at = now;
		p.last_input_at = now;
		p.instance += 1;
		p.seq += 1;
		p.sent.invalidate(p.seq);
		p.typed = None;
		p.resume.clear();
		p.resume_file = resume_file;
		p.last_cpu = None;
		p.password = None;
		p.state_dirty = true;
		let held = hibernated.pending;
		self.retire_snapshot(hibernated.snapshot_path);
		self.saves.dirty = true;
		self.saves.resume_dirty = true;
		tracing::info!(pane, "pane awake");
		self.prompt_open(pane);
		self.answered(pane);
		self.publish_live(pane);
		self.emit(&Event::PaneWoke { pane });
		self.sync_panes();
		self.update_sleep_state(pane);
		self.resolve_input(pane, held, None);
	}

	/// What pane `pane`'s fresh terminal raised while it woke: its events,
	/// hooks and shell state, as [`Daemon::output`] would have told them.
	fn answered(&mut self, pane: u64) {
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		let (events, hooks, observed, resume_changed, _) = answer(pane, p);
		self.saves.resume_dirty |= resume_changed;
		if let Some((state, new_prompt)) = observed {
			self.prompt_observe(pane, state, new_prompt);
		}
		for event in events {
			self.emit(&event);
		}
		for hook in hooks {
			self.hook(pane, hook);
		}
	}

	/// Brings client `from`'s mirror of sleeping pane `pane` into sync: what
	/// it shows asleep ([`Reply::Hibernated`], or the frozen screen for an
	/// older window), then [`Reply::Synced`].
	pub(super) fn sync_asleep(&mut self, from: u64, pane: u64, resuming: bool) {
		let (Some(client), Some(p)) = (self.clients.get(&from), self.panes.get(&pane)) else {
			return;
		};
		let Some(h) = p.frozen() else {
			return;
		};
		let limit = wire::MAX_FRAME + size_of::<u32>();
		let modern = client.conn.version >= wire::HIBERNATE_LEVEL;
		let reply = if modern {
			p.hibernated_reply(pane)
		} else {
			p.frozen_snapshot(pane)
		};
		let Some(frame) = reply.and_then(|reply| shared_frame(&reply, limit)) else {
			tracing::warn!(from, pane, "cold checkpoint exceeds the daemon frame limit");
			client.conn.tx.disconnect();
			return;
		};
		let mut frames = vec![frame];
		if modern {
			let state = Reply::SleepState { pane, can_sleep: false, keep_awake: p.keep_awake };
			frames.extend(shared_frame(&state, limit));
			if matches!(p.sleep, Sleep::Waking(_)) {
				frames.extend(shared_frame(&Reply::Waking { pane, instance: p.instance }, limit));
			}
		}
		let synced = Reply::Synced {
			pane,
			seq: p.seq,
			lines: h.meta.history_lines,
			replayed: false,
			gone: false,
			generation: h.meta.snapshot,
			child_pid: None,
		};
		frames.extend(shared_frame(&synced, limit));
		let client = self.clients.get_mut(&from).expect("syncing viewer");
		Self::send_sync(client, pane, frames, resuming, None);
	}

	/// Sleeping pane `pane`'s screen read back from its snapshot: with its
	/// scrollback when `scrollback`, its whole surface when `surfaces` (else
	/// the newest chunks).
	pub(super) fn cold_screen(
		&self,
		pane: u64,
		scrollback: bool,
		surfaces: bool,
	) -> io::Result<Screen> {
		let path = self
			.panes
			.get(&pane)
			.and_then(|p| p.frozen())
			.map(|h| h.snapshot_path.clone())
			.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the pane does not sleep"))?;
		let (_, screen, history, archive) = ColdSnapshot::load_full(&path)?;
		let mut cold = Screen::restore(&screen, self.cold_config())
			.map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
		if scrollback && let Err(error) = cold.restore_history(&history) {
			tracing::warn!(pane, %error, "cannot read a sleeping pane's history");
		}
		if let Some(archive) = archive {
			let chunks = &archive.header.chunks;
			let from = if surfaces {
				0
			} else {
				chunks.len().saturating_sub(TAIL_CHUNKS)
			};
			let decoded: Vec<DecodedChunk> = chunks[from..]
				.iter()
				.filter_map(|chunk| archive.decode_chunk(chunk.index))
				.collect();
			cold.load_hibernated_surface(&archive.header, &decoded);
		}
		Ok(cold)
	}

	/// Only serve the exact freeze the requesting mirror still names.
	fn shown_snapshot(&self, from: u64, pane: u64, snapshot: u64) -> Option<&Path> {
		let p = self.panes.get(&pane)?;
		let h = p.frozen()?;
		(h.meta.snapshot == snapshot && self.sees(from, &p.window)).then_some(&h.snapshot_path)
	}

	/// Reads one indexed chunk without loading the transcript.
	pub(super) fn surface_chunk(&self, from: u64, pane: u64, snapshot: u64, chunk: u32) {
		let bytes = self
			.shown_snapshot(from, pane, snapshot)
			.and_then(|path| {
				ColdSnapshot::chunk(path, chunk)
					.inspect_err(|error| tracing::warn!(pane, %error, "cannot read a cold chunk"))
					.ok()
					.flatten()
			})
			.map_or_default(Bytes::from);
		self.send(from, &Reply::SurfaceChunk { pane, snapshot, chunk, bytes });
	}

	/// Pins this exact file before dispatching; a wake and a new freeze
	/// can replace its path while the worker searches.
	pub(super) fn surface_search(
		&self,
		from: u64,
		id: u64,
		pane: u64,
		snapshot: u64,
		query: String,
		case_sensitive: bool,
		loaded: Vec<u32>,
	) {
		let Some(file) = self
			.shown_snapshot(from, pane, snapshot)
			.and_then(|path| open(path).ok())
		else {
			self.send(from, &Reply::SurfaceSearch { id, pane, snapshot, hits: Vec::new() });
			return;
		};
		let notes = Arc::clone(&self.notes);
		stencil_thread::pool(stencil_thread::Qos::Utility).spawn(move || {
			let hits = ColdSnapshot::load_archive(file)
				.inspect_err(|error| tracing::warn!(pane, %error, "cannot search a cold snapshot"))
				.ok()
				.flatten()
				.map_or_else(Vec::new, |archive| {
					archive
						.search_text(&query, case_sensitive, &loaded)
						.into_iter()
						.map(|hit| SurfaceSearchHit {
							chunk:    hit.chunk,
							block_id: hit.block_id,
							count:    hit.count,
						})
						.collect()
				});
			notes.send(Note::SurfaceSearch { from, id, pane, snapshot, hits });
		});
	}

	/// Schedules cold snapshot `path` for unlinking after the next persisted
	/// manifest commits; removes it immediately when no state is persisted.
	pub(super) fn retire_snapshot(&mut self, path: PathBuf) {
		if self.saves.stored || !self.windows.layouts.is_empty() {
			self.saves.retire_snapshots.push(path);
			self.saves.resume_dirty = true;
		} else {
			ColdSnapshot::remove(&path);
		}
	}

	/// Keeps `snapshot`'s filename from being removed by [`Self::gc_snapshots`].
	pub(super) fn retain_snapshot_name(&mut self, snapshot: Option<&str>) {
		if let Some(name) = snapshot
			.and_then(|p| Path::new(p).file_name())
			.and_then(|n| n.to_str())
		{
			self.saves.retained_snapshots.insert(name.to_owned());
		}
	}

	/// Removes the cold snapshots no pane holds (preserving any retained from
	/// failed restores).
	pub(super) fn gc_snapshots(&self) {
		let Some(dir) = self.hibernate_dir() else {
			return;
		};
		let mut keep: HashSet<String> = self
			.panes
			.values()
			.filter_map(|p| p.sleep.snapshot_name().map(str::to_owned))
			.collect();
		keep.extend(self.saves.retained_snapshots.iter().cloned());
		ColdSnapshot::gc_orphans(&dir, &keep);
	}

	/// Puts saved pane `saved` back asleep in window key `window`, as it
	/// slept when saved, from its snapshot: no program starts. False when
	/// the snapshot does not read.
	pub(super) fn restore_asleep(&mut self, saved: &PaneState, window: &str) -> bool {
		if !Self::supports_sleep() {
			return false;
		}
		let Some(path) = saved
			.hibernate_snapshot
			.as_deref()
			.map(PathBuf::from)
			.or_else(|| {
				Some(
					self
						.hibernate_dir()?
						.join(format!("pane-{}.snap", saved.pane)),
				)
			})
		else {
			return false;
		};
		let (mut meta, screen, _, archive) = match ColdSnapshot::load_full(&path) {
			Ok(parts) => parts,
			Err(error) => {
				tracing::warn!(id = saved.pane, %error, "cannot read a sleeping pane back");
				return false;
			},
		};
		meta.keep_open = saved.keep_open;
		meta.keep_awake = saved.keep_awake;
		meta.draft = saved.hibernate_draft.clone().or(meta.draft);
		meta.cols = saved.cols;
		meta.rows = saved.rows;
		meta.pixels = (saved.width, saved.height);
		let frozen = tail(&screen, archive.as_ref(), self.cold_config());
		let name = path.file_name().map_or_else(
			|| snapshot_name(saved.pane, meta.snapshot),
			|name| name.to_string_lossy().into_owned(),
		);
		let wake_on_show = meta.wake_on_show;
		self.insert_asleep(saved, window, HibernatedPane {
			snapshot_path: path,
			snapshot_name: name,
			meta,
			frozen,
			wake_error: None,
			kept_shell: None,
			kept_shell_started: None,
			wake_on_show,
			pending: PendingInput::default(),
		});
		true
	}

	/// Restores saved pane `saved` of a tab not shown asleep, its snapshot
	/// made from its saved screen, when its program provably resumes: it
	/// starts only once somebody looks. False when it starts as usual, as
	/// the quick terminal's always do: they never sleep.
	pub(super) fn restore_lazily(&mut self, saved: &PaneState, window: &str) -> bool {
		if !Self::supports_sleep()
			|| window == QUICK_WINDOW
			|| saved.plugin.is_some()
			|| saved.exited.is_some()
			|| saved.keep_awake
		{
			return false;
		}
		let Some(dir) = self.hibernate_dir() else {
			return false;
		};
		let Some(recipe) = Self::saved_recipe(saved) else {
			return false;
		};
		let Ok(mut screen) = Screen::restore(&saved.screen, self.cold_config()) else {
			return false;
		};
		if !self.plan_launch(saved, screen.command_running()).resumes() {
			return false;
		}
		if !saved.history.is_empty()
			&& let Err(error) = screen.restore_history(&saved.history)
		{
			tracing::warn!(id = saved.pane, %error, "cannot restore pane history");
		}
		let Some(freezing) = freeze(&screen) else {
			return false;
		};
		let meta = ColdMeta {
			snapshot:         epoch(),
			resume_recipe:    recipe,
			title:            screen.title().to_owned(),
			cwd:              saved.cwd.clone(),
			program:          saved.program.clone(),
			args:             saved.args.clone(),
			cols:             saved.cols,
			rows:             saved.rows,
			pixels:           (saved.width, saved.height),
			omp_session_file: saved.omp_session_file.clone(),
			omp_file_stat:    saved.omp_session_file.as_deref().and_then(file_stat),
			acp_session:      saved.acp_session.clone(),
			keep_open:        saved.keep_open,
			keep_awake:       false,
			command:          saved.command.clone(),
			draft:            screen
				.surfaces()
				.active_inline()
				.and_then(|s| s.composer_draft())
				.map(|d| d.text)
				.filter(|text| !text.is_empty()),
			has_surface:      freezing.archive.is_some(),
			has_dock:         freezing.archive.is_some()
				&& screen
					.surfaces()
					.active_inline()
					.is_some_and(|s| s.doc().get("dock").is_some()),
			alt_screen:       screen.alt_screen(),
			history_lines:    scrollback_end(&screen),
			wake_on_show:     true,
			hibernated_at_ms: state::unix_now_ms(),
		};
		drop(screen);
		let frozen = tail(&freezing.screen, freezing.archive.as_ref(), self.cold_config());
		let preview = build_hibernated_reply(saved.pane, &meta, &frozen, false, None, 1);
		if shared_frame(&preview, wire::MAX_FRAME + size_of::<u32>()).is_none() {
			return false;
		}
		let name = snapshot_name(saved.pane, meta.snapshot);
		let path = dir.join(&name);
		let archive = freezing
			.archive
			.as_ref()
			.map_or_else(Vec::new, FrozenSurfaceArchive::encode);
		if let Err(error) =
			ColdSnapshot::save(&path, &meta, &freezing.screen, &freezing.history, &archive)
		{
			tracing::warn!(id = saved.pane, %error, "cannot write a cold pane snapshot");
			return false;
		}
		drop(archive);
		drop(freezing);
		tracing::info!(id = saved.pane, "pane of a hidden tab restored asleep");
		self.insert_asleep(saved, window, HibernatedPane {
			snapshot_path: path,
			snapshot_name: name,
			meta,
			frozen,
			wake_error: None,
			kept_shell: None,
			kept_shell_started: None,
			wake_on_show: true,
			pending: PendingInput::default(),
		});
		true
	}

	/// Adds saved pane `saved` of window key `window`, asleep as `h`.
	fn insert_asleep(&mut self, saved: &PaneState, window: &str, h: HibernatedPane) {
		let now = Instant::now();
		self.panes.insert(saved.pane, Pane {
			term:          asleep_term(),
			open:          false,
			exited:        None,
			identity:      saved.identity.clone(),
			cwd:           PathBuf::from(&saved.cwd),
			program:       saved.program.clone(),
			pixels:        (saved.width, saved.height),
			args:          saved.args.clone(),
			keep_open:     saved.keep_open,
			prompt:        saved.prompt,
			wrote_at:      now,
			last_input_at: now,
			window:        window.to_owned(),
			handles:       HandleTracker::new(),
			resume:        Vec::new(),
			resume_file:   None,
			typed:         None,
			plugin:        None,
			inbox:         None,
			running:       None,
			cut_off:       None,
			moved_to:      None,
			tmux:          FollowedTmux::default(),
			password:      None,
			shadow:        None,
			cc:            None,
			limits:        saved.limits,
			seq:           0,
			sent:          Replay::default(),
			attention:     Attention::new(),
			state_dirty:   true,
			persisted:     false,
			sleep:         Sleep::Hibernated(Box::new(h)),
			keep_awake:    saved.keep_awake,
			instance:      1,
			last_cpu:      None,
		});
		self.sync_panes();
	}
}
