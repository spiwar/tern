//! One owner's Luau VM for one context: sandboxed (`Lua::sandbox`),
//! memory-limited, interrupted at a per-call deadline, with `require` confined
//! to its module directory and the shared `tern` API installed.
//!
//! Its `os.time` reads a date table as local time, not as Luau's UTC.
//!
//! Plugin entries go through [`Vm::call`], which sets the call's
//! budget; a call that runs past it errors with `tern: <hook> exceeded <n>
//! ms`, and its hook pauses: [`FIRST_PAUSE`], doubling for each trip soon
//! after the last up to [`MOST_PAUSE`] ([`Vm::notices`] tells the owner when
//! it pauses and resumes). The budget
//! counts the time Lua runs: a native call (Tern's API, a compile, a long
//! builtin) or a wait for the CPU shows as a pause of [`NATIVE_GAP`] or more
//! between two interrupts and is left out, up to [`CPU_FACTOR`] times the
//! budget of the thread's CPU time in all (time the thread waits, blocked in a
//! native call or starved by the system, does not count), and
//! [`WALL_FACTOR`] times it of wall time as a backstop for a call blocked in
//! native calls. Synchronous window calls also cap that backstop at
//! [`WINDOW_WALL_LIMIT`]; an interrupt can only stop a call when Luau runs
//! again. Timer, process and fetch callbacks surface through [`Vm::ready`]
//! and the owner runs each under [`Vm::call`]. Timers, sleeps and `tern.now`
//! read the VM's [`Clock`] ([`Setup::clock`]); budgets and pauses always run
//! on real time.
//! Carly chunks use persistent globals and sliced root coroutines instead;
//! async operations share awaitable results with ordinary plugin callbacks.

use std::{
	borrow::Cow,
	cell::{Cell, RefCell},
	collections::{BTreeMap, HashMap},
	fmt, io,
	path::{self, Component, Path, PathBuf},
	rc::{Rc, Weak},
	sync::Arc,
	time::{Duration, Instant},
};

use mlua::{
	AnyUserData, Function, Lua, MultiValue, Table, Thread, Value, VmState,
	luau::{NavigateError, Require},
	thread::ThreadStatus,
};
use parking_lot::Mutex;
use stencil_i18n::{Bundle, Locale, active_locale, tr};
use stencil_thread::Wake;

use crate::{
	api::{self, Finished, timer::Timer},
	clock::Clock,
	i18n::disk,
	manifest::Package,
	sources::{self, Sources, normalize},
};

pub(crate) mod children;
mod cpu;
mod os_time;

#[cfg(all(unix, hosts))]
pub use children::Running;
pub use children::{Children, ProcessExit};

pub use crate::api::awaitable::Awaitable;

/// Most memory one VM may allocate.
const MEMORY_LIMIT: usize = 256 << 20;

/// The shortest pause between two interrupts that the Lua budget leaves out:
/// Lua reaches an interrupt at every call, return and loop iteration, far
/// sooner than this, so a pause this long was a native call (Tern's API, a
/// compile, a long builtin) or the thread waiting for the CPU.
const NATIVE_GAP: Duration = Duration::from_millis(1);

/// How many budgets of the thread's CPU time a call may take, native calls
/// included, before it errors: a loop of slow native calls still ends. CPU
/// time, not wall time, so a thread the system naps or starves (App Nap on a
/// hidden window, a busy machine) is not failed for time it never ran.
const CPU_FACTOR: u32 = 10;

/// How many budgets of wall time a call may take, blocked native calls
/// included, before it errors: the backstop for a call that waits (sleeps,
/// reads) without spending CPU, far above [`CPU_FACTOR`] so scheduling alone
/// never reaches it.
const WALL_FACTOR: u32 = 100;

/// Maximum wall budget for a synchronous window call. Repeated short waits
/// must not keep the UI thread in the VM for the freeze watchdog's five
/// seconds.
const WINDOW_WALL_LIMIT: Duration = Duration::from_millis(500);

/// How long a hook pauses after its first trip ([`Vm::call`]).
const FIRST_PAUSE: Duration = Duration::from_secs(5);
/// The longest pause: a trip within [`CLEAN_RUN`] of the last pause's end
/// doubles it, up to this. A hook that keeps tripping runs once per pause.
const MOST_PAUSE: Duration = Duration::from_secs(300);
/// How long after its pause a hook must go without a trip for the next
/// trip to pause it for [`FIRST_PAUSE`] again.
const CLEAN_RUN: Duration = Duration::from_secs(600);

/// A hook paused for running over its budget.
#[derive(Clone, Copy, Debug)]
struct Pause {
	/// How long it lasts.
	length:  Duration,
	/// When the hook runs again.
	until:   Instant,
	/// [`Vm::notices`] said it resumed.
	resumed: bool,
}

/// A hook pausing or resuming, for the owner to log and tell the plugin
/// ([`Vm::notices`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
	/// Hook `hook` ran over its budget of `ms` and is skipped for `paused_for`.
	Paused {
		/// The hook.
		hook:       String,
		/// Its budget in ms.
		ms:         u128,
		/// How long it is skipped.
		paused_for: Duration,
	},
	/// Hook `hook`'s pause is over: it runs again.
	Resumed {
		/// The hook.
		hook: String,
	},
}

/// Which half of a plugin a VM runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
	/// The host half: blocks, lenses and pane hooks, on a worker thread.
	Host,
	/// The window half: commands, keys, routes, chrome and window hooks, on
	/// the UI thread. Always interpreted: generating native code takes several
	/// times as long as compiling, and no interrupt stops it.
	Window,
}

impl Context {
	/// `"host"` or `"window"` (`tern.context`).
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Host => "host",
			Self::Window => "window",
		}
	}

	/// The budget of an ordinary call: 2 s on a host worker (it only stalls
	/// itself), 50 ms on the UI thread.
	#[must_use]
	pub const fn budget(self) -> Duration {
		match self {
			Self::Host if cfg!(test) => Duration::from_millis(250),
			Self::Host => Duration::from_secs(2),
			Self::Window => Duration::from_millis(50),
		}
	}

	/// Wall budget of a synchronous call in this context.
	fn wall_budget(self, budget: Duration) -> Duration {
		let wall = budget * WALL_FACTOR;
		match self {
			Self::Host => wall,
			Self::Window => wall.min(WINDOW_WALL_LIMIT),
		}
	}
}

/// Identity, module root and translation catalogs of a VM's owner.
#[derive(Default)]
pub struct Owner {
	/// Stable owner id.
	pub id:             String,
	/// Display name for logs.
	pub name:           String,
	/// Directory containing its modules.
	pub dir:            PathBuf,
	/// Translation catalog directory, relative to `dir`.
	pub locales_dir:    Option<PathBuf>,
	/// Default language for plugin messages.
	pub default_locale: Locale,
	/// Its package's own icons, SVG source by name.
	pub icons:          BTreeMap<String, String>,
	/// Its files, read ahead for a VM on a thread that must not wait for the
	/// disk; `None`: the VM reads them itself.
	pub sources:        Option<Sources>,
}

impl From<&Package> for Owner {
	fn from(package: &Package) -> Self {
		Self {
			id:             package.id().to_owned(),
			name:           package.manifest.name.clone(),
			dir:            package.dir.clone(),
			locales_dir:    package.locales_dir.clone(),
			default_locale: package.default_locale.clone(),
			icons:          package.icons.clone(),
			sources:        None,
		}
	}
}

/// Which runtime permissions and resource limits a VM installs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
	/// Existing trusted plugin behavior.
	Plugin,
	/// Assistant scratch space without dynamic code loading or registrations.
	Carly,
}

/// A shared API capability checked before its side effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cap {
	/// Launch a process.
	Process,
	/// Write, remove or create files.
	FsWrite,
	/// Make a network request.
	Fetch,
	/// Read the process environment.
	Env,
}

/// The owner's policy check, absent for ordinary plugins.
pub type Gate = Rc<dyn Fn(Cap) -> mlua::Result<()>>;

/// Soft preemption and hard interruption budgets for one coroutine slice.
#[derive(Clone, Copy, Debug)]
pub struct Slice {
	/// When the root coroutine should yield (wall time).
	pub soft: Duration,
	/// When even non-yieldable work must fail: Lua time, native calls and
	/// waits for the CPU left out ([`NATIVE_GAP`]), up to [`CPU_FACTOR`]
	/// times it of thread CPU time and [`WALL_FACTOR`] times it of wall time,
	/// so a slow native call or a busy machine does not fail the chunk.
	pub hard: Duration,
}

/// The result of resuming a call's root coroutine.
#[derive(Debug)]
pub enum Step {
	/// The chunk returned these values.
	Done(MultiValue),
	/// The chunk explicitly yielded these values.
	Yielded(MultiValue),
	/// The soft slice budget suspended the chunk.
	Preempted,
	/// The chunk failed, with its traceback.
	Failed(String),
}

/// What a VM is created for.
pub struct Setup {
	/// The context it runs.
	pub context: Context,
	/// Identity and module root.
	pub owner:   Owner,
	/// Permissions and memory budget.
	pub profile: Profile,
	/// The plugin's data directory (`TERN_PLUGIN_DATA`), created when missing.
	pub data:    PathBuf,
	/// Called when a timer, process or fetch callback may be ready.
	pub wake:    Wake,
	/// What its timers, sleeps and `tern.now` read: real time, or a headless
	/// session's virtual time ([`Clock::manual`]).
	pub clock:   Clock,
}

/// A failed or refused call into Lua.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
	/// The hook that was called.
	pub hook:     String,
	/// The error, possibly with a traceback after the first line.
	pub message:  String,
	/// Whether the call ran past its budget (the hook is now paused).
	pub tripped:  bool,
	/// Whether the hook is paused by an earlier trip and didn't run.
	pub disabled: bool,
}

impl Failure {
	/// The first line of the message.
	#[must_use]
	pub fn first_line(&self) -> &str {
		self
			.message
			.lines()
			.find(|l| !l.trim().is_empty())
			.unwrap_or("")
			.trim()
	}

	/// The toast for the failure: `("Plugin <name>: <hook> failed", first
	/// line)`.
	#[must_use]
	pub fn toast(&self, plugin_name: &str) -> (String, String) {
		(
			tr!("vm.hook_failed", plugin = plugin_name, hook = self.hook.as_str()),
			self.first_line().to_owned(),
		)
	}
}

impl fmt::Display for Failure {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{}: {}", self.hook, self.first_line())
	}
}

/// A due timer, process, fetch or await callback; window owners append a fresh
/// `cx`.
#[derive(Debug)]
pub struct Ready {
	/// `"timer"`, `"process"`, `"fetch"` or `"await"`.
	pub hook:  &'static str,
	/// Owner-assigned policy scope captured when the callback was registered.
	pub scope: u64,
	/// The plugin's callback.
	pub func:  Function,
	/// Its arguments.
	pub args:  Vec<Value>,
}

/// One plugin's Luau VM for one context: sandboxed, memory-limited, with
/// the shared `tern` API installed.
pub struct Vm {
	/// The `tern` table.
	api:   Table,
	/// State shared with the API's callbacks.
	state: Rc<State>,
	/// Whether native code generation is active.
	jit:   bool,
	/// The VM (dropped last).
	lua:   Lua,
}

/// The budget of the innermost running call.
#[derive(Clone, Debug)]
struct Frame {
	/// The hook whose deadline applies.
	hook:    String,
	/// Its Lua time budget.
	budget:  Duration,
	/// When its Lua time runs out: [`State::lua_time`] reaching this.
	lua_end: Duration,
	/// When its CPU and wall time run out.
	limit:   Limit,
	/// Whether this frame set the deadline (else it kept an outer one).
	owner:   bool,
}

/// A call's or slice's limits on time with native calls.
#[derive(Clone, Debug)]
struct Limit {
	/// When the thread's CPU time ([`cpu::thread_cpu`]) runs out.
	cpu_end:   Duration,
	/// The soonest wall time the CPU time could run out: CPU time never
	/// advances faster than wall time, so the interrupt reads the thread's
	/// CPU clock only from then on.
	cpu_check: Cell<Instant>,
	/// When its wall time runs out.
	deadline:  Instant,
}

/// Which of a [`Limit`]'s clocks ran out.
#[derive(Clone, Copy)]
enum Over {
	/// The thread's CPU time.
	Cpu,
	/// Wall time.
	Wall,
}

impl Limit {
	/// Limits for the Lua and wall time budgets from `now`.
	fn new(now: Instant, budget: Duration, wall: Duration) -> Self {
		let cpu = budget * CPU_FACTOR;
		Self {
			cpu_end:   cpu::thread_cpu() + cpu,
			cpu_check: Cell::new(now + cpu),
			deadline:  now + wall,
		}
	}

	/// The tighter of `self` and `outer`.
	fn within(self, outer: &Self) -> Self {
		Self {
			cpu_end:   self.cpu_end.min(outer.cpu_end),
			cpu_check: Cell::new(self.cpu_check.get().min(outer.cpu_check.get())),
			deadline:  self.deadline.min(outer.deadline),
		}
	}

	/// Which clock ran out at `now`, if any.
	fn over(&self, now: Instant) -> Option<Over> {
		if now >= self.deadline {
			return Some(Over::Wall);
		}
		if now < self.cpu_check.get() {
			return None;
		}
		let cpu = cpu::thread_cpu();
		if cpu >= self.cpu_end {
			return Some(Over::Cpu);
		}
		self
			.cpu_check
			.set(now + self.cpu_end.checked_sub(cpu).unwrap());
		None
	}
}

/// The active root coroutine's slice deadlines.
struct Slicing {
	thread:  Thread,
	soft:    Instant,
	/// When its Lua time runs out: [`State::lua_time`] reaching this.
	lua_end: Duration,
	/// When its CPU and wall time run out.
	limit:   Limit,
	ms:      u128,
}

/// An authorized write whose path still needs its filesystem confinement check.
pub(crate) struct WritePath {
	path: PathBuf,
	root: Option<PathBuf>,
}

impl WritePath {
	/// Rejects paths that resolve outside the configured root, including through
	/// symlinks.
	pub(crate) fn checked(self) -> mlua::Result<PathBuf> {
		if let Some(root) = self.root {
			let canonical_root = root.canonicalize().map_err(mlua::Error::external)?;
			// Canonicalize the existing ancestor; missing descendants cannot
			// contain symlinks.
			let mut ancestor = self.path.as_path();
			let mut missing = Vec::new();
			loop {
				match std::fs::symlink_metadata(ancestor) {
					Ok(_) => break,
					Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
						missing.push(
							ancestor
								.file_name()
								.ok_or_else(|| mlua::Error::runtime(tr!("fs.invalid_write_path")))?,
						);
						ancestor = ancestor
							.parent()
							.ok_or_else(|| mlua::Error::runtime(tr!("fs.invalid_write_path")))?;
					},
					Err(error) => return Err(mlua::Error::external(error)),
				}
			}
			let mut resolved = ancestor.canonicalize().map_err(mlua::Error::external)?;
			for part in missing.into_iter().rev() {
				resolved.push(part);
			}
			if !normalize(&resolved).starts_with(&canonical_root) {
				return Err(mlua::Error::runtime(tr!("fs.write_outside_workspace")));
			}
		}
		Ok(self.path)
	}
}

/// What the VM and the `tern` API's callbacks share.
pub(crate) struct State {
	/// The context the VM runs.
	pub(crate) context: Context,
	/// Owner-assigned scope captured by newly registered callbacks.
	pub(crate) callback_scope: Cell<u64>,
	/// Profile selecting assistant-only observers.
	pub(crate) profile: Profile,
	/// The owner's capability gate.
	gate: RefCell<Option<Gate>>,
	/// Optional filesystem write confinement.
	write_root: RefCell<Option<PathBuf>>,
	/// Captured assistant prints.
	prints: RefCell<String>,
	/// Active coroutine slice.
	slicing: RefCell<Option<Slicing>>,
	/// Whether an interrupt requested a root yield.
	preempted: Cell<bool>,
	/// Awaitables waiting for or holding a result.
	pub(crate) awaits: RefCell<HashMap<u64, api::awaitable::Pending>>,
	/// Await callbacks queued for the owner.
	pub(crate) await_ready: RefCell<Vec<(Instant, Ready)>>,
	/// Sleep awaitables and their deadlines.
	pub(crate) sleeps: RefCell<Vec<(u64, Instant)>>,
	/// Assistant processes launched, for owner-side progress steps.
	pub(crate) processes: RefCell<Vec<(u64, Vec<String>)>>,
	/// Finished assistant processes and their success flags.
	pub(crate) process_outcomes: RefCell<Vec<(u64, bool)>>,
	/// The plugin id.
	pub(crate) id: String,
	/// The plugin name.
	pub(crate) name: String,
	/// Its package's own icons, SVG source by name.
	pub(crate) icons: BTreeMap<String, String>,
	/// The package directory (absolute).
	pub(crate) dir: PathBuf,
	/// Translation catalogs for this VM only.
	pub(crate) bundle: RefCell<Bundle>,
	/// Host runtime override; window VMs normally follow the app locale.
	locale: RefCell<Option<Locale>>,
	/// Its files, when they were read ahead ([`Owner::sources`]).
	sources: Option<Rc<Sources>>,
	/// The data directory.
	pub(crate) data: PathBuf,
	/// Environment variables the owner sets for every child `tern.process`
	/// starts ([`Vm::set_process_env`]), before the call's own `env`.
	pub(crate) process_env: RefCell<Vec<(String, String)>>,
	/// Wakes the owner.
	pub(crate) wake: Wake,
	/// What timers, sleeps and `tern.now` read.
	pub(crate) clock: Clock,
	/// Whether native code generation is active.
	pub(crate) jit: bool,
	/// Budgets of the running calls, innermost last.
	frames: RefCell<Vec<Frame>>,
	/// How long Lua has run in this VM, native calls left out
	/// ([`NATIVE_GAP`]).
	lua_time: Cell<Duration>,
	/// The last interrupt, or the start of the last call.
	checked: Cell<Instant>,
	/// Whether the innermost owning call ran out (every interrupt errors
	/// until it returns).
	tripped: Cell<bool>,
	/// Hooks that ran out of budget, paused or since resumed, by name.
	paused: RefCell<BTreeMap<String, Pause>>,
	/// Pauses not yet taken by [`Vm::notices`].
	notices: RefCell<Vec<Notice>>,
	/// Due callbacks of paused hooks, until their pause ends ([`Vm::ready`]).
	held: RefCell<Vec<(Instant, Ready)>>,
	/// Next timer or callback id.
	next_id: Cell<u64>,
	/// Pending timers.
	pub(crate) timers: RefCell<Vec<Timer>>,
	/// Callbacks of running processes and requests, by id.
	pub(crate) callbacks: RefCell<HashMap<u64, (Function, u64)>>,
	/// Children of `tern.process.spawn` whose end has not reached the VM, by
	/// id: their callbacks and stdin.
	#[cfg(hosts)]
	pub(crate) spawned: RefCell<HashMap<u64, api::process::Spawned>>,
	/// Streamed requests whose result has not reached the VM, by id: their
	/// callbacks and how to stop them.
	pub(crate) streams: RefCell<HashMap<u64, api::fetch::Streaming>>,
	/// Processes and requests that ended on their threads.
	pub(crate) finished: Arc<Mutex<Vec<Finished>>>,
	/// The plugin's children this VM's processes join, and the VM's serial
	/// among the plugin's VMs ([`Vm::join`]).
	children: RefCell<(Children, u64)>,
	/// `kv.json` as this host VM last read or wrote it; window VMs share a
	/// copy per process (`api::kv`).
	pub(crate) kv: RefCell<crate::api::kv::Cache>,
}

impl State {
	/// The locale this VM should use for translation and formatting.
	pub(crate) fn locale(&self) -> Locale {
		self.locale.borrow().clone().unwrap_or_else(active_locale)
	}

	/// The plugin's children the processes this VM starts join, and the
	/// VM's serial among the plugin's VMs.
	#[cfg(hosts)]
	pub(crate) fn children(&self) -> (Children, u64) {
		self.children.borrow().clone()
	}

	/// Whether hook `hook` is paused now ([`Vm::call`]).
	pub(crate) fn pausing(&self, hook: &str) -> bool {
		self
			.paused
			.borrow()
			.get(hook)
			.is_some_and(|p| Instant::now() < p.until)
	}

	/// A fresh timer or callback id.
	pub(crate) fn id(&self) -> u64 {
		let id = self.next_id.get() + 1;
		self.next_id.set(id);
		id
	}

	/// `path` resolved against the plugin directory.
	pub(crate) fn resolve(&self, path: &str) -> PathBuf {
		self.dir.join(path)
	}

	/// Checks the current owner's policy before a side effect.
	pub(crate) fn check(&self, cap: Cap) -> mlua::Result<()> {
		if let Some(gate) = self.gate.borrow().as_ref() {
			gate(cap)?;
		}
		Ok(())
	}

	/// Authorizes a write and captures its path and confinement without touching
	/// the disk.
	pub(crate) fn write_path(&self, path: &str) -> mlua::Result<WritePath> {
		self.check(Cap::FsWrite)?;
		Ok(WritePath { path: self.resolve(path), root: self.write_root.borrow().clone() })
	}

	/// The interrupt: errors once the innermost call's Lua time or wall
	/// time ran out.
	fn interrupt(&self, lua: &Lua) -> mlua::Result<VmState> {
		let now = Instant::now();
		let gap = now.saturating_duration_since(self.checked.replace(now));
		if gap < NATIVE_GAP {
			self.lua_time.update(|time| time + gap);
		}
		if let Some(slice) = self.slicing.borrow().as_ref() {
			if self.tripped.get()
				|| self.lua_time.get() >= slice.lua_end
				|| slice.limit.over(now).is_some()
			{
				self.tripped.set(true);
				return Err(mlua::Error::runtime(tr!("vm.hard_slice", ms = slice.ms.to_string())));
			}
			if now >= slice.soft && lua.current_thread() == slice.thread {
				self.preempted.set(true);
				return Ok(VmState::Yield);
			}
		}
		let frames = self.frames.borrow();
		let Some(top) = frames.last() else {
			return Ok(VmState::Continue);
		};
		if self.tripped.get() || self.lua_time.get() >= top.lua_end {
			self.tripped.set(true);
			return Err(mlua::Error::runtime(tr!(
				"vm.lua_budget",
				hook = top.hook.as_str(),
				ms = top.budget.as_millis().to_string()
			)));
		}
		match top.limit.over(now) {
			None => {},
			Some(Over::Cpu) => {
				self.tripped.set(true);
				return Err(mlua::Error::runtime(tr!(
					"vm.cpu_budget",
					hook = top.hook.as_str(),
					ms = (top.budget.as_millis() * u128::from(CPU_FACTOR)).to_string()
				)));
			},
			Some(Over::Wall) => {
				self.tripped.set(true);
				return Err(mlua::Error::runtime(tr!(
					"vm.wall_budget",
					hook = top.hook.as_str(),
					ms = self.context.wall_budget(top.budget).as_millis().to_string()
				)));
			},
		}
		Ok(VmState::Continue)
	}
}

impl Vm {
	/// A VM for `setup`, set up up to (not including) running an entry.
	///
	/// # Errors
	/// When the VM cannot be set up.
	pub fn new(setup: Setup) -> Result<Self, String> {
		let lua_error = |e: mlua::Error| e.to_string();
		let dir = path::absolute(&setup.owner.dir).map_err(|e| e.to_string())?;
		let mut bundle = Bundle::new(setup.owner.default_locale);
		let mut sources = setup.owner.sources;
		let locales = if let Some(sources) = &mut sources {
			sources.take_locales()
		} else {
			sources::create_data(&setup.owner.id, &setup.data);
			disk::catalogs(&setup.owner.id, &dir, setup.owner.locales_dir.as_deref())
		};
		for (locale, entries) in locales {
			disk::merge(&mut bundle, &locale, entries);
		}
		let sources = sources.map(Rc::new);
		let jit = setup.context == Context::Host && codegen();
		// Its own until the owner shares the plugin's (`Vm::join`).
		let children = Children::default();
		let finished = Arc::default();
		let serial = children.join(&finished, &setup.wake);
		let state = Rc::new(State {
			context: setup.context,
			callback_scope: Cell::new(0),
			profile: setup.profile,
			id: setup.owner.id,
			name: setup.owner.name,
			icons: setup.owner.icons,
			gate: RefCell::default(),
			write_root: RefCell::default(),
			prints: RefCell::default(),
			slicing: RefCell::default(),
			preempted: Cell::new(false),
			awaits: RefCell::default(),
			await_ready: RefCell::default(),
			sleeps: RefCell::default(),
			processes: RefCell::default(),
			process_outcomes: RefCell::default(),
			dir: dir.clone(),
			bundle: RefCell::new(bundle),
			locale: RefCell::default(),
			sources: sources.clone(),
			data: setup.data,
			process_env: RefCell::default(),
			wake: setup.wake,
			clock: setup.clock,
			jit,
			frames: RefCell::default(),
			lua_time: Cell::default(),
			checked: Cell::new(Instant::now()),
			tripped: Cell::new(false),
			paused: RefCell::default(),
			notices: RefCell::default(),
			held: RefCell::default(),
			next_id: Cell::new(0),
			timers: RefCell::default(),
			callbacks: RefCell::default(),
			#[cfg(hosts)]
			spawned: RefCell::default(),
			streams: RefCell::default(),
			finished,
			children: RefCell::new((children, serial)),
			kv: RefCell::default(),
		});

		let lua = Lua::new();
		#[cfg(all(feature = "luau-jit", not(target_os = "ios")))]
		lua.enable_jit(jit);
		lua.set_app_data(Rc::downgrade(&state));
		os_time::install(&lua).map_err(lua_error)?;
		lua.sandbox(true).map_err(lua_error)?;
		let memory = match setup.profile {
			Profile::Plugin => MEMORY_LIMIT,
			Profile::Carly => 64 << 20,
		};
		lua.set_memory_limit(memory).map_err(lua_error)?;
		let weak: Weak<State> = Rc::downgrade(&state);
		lua.set_interrupt(move |lua| {
			weak
				.upgrade()
				.map_or(Ok(VmState::Continue), |s| s.interrupt(lua))
		});
		let api = api::install(&lua, &state).map_err(lua_error)?;
		let require = require_fn(&lua, &dir, &api, setup.profile, sources).map_err(lua_error)?;
		let globals = lua.globals();
		globals.set("tern", &api).map_err(lua_error)?;
		globals.set("require", require).map_err(lua_error)?;
		if setup.profile == Profile::Carly {
			let weak = Rc::downgrade(&state);
			let print = lua
				.create_function(move |lua, args: MultiValue| {
					let tostring: Function = lua.globals().get("tostring")?;
					let mut line = String::new();
					for (i, value) in args.into_iter().enumerate() {
						if i > 0 {
							line.push('\t');
						}
						line.push_str(&tostring.call::<String>(value)?);
					}
					tracing::debug!(%line, "Carly Lua print");
					if let Some(state) = weak.upgrade() {
						let mut prints = state.prints.borrow_mut();
						prints.push_str(&line);
						prints.push('\n');
					}
					Ok(())
				})
				.map_err(lua_error)?;
			globals.set("print", print).map_err(lua_error)?;
		} else {
			let info: Function = api
				.get::<Table>("log")
				.and_then(|log| log.get("info"))
				.map_err(lua_error)?;
			globals.set("print", info).map_err(lua_error)?;
		}
		Ok(Self { api, state, jit, lua })
	}

	/// The policy scope captured by callbacks registered in this Lua VM.
	pub fn callback_scope(lua: &Lua) -> u64 {
		lua.app_data_ref::<Weak<State>>()
			.and_then(|state| state.upgrade())
			.map_or_default(|state| state.callback_scope.get())
	}

	/// The plugin whose VM runs `lua`, whoever called into it: `None` for
	/// Carly's own VMs ([`Profile::Carly`]) and a Lua no [`Vm`] made.
	#[must_use]
	pub fn plugin_of(lua: &Lua) -> Option<String> {
		lua.app_data_ref::<Weak<State>>()
			.and_then(|state| state.upgrade())
			.filter(|state| state.profile == Profile::Plugin)
			.map(|state| state.id.clone())
	}

	/// Whether the innermost hook in this VM was a user command or function
	/// bind.
	pub fn user_gesture(lua: &Lua) -> bool {
		lua.app_data_ref::<Weak<State>>()
			.and_then(|state| state.upgrade())
			.is_some_and(|state| {
				state.frames.borrow().last().is_some_and(|frame| {
					frame.hook.starts_with("command ") || frame.hook.starts_with("bind ")
				})
			})
	}

	/// Sets the policy scope captured by subsequently registered async
	/// callbacks.
	pub fn set_callback_scope(&self, scope: u64) {
		self.state.callback_scope.set(scope);
	}

	/// Installs the owner's capability check for subsequent API calls.
	pub fn set_gate(&self, gate: Option<Gate>) {
		*self.state.gate.borrow_mut() = gate;
	}

	/// Confines writes to this directory; ordinary plugins leave it unset.
	pub fn set_write_root(&self, root: Option<PathBuf>) {
		*self.state.write_root.borrow_mut() = root;
	}

	/// Takes all prints captured since the previous drain.
	pub fn take_prints(&self) -> String {
		std::mem::take(&mut *self.state.prints.borrow_mut())
	}

	/// Takes assistant process starts for owner-side progress steps.
	pub fn take_processes(&self) -> Vec<(u64, Vec<String>)> {
		std::mem::take(&mut *self.state.processes.borrow_mut())
	}

	/// Takes assistant process completions and whether each exited successfully.
	pub fn take_process_outcomes(&self) -> Vec<(u64, bool)> {
		std::mem::take(&mut *self.state.process_outcomes.borrow_mut())
	}

	/// Compiles a named root coroutine using the VM's persistent globals.
	pub fn load(&self, name: &str, code: &str) -> mlua::Result<Thread> {
		self.lua.create_thread(
			self
				.lua
				.load(code)
				.set_name(format!("={name}"))
				.into_function()?,
		)
	}

	/// Resumes a root coroutine with cooperative soft and interrupting hard
	/// budgets.
	pub fn resume(&self, thread: &Thread, args: MultiValue, slice: Slice) -> Step {
		let started = Instant::now();
		// What ran before this slice is not its own.
		self.state.checked.set(started);
		*self.state.slicing.borrow_mut() = Some(Slicing {
			thread:  thread.clone(),
			soft:    started + slice.soft,
			lua_end: self.state.lua_time.get() + slice.hard,
			limit:   Limit::new(started, slice.hard, slice.hard * WALL_FACTOR),
			ms:      slice.hard.as_millis(),
		});
		self.state.preempted.set(false);
		self.state.tripped.set(false);
		let result = thread.resume::<MultiValue>(args);
		self.state.slicing.borrow_mut().take();
		let tripped = self.state.tripped.replace(false);
		if tripped {
			return Step::Failed(if let Err(error) = result {
				message(&error)
			} else {
				tr!("vm.hard_slice", ms = slice.hard.as_millis().to_string())
			});
		}
		match result {
			Err(error) => Step::Failed(message(&error)),
			Ok(values) if thread.status() == ThreadStatus::Finished => Step::Done(values),
			Ok(values) if self.state.preempted.get() && values.is_empty() => Step::Preempted,
			Ok(values) => Step::Yielded(values),
		}
	}

	/// Creates an awaitable for an operation completed by the VM's owner.
	pub fn hold(&self, kind: &'static str) -> mlua::Result<AnyUserData> {
		api::awaitable::hold(&self.lua, &self.state, kind)
	}

	/// Completes an awaitable and queues its registered callbacks.
	pub fn settle(&self, id: u64, result: Result<Value, String>) {
		api::awaitable::settle(&self.lua, &self.state, id, result);
	}

	/// Takes a completed awaitable's result once.
	pub fn outcome(&self, id: u64) -> Option<Result<Value, String>> {
		api::awaitable::outcome(&self.state, id)
	}

	/// The VM.
	#[must_use]
	pub const fn lua(&self) -> &Lua {
		&self.lua
	}

	/// The `tern` table: contexts add `block`, `lens`, `on`, `command`, …
	/// before [`Vm::run`].
	#[must_use]
	pub fn api(&self) -> Table {
		self.api.clone()
	}

	/// Overrides the locale used by this VM.
	pub fn set_locale(&self, locale: Locale) {
		self.state.locale.replace(Some(locale));
	}

	/// The active locale used by this VM.
	#[must_use]
	pub fn locale(&self) -> Locale {
		self.state.locale()
	}

	/// The plugin id.
	#[must_use]
	pub fn id(&self) -> &str {
		&self.state.id
	}

	/// The plugin name.
	#[must_use]
	pub fn name(&self) -> &str {
		&self.state.name
	}

	/// The context the VM runs.
	#[must_use]
	pub fn context(&self) -> Context {
		self.state.context
	}

	/// The name icon `name` goes by for the plugin whose VM runs `lua`
	/// ([`crate::manifest::icon_name`]); a Lua no [`Vm`] made sees Tern's
	/// icons only.
	#[must_use]
	pub fn icon(lua: &Lua, name: &str) -> Option<String> {
		match lua
			.app_data_ref::<Weak<State>>()
			.and_then(|state| state.upgrade())
		{
			Some(state) => crate::manifest::icon_name(&state.id, &state.icons, name),
			None => crate::manifest::icon_name("", &BTreeMap::new(), name),
		}
	}

	/// Sets environment variable `name` to `value` for every child
	/// `tern.process` in the VM of `lua` starts from now on (a window's
	/// `TERN_WINDOW_KEY`); a call's own `env` still wins. A Lua no [`Vm`]
	/// made is left alone.
	pub fn set_process_env(lua: &Lua, name: &str, value: &str) {
		let Some(state) = lua
			.app_data_ref::<Weak<State>>()
			.and_then(|state| state.upgrade())
		else {
			return;
		};
		let mut env = state.process_env.borrow_mut();
		match env.iter_mut().find(|(n, _)| n == name) {
			Some((_, v)) => value.clone_into(v),
			None => env.push((name.to_owned(), value.to_owned())),
		}
	}

	/// Makes `children` the plugin's children this VM's `tern.process`
	/// starts, and this VM the newest of the plugin's VMs sharing them: a
	/// child whose VM is gone when it ends reaches this one through
	/// [`Vm::exits`]. The owner passes the same set to every VM it makes for
	/// the plugin, before it runs the entry.
	pub fn join(&self, children: &Children) {
		let serial = children.join(&self.state.finished, &self.state.wake);
		let (own, own_serial) = self.state.children.replace((children.clone(), serial));
		own.quit(own_serial);
	}

	/// The ends of children an earlier VM of the plugin started that ended
	/// after it was gone (a reload, a daemon handover), oldest first; the
	/// owner hands each to `tern.on("process_exit")`. None unless this is
	/// the newest VM of the plugin's [`Children`].
	#[must_use]
	pub fn exits(&self) -> Vec<ProcessExit> {
		let (children, serial) = &*self.state.children.borrow();
		children.take(*serial)
	}

	/// Whether native code generation is active for this VM.
	#[must_use]
	pub const fn jit(&self) -> bool {
		self.jit
	}

	/// Loads and runs `entry` (chunk name `@<absolute path>`) under the
	/// context's budget, as hook `load`.
	///
	/// # Errors
	/// When the file cannot be read or the chunk fails.
	pub fn run(&self, entry: &Path) -> Result<(), String> {
		let path = path::absolute(entry).map_err(|e| e.to_string())?;
		let source = read(self.state.sources.as_deref(), &path)
			.map_err(|e| tr!("vm.read_entry", path = path.to_string_lossy(), error = e.to_string()))?;
		let name = format!("@{}", path.display());
		self
			.call("load", self.state.context.budget(), |lua| lua.load(&*source).set_name(name).exec())
			.map_err(|f| f.message)
	}

	/// Runs `f` under `budget` of Lua time, [`CPU_FACTOR`] budgets of the
	/// thread's CPU time with native calls, and [`WALL_FACTOR`] budgets of
	/// wall time with blocked native calls (at most [`WINDOW_WALL_LIMIT`]
	/// in the window context). Nested calls keep the outer (earlier)
	/// deadline. A paused hook returns `Err(Failure { disabled: true,
	/// .. })` without running. A tripped budget errors with `"tern: <hook>
	/// exceeded <n> ms"` and pauses `hook`: [`FIRST_PAUSE`], or twice the
	/// last pause (at most [`MOST_PAUSE`]) when it tripped again within
	/// [`CLEAN_RUN`] of that pause's end.
	///
	/// # Errors
	/// When `f` fails, runs out of time, or `hook` is paused.
	pub fn call<R>(
		&self,
		hook: &str,
		budget: Duration,
		f: impl FnOnce(&Lua) -> mlua::Result<R>,
	) -> Result<R, Failure> {
		let now = Instant::now();
		if let Some(pause) = self.state.paused.borrow().get(hook)
			&& now < pause.until
		{
			let left = pause.until.saturating_duration_since(now).as_secs() + 1;
			return Err(Failure {
				hook:     hook.to_owned(),
				message:  tr!("vm.paused_hook", hook = hook, seconds = left.to_string()),
				tripped:  false,
				disabled: true,
			});
		}
		// What ran before this call is the caller's, not this budget's.
		self.state.checked.set(now);
		let lua_end = self.state.lua_time.get() + budget;
		let limit = Limit::new(now, budget, self.state.context.wall_budget(budget));
		let owner = {
			let mut frames = self.state.frames.borrow_mut();
			let frame = match frames.last() {
				Some(outer) if outer.lua_end <= lua_end => Frame { owner: false, ..outer.clone() },
				outer => Frame {
					hook: hook.to_owned(),
					budget,
					lua_end,
					limit: match outer {
						Some(o) => limit.within(&o.limit),
						None => limit,
					},
					owner: true,
				},
			};
			let owner = frame.owner;
			frames.push(frame);
			owner
		};
		let result = f(&self.lua);
		self.state.frames.borrow_mut().pop();
		let tripped = owner && self.state.tripped.replace(false);
		if tripped {
			self.pause(hook, budget);
		}
		result.map_err(|error| Failure {
			hook: hook.to_owned(),
			message: message(&error),
			tripped,
			disabled: false,
		})
	}

	/// Pauses hook `hook` after it ran over `budget` ([`Vm::call`]).
	fn pause(&self, hook: &str, budget: Duration) {
		let now = Instant::now();
		let mut paused = self.state.paused.borrow_mut();
		let length = match paused.get(hook) {
			Some(last) if now.saturating_duration_since(last.until) < CLEAN_RUN => {
				(last.length * 2).min(MOST_PAUSE)
			},
			_ => FIRST_PAUSE,
		};
		paused.insert(hook.to_owned(), Pause { length, until: now + length, resumed: false });
		tracing::warn!(
			plugin = self.state.id,
			hook,
			paused_ms = u64::try_from(length.as_millis()).unwrap_or(u64::MAX),
			"plugin hook exceeded its budget; paused"
		);
		self.state.notices.borrow_mut().push(Notice::Paused {
			hook:       hook.to_owned(),
			ms:         budget.as_millis(),
			paused_for: length,
		});
	}

	/// Hooks paused since the last call and hooks whose pause ended since,
	/// in that order; the owner logs them and tells the plugin.
	#[must_use]
	pub fn notices(&self) -> Vec<Notice> {
		let now = Instant::now();
		let mut notices = std::mem::take(&mut *self.state.notices.borrow_mut());
		for (hook, pause) in self.state.paused.borrow_mut().iter_mut() {
			if !pause.resumed && now >= pause.until {
				pause.resumed = true;
				tracing::info!(plugin = self.state.id, hook, "plugin hook resumed after its pause");
				notices.push(Notice::Resumed { hook: hook.clone() });
			}
		}
		notices
	}

	/// Whether `at` fell in `hook`'s most recent budget pause. An owner can
	/// sample one real instant for an entire incoming batch before dispatch.
	#[must_use]
	pub fn paused_at(&self, hook: &str, at: Instant) -> bool {
		self
			.state
			.paused
			.borrow()
			.get(hook)
			.is_some_and(|pause| at < pause.until && pause.until.duration_since(at) <= pause.length)
	}

	/// The hooks paused now, by name.
	#[must_use]
	pub fn paused(&self) -> Vec<String> {
		let now = Instant::now();
		self
			.state
			.paused
			.borrow()
			.iter()
			.filter(|(_, p)| now < p.until)
			.map(|(hook, _)| hook.clone())
			.collect()
	}

	/// Settles due async results and returns queued callbacks, oldest first.
	/// The owner passes each through [`Vm::unpaused`] right before calling
	/// it under [`Vm::call`]. Those of a paused hook wait for its pause to
	/// end (a timer that came due again meanwhile runs once), so a timer
	/// that schedules the next one keeps going; spawned children's output
	/// and streamed bodies wait unread while hook `process` or `fetch` is
	/// paused.
	#[must_use]
	pub fn ready(&self) -> Vec<Ready> {
		let (now, real) = (self.state.clock.now(), Instant::now());
		// Held ones first: on a manual clock they may share a stamp with
		// newer ones, and the sort keeps that order.
		let mut ready: Vec<(Instant, Ready)> = std::mem::take(&mut *self.state.held.borrow_mut());
		ready.extend(api::timer::due(&self.state, now));
		ready.extend(api::finished(&self.lua, &self.state));
		api::awaitable::wake_sleepers(&self.lua, &self.state, now);
		ready.extend(std::mem::take(&mut *self.state.await_ready.borrow_mut()));
		let mut run: Vec<(Instant, Ready)> = ready
			.into_iter()
			.filter_map(|(at, r)| self.hold_paused(at, r, real).map(|r| (at, r)))
			.collect();
		run.sort_by_key(|(at, _)| *at);
		run.into_iter().map(|(_, r)| r).collect()
	}

	/// `ready` when its hook may run now; otherwise holds it until the
	/// hook's pause ends and returns `None`. A callback of [`Vm::ready`]'s
	/// round whose hook paused earlier in that round thus waits instead of
	/// being dropped.
	#[must_use]
	pub fn unpaused(&self, ready: Ready) -> Option<Ready> {
		self.hold_paused(self.state.clock.now(), ready, Instant::now())
	}

	/// Holds `ready` (due at `at` on the VM's clock) when its hook is paused
	/// at real instant `now`; a timer once per function, every other
	/// callback (a spawned child's lines each) in order.
	fn hold_paused(&self, at: Instant, ready: Ready, now: Instant) -> Option<Ready> {
		if self
			.state
			.paused
			.borrow()
			.get(ready.hook)
			.is_none_or(|p| now >= p.until)
		{
			return Some(ready);
		}
		let mut held = self.state.held.borrow_mut();
		if ready.hook != "timer"
			|| !held
				.iter()
				.any(|(_, h)| h.hook == ready.hook && h.func == ready.func)
		{
			held.push((at, ready));
		}
		None
	}

	/// When the earliest pending timer or sleep is due, on the VM's clock
	/// ([`Vm::clock`]).
	#[must_use]
	pub fn next_deadline(&self) -> Option<Instant> {
		self
			.state
			.timers
			.borrow()
			.iter()
			.map(|t| t.due)
			.chain(self.state.sleeps.borrow().iter().map(|(_, due)| *due))
			.min()
	}

	/// When [`Vm::notices`] next has news, in real time: now for a new
	/// pause, otherwise when the first unreported resumption is due.
	#[must_use]
	pub fn notice_deadline(&self) -> Option<Instant> {
		if !self.state.notices.borrow().is_empty() {
			return Some(Instant::now());
		}
		self
			.state
			.paused
			.borrow()
			.values()
			.filter(|p| !p.resumed)
			.map(|p| p.until)
			.min()
	}

	/// What its timers, sleeps and `tern.now` read ([`Setup::clock`]).
	#[must_use]
	pub fn clock(&self) -> &Clock {
		&self.state.clock
	}
}

impl Drop for Vm {
	fn drop(&mut self) {
		let (children, serial) = &*self.state.children.borrow();
		children.leave(*serial, &self.state.finished);
		// Release callbacks while the VM is still open.
		self.state.timers.borrow_mut().clear();
		self.state.callbacks.borrow_mut().clear();
		// Their stdin closes after what was queued.
		#[cfg(hosts)]
		self.state.spawned.borrow_mut().clear();
		// Their threads stop at their next read.
		for stream in self.state.streams.take().into_values() {
			stream.stop();
		}
		self.state.awaits.borrow_mut().clear();
		self.state.await_ready.borrow_mut().clear();
		self.state.held.borrow_mut().clear();
		self.state.slicing.borrow_mut().take();
	}
}

/// The error text of `error`: the innermost cause first, its traceback
/// after.
fn message(error: &mlua::Error) -> String {
	match error {
		mlua::Error::CallbackError { traceback, cause } => format!("{}\n{traceback}", message(cause)),
		mlua::Error::WithContext { context, cause } => format!("{context}: {}", message(cause)),
		other => other.to_string(),
	}
}

/// Whether Luau can generate native code here: the build has the code generator
/// (`luau-jit`), the target allows executable memory and the CPU is one
/// Luau's code generator supports.
#[cfg(all(feature = "luau-jit", not(target_os = "ios")))]
fn codegen() -> bool {
	// SAFETY: a pure query of the host CPU; it touches no Lua state.
	unsafe { mlua::ffi::luau_codegen_supported() != 0 }
}

/// Builds without the code generator (dev builds) and iOS, which forbids
/// executable memory: the interpreter runs.
#[cfg(not(all(feature = "luau-jit", not(target_os = "ios"))))]
const fn codegen() -> bool {
	false
}

/// `require`: `"tern"` returns the API table; other modules stay in the owner
/// directory.
///
/// Finding a module's file asks the disk several times, on the UI thread in a
/// window VM, and any of those calls can block for seconds. So a string that
/// loaded a module is looked up once per requiring chunk: requiring it again,
/// as a handler does on each call, never touches the disk. A module among
/// `sources` never does.
fn require_fn(
	lua: &Lua,
	dir: &Path,
	api: &Table,
	profile: Profile,
	sources: Option<Rc<Sources>>,
) -> mlua::Result<Function> {
	let inner = lua.create_require_function(PluginRequire::new(dir, profile, sources))?;
	let api = api.clone();
	// By requiring chunk: the modules it loaded, by the string that named them.
	let loaded = lua.create_table()?;
	lua.create_function(move |lua, name: Value| {
		if let Value::String(s) = &name
			&& s.as_bytes() == b"tern"
		{
			return Ok(Value::Table(api.clone()));
		}
		let name = match name {
			Value::String(s) if profile == Profile::Carly => {
				let text = s.to_str()?;
				if !text.starts_with('.') && !text.starts_with('@') && !text.starts_with('/') {
					Value::String(lua.create_string(format!("./{text}"))?)
				} else {
					Value::String(s)
				}
			},
			other => other,
		};
		let Some(chunk) = requiring_chunk(lua) else {
			return inner.call(name);
		};
		let modules = match loaded.raw_get::<Option<Table>>(chunk.as_str())? {
			Some(modules) => modules,
			None => {
				let modules = lua.create_table()?;
				loaded.raw_set(chunk, &modules)?;
				modules
			},
		};
		let module = modules.raw_get::<Value>(&name)?;
		if !module.is_nil() {
			return Ok(module);
		}
		let module = inner.call::<Value>(&name)?;
		modules.raw_set(name, &module)?;
		Ok(module)
	})
}

/// The chunk name of the innermost Lua function calling the running native
/// one: what `require` resolves a path against.
fn requiring_chunk(lua: &Lua) -> Option<String> {
	(1..)
		.map_while(|level| {
			lua.inspect_stack(level, |debug| {
				let source = debug.source();
				(source.what != "C")
					.then_some(source.source)
					.flatten()
					.map(Cow::into_owned)
			})
		})
		.find_map(|chunk| chunk)
}

/// What `file` loads from: `sources` when it is there, else the disk.
fn read<'a>(sources: Option<&'a Sources>, file: &Path) -> io::Result<Cow<'a, [u8]>> {
	match sources.and_then(|sources| sources.file(file)) {
		Some(source) => Ok(Cow::Borrowed(source)),
		None => std::fs::read(file).map(Cow::Owned),
	}
}

/// Luau require-by-string navigation; plugin paths stay in their package,
/// Carly paths may resolve any file, and `.luaurc` aliases are disabled.
#[derive(Debug)]
struct PluginRequire {
	/// The base directory for relative module paths (absolute, normalized).
	root:     PathBuf,
	/// Whether named scratch chunks may resolve modules from the root.
	profile:  Profile,
	/// The current module path, without extension.
	module:   PathBuf,
	/// The file the module path resolves to, if any.
	resolved: Option<PathBuf>,
	/// The package's files, when they were read ahead ([`Owner::sources`]).
	sources:  Option<Rc<Sources>>,
}

impl PluginRequire {
	fn new(root: &Path, profile: Profile, sources: Option<Rc<Sources>>) -> Self {
		let root = normalize(root);
		Self { module: root.clone(), root, profile, resolved: None, sources }
	}

	/// The file module path `path` names: `path.luau`, `path.lua` or
	/// `path/init.luau|lua`; `Ok(None)` for a plain directory. `is_file` and
	/// `is_dir` say what exists.
	fn resolve(
		path: &Path,
		is_file: impl Fn(&Path) -> bool,
		is_dir: impl Fn(&Path) -> bool,
	) -> Result<Option<PathBuf>, NavigateError> {
		let mut found = None;
		let mut candidates: Vec<PathBuf> = Sources::EXTENSIONS
			.iter()
			.map(|ext| {
				let mut file = path.as_os_str().to_owned();
				file.push(".");
				file.push(ext);
				PathBuf::from(file)
			})
			.collect();
		let dir = is_dir(path);
		if dir {
			candidates.extend(
				Sources::EXTENSIONS
					.iter()
					.map(|ext| path.join(format!("init.{ext}"))),
			);
		}
		for candidate in candidates {
			if is_file(&candidate) && found.replace(candidate).is_some() {
				return Err(NavigateError::Ambiguous);
			}
		}
		match found {
			Some(file) => Ok(Some(file)),
			None if dir => Ok(None),
			None => Err(NavigateError::NotFound),
		}
	}

	/// Whether `file` is a file: among the sources read ahead, else on the
	/// disk.
	fn is_file(&self, file: &Path) -> bool {
		self
			.sources
			.as_ref()
			.is_some_and(|sources| sources.file(file).is_some())
			|| file.is_file()
	}

	/// Points at a module when it lies inside the owner's module directory.
	///
	/// The disk answers for one that was not read ahead: past the bounds of
	/// [`Sources::read`], written since, or named in another case where the
	/// file system ignores it.
	fn go(&mut self, module: PathBuf) -> Result<(), NavigateError> {
		if self.profile != Profile::Carly && !module.starts_with(&self.root) {
			return Err(NavigateError::NotFound);
		}
		if let Some(sources) = &self.sources {
			let found =
				Self::resolve(&module, |file| sources.file(file).is_some(), |dir| sources.dir(dir));
			if !matches!(found, Err(NavigateError::NotFound)) {
				self.resolved = found?;
				self.module = module;
				return Ok(());
			}
		}
		self.resolved = Self::resolve(&module, Path::is_file, Path::is_dir)?;
		if self.profile != Profile::Carly {
			let file = self.resolved.as_deref().unwrap_or(&module);
			let root = self
				.root
				.canonicalize()
				.map_err(|_| NavigateError::NotFound)?;
			if !file
				.canonicalize()
				.map_err(|_| NavigateError::NotFound)?
				.starts_with(root)
			{
				return Err(NavigateError::NotFound);
			}
		}
		self.module = module;
		Ok(())
	}
}

impl Require for PluginRequire {
	fn is_require_allowed(&self, chunk_name: &str) -> bool {
		chunk_name.starts_with('@') || (self.profile == Profile::Carly && chunk_name.starts_with('='))
	}

	fn reset(&mut self, chunk_name: &str) -> Result<(), NavigateError> {
		if self.profile == Profile::Carly && chunk_name.starts_with('=') {
			// A virtual entry inside the root gives ./module its usual resolution.
			self.module = self.root.join("__carly");
			self.resolved = None;
			return Ok(());
		}
		let name = chunk_name
			.strip_prefix('@')
			.ok_or(NavigateError::NotFound)?;
		let name = match name.rsplit_once(':') {
			Some((path, line)) if line.parse::<u32>().is_ok() => path,
			_ => name,
		};
		let file = normalize(Path::new(name));
		if (self.profile != Profile::Carly && !file.starts_with(&self.root)) || !self.is_file(&file) {
			return Err(NavigateError::NotFound);
		}
		let module = if file.file_stem().is_some_and(|s| s == "init") {
			file
				.parent()
				.map(Path::to_path_buf)
				.ok_or(NavigateError::NotFound)?
		} else {
			file.with_extension("")
		};
		self.module = module;
		self.resolved = Some(file);
		Ok(())
	}

	fn jump_to_alias(&mut self, path: &str) -> Result<(), NavigateError> {
		if self.profile != Profile::Carly {
			return Err(NavigateError::NotFound);
		}
		let path = Path::new(path);
		let full;
		let path = normalize(if path.is_absolute() {
			path
		} else {
			full = self.root.join(path);
			&full
		});
		let file = if path.is_file()
			&& path
				.extension()
				.and_then(|ext| ext.to_str())
				.is_some_and(|ext| Sources::EXTENSIONS.contains(&ext))
		{
			Some(path)
		} else {
			Self::resolve(&path, Path::is_file, Path::is_dir)?
		}
		.ok_or(NavigateError::NotFound)?;
		self.module = if file.file_stem().is_some_and(|stem| stem == "init") {
			file
				.parent()
				.map(Path::to_path_buf)
				.ok_or(NavigateError::NotFound)?
		} else {
			file.with_extension("")
		};
		self.resolved = Some(file);
		Ok(())
	}

	fn to_parent(&mut self) -> Result<(), NavigateError> {
		let parent = self
			.module
			.parent()
			.ok_or(NavigateError::NotFound)?
			.to_path_buf();
		self.go(parent)
	}

	fn to_child(&mut self, name: &str) -> Result<(), NavigateError> {
		if Path::new(name).components().count() != 1
			|| !matches!(Path::new(name).components().next(), Some(Component::Normal(_)))
		{
			return Err(NavigateError::NotFound);
		}
		let child = self.module.join(name);
		self.go(child)
	}

	fn has_module(&self) -> bool {
		self
			.resolved
			.as_deref()
			.is_some_and(|file| self.is_file(file))
	}

	fn cache_key(&self) -> String {
		self
			.resolved
			.as_deref()
			.unwrap_or(&self.module)
			.display()
			.to_string()
	}

	fn has_config(&self) -> bool {
		false
	}

	fn config(&self) -> io::Result<Vec<u8>> {
		Err(io::Error::from(io::ErrorKind::NotFound))
	}

	fn loader(&self, lua: &Lua) -> mlua::Result<Function> {
		let file = self
			.resolved
			.as_deref()
			.ok_or_else(|| mlua::Error::runtime(tr!("vm_static.no_module")))?;
		let source = read(self.sources.as_deref(), file).map_err(mlua::Error::external)?;
		lua.load(&*source)
			.set_name(format!("@{}", file.display()))
			.into_function()
	}
}

#[cfg(test)]
mod tests;
