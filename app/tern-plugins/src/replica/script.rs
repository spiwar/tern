use std::{
	cell::{Cell, RefCell},
	rc::Rc,
	time::{Duration, Instant},
};

use mlua::{Function, IntoLuaMulti, Lua, Table, Value, VmState, thread::ThreadStatus};
use serde_json::Value as Json;
use stencil_ui::{Document, NodeId, ui};

use super::{Events, MAX_BATCH, MAX_PACKET, Tree, UiEvent, UiOp, leases::Surface};

mod runtime;
mod views;
pub use runtime::Source;

#[derive(Default)]
struct Batch {
	ops:      Vec<UiOp>,
	bytes:    usize,
	sent:     Vec<UiEvent>,
	in_event: bool,
}
impl Batch {
	fn send(&mut self, key: String, name: String, value: String) -> mlua::Result<()> {
		let event = UiEvent { key, name, value, ..UiEvent::default() };
		event.check().map_err(mlua::Error::runtime)?;
		self.charge(event.key.len() + event.name.len() + event.value.len())?;
		self.sent.push(event);
		Ok(())
	}

	fn charge(&mut self, bytes: usize) -> mlua::Result<()> {
		self.bytes += bytes + 64;
		if self.ops.len() + self.sent.len() >= MAX_BATCH || self.bytes > MAX_PACKET {
			return Err(mlua::Error::runtime("UI operation budget exceeded"));
		}
		Ok(())
	}
}
/// A script VM contains only pure Luau libraries, a model, a bounded
/// operation sink, its own packaged modules and messages, and its own
/// timers. It never installs the service API or a file-backed `require`.
pub struct Script {
	lua:      Lua,
	hooks:    Table,
	api:      Table,
	deadline: Rc<Cell<Instant>>,
	/// How long one hook or timer callback may run ([`Source::budget`]).
	budget:   Option<Duration>,
	batch:    Rc<RefCell<Batch>>,
	timers:   Rc<runtime::Timers>,
	views:    Rc<views::Views>,
}
/// Most memory one UI script may hold.
const MEMORY_LIMIT: usize = 32 << 20;

/// Starts a hook under `budget`: when it must have finished, if ever.
fn arm(deadline: &Cell<Instant>, budget: Option<Duration>) -> Option<Instant> {
	let end = Instant::now() + budget?;
	deadline.set(end);
	Some(end)
}

/// The error of a hook (`what`) that ran past `budget`.
fn exceeded(what: &str, budget: Option<Duration>) -> String {
	format!("UI {what} exceeded {}ms", budget.map_or(0, |b| b.as_millis()))
}

enum Driver {
	Window,
	Hosted,
}

impl Script {
	/// Evaluate a hosted replica's entry under its memory and execution budgets,
	/// without capabilities.
	pub fn new(source: impl Into<Source>) -> Result<Self, String> {
		Self::with_caps(source, super::cap::Caps::default())
	}

	/// [`Self::new`] reaching exactly the capabilities granted in `caps`.
	pub fn with_caps(source: impl Into<Source>, caps: super::cap::Caps) -> Result<Self, String> {
		Self::load(&source.into(), caps, Driver::Hosted).map_err(|e| e.to_string())
	}

	fn load(source: &Source, caps: super::cap::Caps, driver: Driver) -> mlua::Result<Self> {
		source.check()?;
		let lua = Lua::new();
		// Native compilation blocks the caller before any Luau interrupt can run.
		#[cfg(feature = "luau-jit")]
		lua.enable_jit(cfg!(hosts) && matches!(driver, Driver::Hosted));
		#[cfg(not(feature = "luau-jit"))]
		let _ = driver;
		lua.set_memory_limit(MEMORY_LIMIT)?;
		lua.sandbox(true)?;
		let env = lua.create_table()?;
		for k in [
			"assert", "error", "pcall", "ipairs", "pairs", "next", "select", "tonumber", "tostring",
			"type", "typeof", "math", "string", "table", "utf8", "bit32", "buffer",
		] {
			env.raw_set(k, lua.globals().get::<Value>(k)?)?;
		}
		let budget = source.budget();
		let deadline = Rc::new(Cell::new(Instant::now()));
		// Without a budget no interrupt runs: Luau reaches one at every call,
		// return and loop iteration.
		if budget.is_some() {
			let limit = deadline.clone();
			lua.set_interrupt(move |_| {
				Ok(if Instant::now() >= limit.get() {
					VmState::Yield
				} else {
					VmState::Continue
				})
			});
		}
		let kit = lua
			.load(include_str!("../../../../sdk/plugins/ui/widgets.luau"))
			.set_name("tern.kit")
			.set_environment(env.clone())
			.into_function()?;
		let kit_thread = lua.create_thread(kit)?;
		arm(&deadline, budget);
		let helpers: Table = kit_thread.resume(())?;
		if kit_thread.status() != ThreadStatus::Finished {
			return Err(mlua::Error::runtime(exceeded("kit initialization", budget)));
		}
		helpers.set_readonly(true);
		let tern = lua.create_table()?;
		tern.set("kit", helpers)?;
		runtime::install(&lua, &env, &tern, source, deadline.clone())?;
		tern.set_readonly(true);
		env.raw_set("tern", tern)?;
		env.set_readonly(true);
		let entry = lua
			.load(source.entry.as_str())
			.set_name("plugin-ui")
			.set_environment(env)
			.into_function()?;
		let api = lua.create_table()?;
		let batch = Rc::new(RefCell::new(Batch::default()));
		macro_rules! op {
			($name:literal, $args:pat, $ty:ty, $cost:expr, $op:expr) => {{
				let sink = batch.clone();
				api.raw_set(
					$name,
					lua.create_function(move |_, args: $ty| {
						let $args = args;
						let mut sink = sink.borrow_mut();
						sink.charge($cost)?;
						sink.ops.push($op);
						Ok(())
					})?,
				)?;
			}};
		}
		op!(
			"el",
			(k, p, t),
			(String, String, String),
			k.len() + p.len() + t.len(),
			UiOp::El(k, p, t)
		);
		op!("text", (k, v), (String, String), k.len() + v.len(), UiOp::Text(k, v));
		op!(
			"attr",
			(k, a, v),
			(String, String, String),
			k.len() + a.len() + v.len(),
			UiOp::Attr(k, a, v)
		);
		op!("classes", (k, v), (String, String), k.len() + v.len(), UiOp::Classes(k, v));
		op!("field", (k, v), (String, String), k.len() + v.len(), UiOp::Field(k, v));
		op!("debounce", (k, ms), (String, u16), k.len(), UiOp::Debounce(k, ms));
		let sink = batch.clone();
		api.raw_set(
			"bind",
			lua.create_function(move |_, (k, name, cadence): (String, String, Option<String>)| {
				use super::events::FRAME_SCROLL;
				let mut sink = sink.borrow_mut();
				if cadence.is_some() && !(name == "scroll" && cadence.as_deref() == Some("frame")) {
					return Err(mlua::Error::runtime("only scroll supports the 'frame' cadence"));
				}
				if name == "scroll" {
					sink.charge(k.len() + FRAME_SCROLL.len())?;
					sink.ops.push(if cadence.is_some() {
						UiOp::Attr(k.clone(), FRAME_SCROLL.into(), String::new())
					} else {
						UiOp::Unset(k.clone(), FRAME_SCROLL.into())
					});
				}
				sink.charge(k.len() + name.len())?;
				sink.ops.push(UiOp::Bind(k, name));
				Ok(())
			})?,
		)?;
		op!("scroll", (k, x, y), (String, i32, i32), k.len(), UiOp::Scroll(k, x, y));
		op!("follow", (k, on), (String, Option<bool>), k.len(), UiOp::Follow(k, on.unwrap_or(true)));
		op!(
			"scroll_into_view",
			(k, align),
			(String, Option<String>),
			k.len() + align.as_ref().map_or(0, String::len),
			UiOp::IntoView(k, align.unwrap_or_default())
		);
		op!("fragment", k, String, k.len(), UiOp::Fragment(k));
		op!("remove", k, String, k.len(), UiOp::Remove(k));
		op!(
			"insert",
			(k, p, b),
			(String, String, Option<String>),
			k.len() + p.len() + b.as_ref().map_or(0, String::len),
			UiOp::Insert(k, p, b)
		);
		op!("unset", (k, a), (String, String), k.len() + a.len(), UiOp::Unset(k, a));
		op!("svg", (k, v), (String, String), k.len() + v.len(), UiOp::Svg(k, v));
		op!(
			"embed",
			(k, kind, v),
			(String, String, String),
			k.len() + kind.len() + v.len(),
			UiOp::Embed(k, kind, v)
		);
		op!(
			"split",
			(k, left, grip, right, bp, col),
			(String, String, String, String, u16, bool),
			k.len() + left.len() + grip.len() + right.len(),
			UiOp::Split(k, left, grip, right, bp, col)
		);
		let views = Rc::new(views::Views::new(caps));
		let sink = batch.clone();
		views::bind(
			&lua,
			&api,
			&views,
			Rc::new(move |cost, op| {
				let mut b = sink.borrow_mut();
				b.charge(cost)?;
				b.ops.push(op);
				Ok(())
			}),
		)?;
		let sink = batch.clone();
		api.raw_set(
			"send",
			lua.create_function(move |_, (k, e, v): (String, String, String)| {
				let mut b = sink.borrow_mut();
				if !b.in_event {
					return Err(mlua::Error::runtime("UI send requires an event handler"));
				}
				b.send(k, e, v)
			})?,
		)?;
		// A built-in may mirror its model or report a capability reply
		// outside an input turn. Neither the service nor operation is chosen
		// by Luau. This grants no gesture and does not change `ui.send`.
		if !source.publications.is_empty() {
			let ports = lua.create_table()?;
			for &(key, name) in source.publications {
				let sink = batch.clone();
				ports.raw_set(
					name,
					lua.create_function(move |_, value: String| {
						sink.borrow_mut().send(key.into(), name.into(), value)
					})?,
				)?;
			}
			ports.set_readonly(true);
			api.raw_set("publish", ports)?;
		}
		let timers = Rc::new(runtime::Timers::default());
		let sink = batch.clone();
		runtime::bind(
			&lua,
			&api,
			&timers,
			Rc::new(move |cost, op| {
				let mut b = sink.borrow_mut();
				b.charge(cost)?;
				b.ops.push(op);
				Ok(())
			}),
		)?;
		api.set_readonly(true);
		let thread = lua.create_thread(entry)?;
		let end = arm(&deadline, budget);
		let hooks: Table = thread.resume(())?;
		if thread.status() != ThreadStatus::Finished || end.is_some_and(|end| Instant::now() >= end) {
			return Err(mlua::Error::runtime(exceeded("initialization", budget)));
		}
		let _: Function = hooks.get("mount")?;
		Ok(Self { lua, hooks, api, deadline, budget, batch, timers, views })
	}

	/// Hear every capability this VM uses: providers call `wake` (weakly) when
	/// they publish; the owner then runs [`Self::refresh`].
	pub fn listen(&self, wake: Rc<super::cap::Wake>) {
		self.views.listen(wake);
	}

	/// Settle answered calls, published revisions and list windows outside
	/// of any hook (after a provider's publish).
	pub fn refresh(&self) -> Result<Vec<UiOp>, String> {
		let mut ops = Vec::new();
		self.views.flush(self, &mut ops)?;
		Ok(ops)
	}

	fn call(&self, name: &str, args: impl IntoLuaMulti) -> Result<Vec<UiOp>, String> {
		let f = self
			.hooks
			.raw_get::<Option<Function>>(name)
			.map_err(|e| e.to_string())?;
		let Some(f) = f else {
			return Ok(Vec::new());
		};
		self.run(name, f, args)
	}

	/// Run one hook or timer callback under the source's budget; its operations
	/// also retire the timers owned by removed keys.
	fn run(&self, name: &str, f: Function, args: impl IntoLuaMulti) -> Result<Vec<UiOp>, String> {
		let start = Instant::now();
		let end = arm(&self.deadline, self.budget);
		let thread = self.lua.create_thread(f).map_err(|e| e.to_string())?;
		self.batch.borrow_mut().in_event = name == "event";
		let result = thread.resume::<()>(args);
		let elapsed = start.elapsed();
		let mut b = self.batch.borrow_mut();
		b.bytes = 0;
		b.in_event = false;
		let ops = std::mem::take(&mut b.ops);
		if thread.status() != ThreadStatus::Finished
			|| end.is_some_and(|end| Instant::now() >= end)
			|| result.is_err()
		{
			b.sent.clear();
			return Err(
				result
					.err()
					.map_or_else(|| exceeded(name, self.budget), |e| e.to_string()),
			);
		}
		if elapsed >= Duration::from_millis(4) {
			tracing::debug!(hook = name, ?elapsed, "UI hook exceeded soft budget");
		}
		drop(b);
		// Luau has no emergency collection: an allocation past the limit fails
		// even when garbage fills it. A renderer that rebuilds big tables each
		// hook (a task manager's hundreds of rows) would leave the next hook
		// without room while the incremental collector lags.
		if self.lua.used_memory() > MEMORY_LIMIT / 2 {
			self.lua.gc_collect().map_err(|e| e.to_string())?;
		}
		self.timers.observe(&ops);
		let mut ops = ops;
		// Row, retire, reply and change hooks run inside the outer flush.
		self.views.flush(self, &mut ops)?;
		Ok(ops)
	}

	/// Set the driver's clock (ms) that `ui.after`/`ui.every` count from.
	pub fn clock(&self, now_ms: f64) {
		self.timers.set_now(now_ms);
	}

	/// When the earliest pending timer comes due, on the driver's clock.
	pub fn next_timer(&self) -> Option<f64> {
		self.timers.next_due()
	}

	/// Run the callbacks due at `now_ms` (at most a bounded number per turn),
	/// each under the regular hook budget.
	pub fn run_timers(&self, now_ms: f64) -> Result<Vec<UiOp>, String> {
		self.clock(now_ms);
		let mut ops = Vec::new();
		for f in self.timers.take_due(&self.lua).map_err(|e| e.to_string())? {
			ops.extend(self.run("timer", f, self.api.clone())?);
			if ops.len() > MAX_BATCH {
				return Err("UI operation budget exceeded".into());
			}
		}
		Ok(ops)
	}

	/// Render the initial image or a subsequent service model.
	pub fn model(&self, first: bool, data: &Json) -> Result<Vec<UiOp>, String> {
		let data = crate::api::json::from_json(&self.lua, data).map_err(|e| e.to_string())?;
		self.call(if first { "mount" } else { "update" }, (self.api.clone(), data))
	}

	/// Deliver a bound event as `event(ui, ev)`; without that hook, forward
	/// it to the service unchanged.
	pub fn event(&self, ev: &UiEvent) -> Result<Vec<UiOp>, String> {
		// A bound list's viewport asking for another window never reaches the
		// script's own hooks.
		if &*ev.name == "range" && self.views.is_list(&ev.key) {
			self.views.want(&ev.key, &ev.value);
			return self.refresh();
		}
		let Some(f) = self
			.hooks
			.raw_get::<Option<Function>>("event")
			.map_err(|e| e.to_string())?
		else {
			self.batch.borrow_mut().sent.push(ev.clone());
			return Ok(Vec::new());
		};
		let table = ev.table(&self.lua).map_err(|e| e.to_string())?;
		// Only what a person did (a press, a key, a submitted field) lets a
		// capability write; timers, models and pointer motion never do.
		if matches!(&*ev.name, "click" | "dblclick" | "submit" | "keydown" | "input" | "drop") {
			return self
				.views
				.gesture(|| self.run("event", f, (self.api.clone(), table)));
		}
		self.run("event", f, (self.api.clone(), table))
	}

	/// Drain the event messages that the script addressed to its service.
	pub fn take_sent(&self) -> Vec<UiEvent> {
		std::mem::take(&mut self.batch.borrow_mut().sent)
	}

	/// Run the optional unmount hook under the regular execution budget.
	pub fn finish(&self) -> Result<(), String> {
		self.call("unmount", self.api.clone()).map(drop)
	}
}

struct State {
	script: Option<Script>,
	tree:   Tree,
	data:   Json,
	source: Source,
	events: Events,
	caps:   super::cap::Caps,
	/// Held here only: providers keep it weakly, so an unmounted instance
	/// stops hearing them.
	wake:   Option<Rc<super::cap::Wake>>,
}
impl State {
	fn tear_down(&mut self) {
		if let Some(script) = self.script.take()
			&& let Err(error) = script.finish()
		{
			tracing::warn!(%error,"UI unmount failed");
		}
	}

	fn patch(&mut self, doc: &mut Document, ops: Vec<UiOp>) -> Result<(), String> {
		self.tree.patch(doc, &ops)?;
		if let Some(s) = &self.script {
			for ev in s.take_sent() {
				self.events.deliver(&ev);
			}
		}
		Ok(())
	}

	fn event(&mut self, doc: &mut Document, ev: &UiEvent) -> Result<(), String> {
		let Some(script) = &self.script else {
			return Ok(());
		};
		script.clock(doc.now);
		let ops = script.event(ev)?;
		self.patch(doc, ops)
	}

	fn tick(&mut self, doc: &mut Document) -> Result<(), String> {
		let Some(script) = &self.script else {
			return Ok(());
		};
		let ops = script.run_timers(doc.now)?;
		self.patch(doc, ops)
	}

	fn refresh(&mut self, doc: &mut Document) -> Result<(), String> {
		let Some(script) = &self.script else {
			return Ok(());
		};
		script.clock(doc.now);
		let ops = script.refresh()?;
		self.patch(doc, ops)
	}
}
impl Drop for State {
	fn drop(&mut self) {
		self.tear_down();
	}
}
/// A local native replica. Each pane has a separate Lua heap and deadline,
/// including identical source bundles.
pub struct Instance {
	state: Rc<RefCell<State>>,
}
impl Instance {
	/// Mount a restricted UI without host resource grants.
	pub fn mount(
		source: impl Into<Source>,
		doc: &mut Document,
		parent: NodeId,
		data: Json,
	) -> Result<Self, String> {
		Self::mount_with(source, doc, parent, data, super::cap::Host::default())
	}

	/// Mount an isolated script with the host's grants: it owns the leased
	/// leaves, reaches only the granted capabilities and names only the host's
	/// icons.
	pub fn mount_with(
		source: impl Into<Source>,
		doc: &mut Document,
		parent: NodeId,
		data: Json,
		host: super::cap::Host,
	) -> Result<Self, String> {
		let caps = host.caps.clone();
		let tree = Tree::mount_with(doc, parent, host)?;
		let root = tree.root;
		let state = Rc::new(RefCell::new(State {
			script: None,
			tree,
			data,
			source: source.into(),
			events: Rc::default(),
			caps,
			wake: None,
		}));
		let weak = Rc::downgrade(&state);
		state.borrow_mut().wake = Some(Rc::new(move |doc: Option<&mut Document>| {
			// Window-side providers publish with the document this instance draws
			// in.
			if let (Some(s), Some(doc)) = (weak.upgrade(), doc) {
				// A provider publishing from inside this instance's own hook is
				// settled by that hook's flush.
				let Ok(mut st) = s.try_borrow_mut() else {
					return;
				};
				let r = st.refresh(doc);
				drop(st);
				Self::settle(&s, doc, r);
			}
		}));
		let weak = Rc::downgrade(&state);
		doc.on_unmount(root, move || {
			if let Some(s) = weak.upgrade()
				&& let Ok(mut s) = s.try_borrow_mut()
			{
				s.tear_down();
			}
		});
		let weak = Rc::downgrade(&state);
		state.borrow_mut().tree.listener = Some(Rc::new(move |doc, ev| {
			if let Some(s) = weak.upgrade() {
				let r = s.borrow_mut().event(doc, ev);
				Self::settle(&s, doc, r);
			}
		}));
		Self::reload(&state, doc);
		Ok(Self { state })
	}

	fn reload(s: &Rc<RefCell<State>>, doc: &mut Document) {
		let result: Result<(), String> = (|| {
			let mut state = s.borrow_mut();
			state.tear_down();
			state.tree.surface(doc, Some(Surface::Script));
			let script = Script::load(&state.source, state.caps.clone(), Driver::Window)
				.map_err(|e| e.to_string())?;
			if let Some(wake) = &state.wake {
				script.listen(wake.clone());
			}
			script.clock(doc.now);
			let ops = script.model(true, &state.data)?;
			state.script = Some(script);
			state.patch(doc, ops)
		})();
		Self::settle(s, doc, result);
	}

	/// Fault the instance, or wake it at its earliest timer.
	fn settle(s: &Rc<RefCell<State>>, doc: &mut Document, result: Result<(), String>) {
		if let Err(error) = result {
			Self::fault(s, doc, &error);
			return;
		}
		let (root, due) = {
			let st = s.borrow();
			(st.tree.root, st.script.as_ref().and_then(Script::next_timer))
		};
		let Some(due) = due else {
			return;
		};
		let weak = Rc::downgrade(s);
		// Wakes the instance's earliest timer; owned by its root, so retiring
		// the root cancels it.
		doc.debounce(root, (due - doc.now).max(0.0), move |doc| {
			if let Some(s) = weak.upgrade() {
				let r = s.borrow_mut().tick(doc);
				Self::settle(&s, doc, r);
			}
		});
	}

	fn fault(s: &Rc<RefCell<State>>, doc: &mut Document, error: &str) {
		let mut state = s.borrow_mut();
		state.tear_down();
		state.tree.surface(doc, Some(Surface::Fault));
		let root = state.tree.root;
		let reload = Rc::downgrade(s);
		let disable = reload.clone();
		ui!(patch doc, root =>
			<div>
				<p>{error}</p>
				<button class="btn sm" on:click={move |doc, _| {
					if let Some(s) = reload.upgrade() {
						Self::reload(&s, doc);
					}
				}}>"Reload"</button>
				<button class="btn sm quiet" on:click={move |doc, _| {
					if let Some(s) = disable.upgrade() {
						s.borrow_mut().tree.disable(doc);
					}
				}}>"Disable"</button>
			</div>
		);
	}

	/// Root that owns the VM's native bindings.
	pub fn root(&self) -> NodeId {
		self.state.borrow().tree.grant_host()
	}

	/// Whether this instance has a running pane program, not a fault/disable
	/// card.
	pub fn enabled(&self) -> bool {
		self.state.borrow().script.is_some()
	}

	/// Transfer a host-authorized native subtree to this instance.
	pub fn grant(&self, doc: &mut Document, token: String, node: NodeId) -> Result<(), String> {
		self.state.borrow_mut().tree.grant(doc, token, node)
	}

	/// Remove a grant, even when the script is currently displaying it.
	pub fn revoke(&self, doc: &mut Document, token: &str) {
		self.state.borrow_mut().tree.revoke(doc, token);
	}

	/// Approve a host-owned image for this instance's canvases under `token`.
	pub fn grant_image(
		&self,
		doc: &mut Document,
		token: String,
		key: stencil_ui::ImageKey,
	) -> Result<(), String> {
		self.state.borrow_mut().tree.grant_image(doc, token, key)
	}

	/// Withdraw an image grant; canvases drawing it repaint without it.
	pub fn revoke_image(&self, doc: &mut Document, token: &str) {
		self.state.borrow_mut().tree.revoke_image(doc, token);
	}

	/// Apply a service model, surfacing script faults inside this instance.
	pub fn update(&self, doc: &mut Document, data: Json) -> Result<(), String> {
		let r: Result<(), String> = (|| {
			let mut s = self.state.borrow_mut();
			s.data = data;
			let Some(script) = &s.script else {
				return Ok(());
			};
			script.clock(doc.now);
			let ops = script.model(false, &s.data)?;
			s.patch(doc, ops)
		})();
		Self::settle(&self.state, doc, r.clone());
		r
	}

	/// Dispatch a host event to this instance's bound script.
	pub fn event(&self, doc: &mut Document, ev: &UiEvent) -> Result<(), String> {
		let r = self.state.borrow_mut().event(doc, ev);
		Self::settle(&self.state, doc, r.clone());
		r
	}

	/// Take events buffered before the service endpoint was installed.
	pub fn drain_service_events(&self) -> Vec<UiEvent> {
		self.state.borrow().events.take()
	}

	/// Bind this pane's epoch-pinned endpoint for future service events.
	pub fn set_service_sink(&self, sink: super::ServiceSink) {
		self.state.borrow().events.install(sink);
	}

	/// Remove the subtree and stop its restricted VM.
	pub fn unmount(self, doc: &mut Document) -> Result<(), String> {
		let root = self.root();
		self.state.borrow().tree.release_rows(doc);
		if doc.contains(root) {
			doc.remove(root);
		}
		self.state.borrow_mut().tear_down();
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use stencil_ui::{Document, InputEvent};

	use super::*;

	#[cfg(all(feature = "luau-jit", hosts))]
	#[test]
	fn native_replicas_interpret_entry_and_required_module() {
		// SAFETY: this query does not touch Lua state.
		if unsafe { mlua::ffi::luau_codegen_supported() } == 0 {
			return;
		}

		let mut source = Source::from(
			r#"local module = require("module")
			return {
				mount = function(ui) ui.el("ready", "", "div") end,
				inspect = function(probe) return probe(), module(probe) end,
			}"#,
		);
		source
			.modules
			.insert("module".into(), "return function(probe) return probe() end".into());
		let mut doc = Document::new();
		let body = doc.body();
		let instance = Instance::mount(source, &mut doc, body, Json::Null).unwrap();
		let state = instance.state.borrow();
		assert!(state.tree.node("ready").is_some());
		let script = state.script.as_ref().unwrap();
		let probe = script
			.lua
			.create_function(|lua, ()| {
				let thread = lua.current_thread();
				// SAFETY: frame 1 is the caller on this running Lua thread.
				Ok(unsafe { mlua::ffi::lua_hascustomexecution(thread.state(), 1) != 0 })
			})
			.unwrap();
		let inspect: Function = script.hooks.get("inspect").unwrap();
		arm(&script.deadline, script.budget);
		let native: (bool, bool) = inspect.call(probe).unwrap();
		assert_eq!(native, (false, false), "replica entry or module ran as native code");
	}

	#[test]
	fn model_publications_are_host_bound_and_do_not_grant_event_sends() {
		let entry = r#"return {mount=function(ui)
			assert(not pcall(ui.send, "app", "edit", "model"))
			if ui.publish then
				assert(ui.publish.edit == nil)
				ui.publish.selection("selected")
			end
		end}"#;
		let external = Script::new(entry).unwrap();
		external.model(true, &Json::Null).unwrap();
		assert!(external.take_sent().is_empty());

		let source = Source { publications: &[("app", "selection")], ..Source::from(entry) };
		let mut doc = Document::new();
		let body = doc.body();
		let instance = Instance::mount(source, &mut doc, body, Json::Null).unwrap();
		let events = Rc::new(RefCell::new(Vec::new()));
		let inbox = Rc::clone(&events);
		instance.set_service_sink(Rc::new(move |ev| inbox.borrow_mut().push(ev.clone())));
		assert_eq!(&*events.borrow(), &[UiEvent::named("app", "selection", "selected")]);
	}

	#[test]
	fn keyed_field_echo_keeps_ime_and_dispatches_only_from_its_instance() {
		let mut doc = Document::new();
		let body = doc.body();
		let source = r#"return {mount=function(ui,x)ui.el("f","","input");ui.field("f",x);ui.bind("f","input") end,update=function(ui,x)ui.field("f",x)end}"#;
		let a = Instance::mount(source, &mut doc, body, "ab".into()).unwrap();
		let b = Instance::mount(source, &mut doc, body, "z".into()).unwrap();
		let node = a.state.borrow().tree.node("f").unwrap();
		doc.focus(node);
		doc.select_input_range(node, 1, 1);
		doc.handle_input(InputEvent::Preedit { text: "ni".into(), cursor: None });
		a.update(&mut doc, "ab".into()).unwrap();
		assert_eq!(doc.node(node).input().preedit().unwrap().text, "ni");
		assert_eq!(doc.node(node).input().caret(), 1);
		doc.handle_input(InputEvent::Preedit { text: String::new(), cursor: None });
		doc.handle_input(InputEvent::Text("你".into()));
		let heard = a.drain_service_events();
		assert_eq!(heard.len(), 1);
		assert_eq!((&*heard[0].key, &*heard[0].name, &*heard[0].value), ("f", "input", "a你b"));
		assert_eq!(heard[0].selection, Some((4, 4)), "caret after the committed text");
		assert!(b.drain_service_events().is_empty());
		a.unmount(&mut doc).unwrap();
		assert!(!doc.contains(node));
		assert!(doc.contains(b.root()));
	}

	#[test]
	fn debounced_input_coalesces_edits_and_cancels_when_the_instance_closes() {
		let mut doc = Document::new();
		let body = doc.body();
		let a=Instance::mount(r#"return {mount=function(ui)ui.el("f","","input");ui.bind("f","input");ui.debounce("f",20)end}"#,&mut doc,body,Json::Null).unwrap();
		let seen = Rc::new(RefCell::new(Vec::new()));
		let sink = seen.clone();
		a.set_service_sink(Rc::new(move |ev: &UiEvent| sink.borrow_mut().push(ev.value.clone())));
		doc.focus(a.state.borrow().tree.node("f").unwrap());
		doc.handle_input(InputEvent::Text("x".into()));
		doc.handle_input(InputEvent::Text("y".into()));
		assert!(seen.borrow().is_empty());
		doc.update(21.);
		doc.run_callbacks();
		assert_eq!(&*seen.borrow(), &["xy"]);
		doc.handle_input(InputEvent::Text("z".into()));
		a.unmount(&mut doc).unwrap();
		doc.update(50.);
		doc.run_callbacks();
		assert_eq!(&*seen.borrow(), &["xy"]);
	}

	#[test]
	fn denied_io_and_runaway_hook_replace_only_the_faulting_subtree() {
		let source = r#"return {mount=function(ui,_)assert(tern.fs==nil and os==nil and io==nil and loadstring==nil and getfenv==nil);assert(not pcall(require,"../host"));assert(not pcall(require,"fs"));ui.el("b","","button");ui.text("b","ready")end, event=function()while true do end end}"#;
		let mut doc = Document::new();
		let body = doc.body();
		let a = Instance::mount(source, &mut doc, body, Json::Null).unwrap();
		let b = Instance::mount(source, &mut doc, body, Json::Null).unwrap();
		assert_eq!(doc.text_content(b.root()), "ready");
		assert!(
			a.event(&mut doc, &UiEvent::named("b", "click", ""))
				.is_err()
		);
		assert!(doc.text_content(a.root()).contains("Reload"));
		assert_eq!(doc.text_content(b.root()), "ready");
	}

	#[test]
	fn a_builtin_renderer_runs_past_a_packages_budget() {
		use super::super::cap::{Access, Capability, Caps, Signal};

		/// A provider whose reads outlast a package's budget.
		struct Slow(Signal);
		impl Capability for Slow {
			fn request(&self, _: &Access, _: &str, _: &Json) -> Result<Json, String> {
				std::thread::sleep(runtime::PACKAGE_BUDGET * 2);
				Ok(Json::Bool(true))
			}

			fn signal(&self) -> &Signal {
				&self.0
			}
		}
		let entry =
			r#"return {mount=function(ui) ui.cap.request("slow", "read"); ui.el("t","","p") end}"#;
		let mount = |builtin| {
			let caps = Caps::default();
			caps.grant("slow", Rc::new(Slow(Signal::default())));
			Script::with_caps(Source { builtin, ..Source::from(entry) }, caps)
				.unwrap()
				.model(true, &Json::Null)
		};
		assert!(mount(true).is_ok());
		assert_eq!(mount(false).unwrap_err(), "UI mount exceeded 50ms");
	}

	#[test]
	fn checkpoint_reparent_preserves_the_original_control_and_64_bit_model() {
		use super::super::{Frame, Scene};
		let root = UiOp::El("old".into(), String::new(), "section".into());
		let input = UiOp::El("f".into(), "old".into(), "input".into());
		let init = vec![root, input, UiOp::Field("f".into(), "text".into())];
		let mut scene = Scene::default();
		scene.patch(&init).unwrap();
		let mut doc = Document::new();
		let body = doc.body();
		let mut tree = Tree::mount(&mut doc, body);
		tree.apply(&mut doc, &scene.checkpoint()).unwrap();
		let id = tree.node("f").unwrap();
		doc.focus(id);
		doc.select_input_range(id, 1, 1);
		scene
			.patch(&[
				UiOp::El("new".into(), String::new(), "main".into()),
				UiOp::Insert("f".into(), "new".into(), None),
				UiOp::Remove("old".into()),
			])
			.unwrap();
		let frame = Frame {
			headless: true,
			plugin:   "p".into(),
			bundle:   String::new(),
			epoch:    1,
			base:     0,
			revision: 8,
			data:     serde_json::json!({"ints":[u64::MAX,i64::MIN],"sample":0.5}),
			ops:      scene.checkpoint(),
		};
		let replay = Frame::decode(&frame.encode().unwrap()).unwrap();
		assert_eq!(replay.data, frame.data);
		tree.apply(&mut doc, &replay.ops).unwrap();
		assert_eq!(tree.node("f"), Some(id));
		assert_eq!(doc.focused(), Some(id));
		assert_eq!(doc.node(id).input().caret(), 1);
		assert_eq!(doc.parent(id), tree.node("new"));
	}

	#[test]
	fn unmount_calls_the_program_before_dropping_its_private_heap() {
		let vm=Script::new(r#"local active=true;return {mount=function()end,unmount=function()active=false end,event=function(ui)ui.send("scope","live",tostring(active))end}"#).unwrap();
		vm.model(true, &Json::Null).unwrap();
		vm.finish().unwrap();
		vm.event(&UiEvent::named("scope", "inspect", "")).unwrap();
		assert_eq!(vm.take_sent(), [UiEvent::named("scope", "live", "false")]);
	}

	use stencil_ui::{Key, Modifiers, Physical, Pointer, PointerButton};

	const LIST: &str = r#"
local sel, anchor = {}, nil
local function paint(ui)
	for i = 1, 4 do ui.classes("r" .. i, if sel[i] then "row sel" else "row") end
end
return {
	mount = function(ui)
		ui.el("list", "", "div")
		ui.shortcut("list", "escape", "clear")
		ui.shortcut("list", "down", "next")
		for i = 1, 4 do
			local k = "r" .. i
			ui.el(k, "list", "button"); ui.text(k, "row " .. i)
			ui.bind(k, "click"); ui.bind(k, "contextmenu")
		end
		ui.el("f", "list", "input"); ui.bind("f", "keydown")
		paint(ui)
	end,
	event = function(ui, ev)
		local i = tonumber(string.match(ev.key, "^r(%d)$") or "")
		if ev.ev == "click" and i then
			if ev.primary then sel[i] = (not sel[i]) or nil; anchor = i
			elseif ev.shift and anchor then
				sel = {}
				for j = math.min(anchor, i), math.max(anchor, i) do sel[j] = true end
			else sel = { [i] = true }; anchor = i end
		elseif ev.ev == "shortcut" and ev.value == "clear" then sel = {}
		elseif ev.ev == "shortcut" and ev.value == "next" then
			anchor = math.min((anchor or 0) + 1, 4); sel = { [anchor] = true }; ui.focus("r" .. anchor)
		elseif ev.ev == "contextmenu" then
			ui.el("menu", "", "div"); ui.layer("menu", "menu"); ui.text("menu", ev.target .. ":" .. ev.button)
		elseif ev.ev == "keydown" then ui.send("f", "key", ev.value)
		end
		paint(ui)
	end,
}"#;

	fn mods(shift: bool, primary: bool) -> Modifiers {
		Modifiers { shift, primary, ..Modifiers::default() }
	}

	fn press(doc: &mut Document, node: NodeId, button: PointerButton, mods: Modifiers) {
		let r = doc.rect(node).raw();
		let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
		let pointer = Pointer::MOUSE;
		doc.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		doc.handle_input(InputEvent::PointerUp { x, y, button, pointer, mods });
	}

	fn key(doc: &mut Document, key: Key) {
		let mods = Modifiers::default();
		doc.handle_input(InputEvent::KeyDown {
			key,
			mods,
			repeat: false,
			physical: Physical::default(),
		});
	}

	fn selected(doc: &Document, a: &Instance) -> Vec<bool> {
		let t = &a.state.borrow().tree;
		(1..=4)
			.map(|i| doc.has_class(t.node(&format!("r{i}")).unwrap(), "sel"))
			.collect()
	}

	#[test]
	fn primary_and_shift_clicks_toggle_and_extend_a_scripted_selection() {
		let mut doc = Document::new();
		doc.set_viewport(800.0, 600.0, 1.0);
		let body = doc.body();
		let a = Instance::mount(LIST, &mut doc, body, Json::Null).unwrap();
		let row = |a: &Instance, i: usize| a.state.borrow().tree.node(&format!("r{i}")).unwrap();
		press(&mut doc, row(&a, 1), PointerButton::Primary, mods(false, false));
		assert_eq!(selected(&doc, &a), [true, false, false, false]);
		press(&mut doc, row(&a, 3), PointerButton::Primary, mods(true, false));
		assert_eq!(selected(&doc, &a), [true, true, true, false], "shift extends from the anchor");
		press(&mut doc, row(&a, 2), PointerButton::Primary, mods(false, true));
		assert_eq!(selected(&doc, &a), [true, false, true, false], "primary toggles one row");
		press(&mut doc, row(&a, 4), PointerButton::Secondary, mods(false, false));
		let menu = a.state.borrow().tree.node("menu").expect("context menu");
		assert_eq!(doc.text_content(menu), "r4:secondary");
		assert_eq!(
			selected(&doc, &a),
			[true, false, true, false],
			"a right click keeps the selection"
		);
	}

	#[test]
	fn scoped_shortcuts_escape_and_traverse_but_never_take_ime_or_tab() {
		let mut doc = Document::new();
		doc.set_viewport(800.0, 600.0, 1.0);
		let body = doc.body();
		let a = Instance::mount(LIST, &mut doc, body, Json::Null).unwrap();
		let heard = Rc::new(RefCell::new(Vec::new()));
		let sink = heard.clone();
		a.set_service_sink(Rc::new(move |ev: &UiEvent| sink.borrow_mut().push(ev.value.clone())));
		let node = |k: &str| a.state.borrow().tree.node(k).unwrap();
		// Outside the instance the chord stays the window's.
		key(&mut doc, Key::Down);
		assert_eq!(selected(&doc, &a), [false; 4]);
		doc.focus(node("r1"));
		key(&mut doc, Key::Down);
		assert_eq!(selected(&doc, &a), [true, false, false, false]);
		key(&mut doc, Key::Down);
		assert_eq!(selected(&doc, &a), [false, true, false, false]);
		assert_eq!(doc.focused(), Some(node("r2")), "traversal moves focus inside the instance");
		key(&mut doc, Key::Escape);
		assert_eq!(selected(&doc, &a), [false; 4]);
		// A composing field keeps every key, the list's chords included.
		let f = node("f");
		doc.focus(f);
		doc.handle_input(InputEvent::Preedit { text: "ka".into(), cursor: None });
		key(&mut doc, Key::Down);
		assert_eq!(selected(&doc, &a), [false; 4]);
		assert!(heard.borrow().is_empty(), "no keydown while composing");
		assert_eq!(doc.node(f).input().preedit().unwrap().text, "ka");
		doc.handle_input(InputEvent::Preedit { text: String::new(), cursor: None });
		key(&mut doc, Key::Char('a'));
		assert_eq!(&*heard.borrow(), &["a"]);
		// Tab is focus traversal: binding it faults only this instance.
		let tab = Instance::mount(
			r#"return {mount=function(ui)ui.el("x","","div");ui.shortcut("x","tab","steal")end}"#,
			&mut doc,
			body,
			Json::Null,
		)
		.unwrap();
		assert!(!tab.enabled());
		assert!(a.enabled());
	}

	#[test]
	fn timers_follow_the_driver_clock_and_die_with_their_owner_and_instance() {
		let vm = Script::new(
			r#"local n = 0
return {
	mount = function(ui)
		ui.el("a", "", "div"); ui.el("b", "a", "span"); ui.el("c", "", "span")
		ui.after(10, function(u) u.text("b", "owned") end, "b")
		ui.every(20, function(u) n += 1; u.text("c", tostring(n)) end)
	end,
	event = function(ui) ui.remove("a") end,
}"#,
		)
		.unwrap();
		vm.clock(0.0);
		vm.model(true, &Json::Null).unwrap();
		assert_eq!(vm.next_timer(), Some(10.0));
		vm.event(&UiEvent::named("a", "click", "")).unwrap();
		assert_eq!(vm.next_timer(), Some(20.0), "removing a cancels the timer its child owned");
		// A stalled clock runs a repeat once, then resumes from now.
		assert_eq!(vm.run_timers(500.0).unwrap(), [UiOp::Text("c".into(), "1".into())]);
		assert_eq!(vm.next_timer(), Some(520.0));
		assert!(
			Script::new(r#"return {mount=function(ui)ui.every(1,function()end)end}"#)
				.unwrap()
				.model(true, &Json::Null)
				.is_err()
		);

		let mut doc = Document::new();
		let body = doc.body();
		let late = Instance::mount(
			r#"return {mount=function(ui)ui.el("t","","p");ui.text("t","ready");ui.after(5,function(u)u.text("t","late")end)end,event=function()while true do end end}"#,
			&mut doc,
			body,
			Json::Null,
		)
		.unwrap();
		let on_time = Instance::mount(
			r#"return {mount=function(ui)ui.el("t","","p");ui.after(5,function(u)u.text("t","fired")end)end}"#,
			&mut doc,
			body,
			Json::Null,
		)
		.unwrap();
		assert!(
			late
				.event(&mut doc, &UiEvent::named("t", "click", ""))
				.is_err()
		);
		doc.update(10.0);
		doc.run_callbacks();
		assert!(!doc.text_content(late.root()).contains("late"), "a fault retires its timers");
		assert_eq!(doc.text_content(on_time.root()), "fired");
	}

	#[test]
	fn modules_load_once_by_name_and_a_cycle_faults_only_its_instance() {
		let source = Source {
			entry:        r#"return {mount=function(ui,deep)
				local u = require("util"); assert(require("util") == u and u.n == 1)
				ui.el("t","","p"); ui.text("t", tern.i18n.t("ui.hello", {name = "Ada"}))
				if deep then require("a") end
			end}"#
				.into(),
			modules:      [
				("util", "return {n = 1}"),
				("a", "return require('b')"),
				("b", "return require('a')"),
			]
			.map(|(k, v)| (k.to_owned(), v.to_owned()))
			.into(),
			messages:     [(
				"en".to_owned(),
				[("ui.hello".to_owned(), "Hello, {name}".to_owned())].into(),
			)]
			.into(),
			publications: &[],
			builtin:      false,
		};
		let mut doc = Document::new();
		let body = doc.body();
		let cyclic = Instance::mount(&source, &mut doc, body, Json::Bool(true)).unwrap();
		let fine = Instance::mount(&source, &mut doc, body, Json::Bool(false)).unwrap();
		assert!(!cyclic.enabled());
		assert!(
			doc.text_content(cyclic.root())
				.contains("UI module cycle: a -> b -> a")
		);
		assert!(fine.enabled());
		assert_eq!(doc.text_content(fine.root()), "Hello, Ada");
		let huge = Source {
			entry: "return {mount=function()end}".into(),
			modules: [("m".into(), "x".repeat(super::super::SOURCE_LIMIT))].into(),
			..Source::default()
		};
		assert!(Script::new(huge).is_err());
	}

	#[test]
	fn scripted_menus_and_confirmations_answer_once_with_typed_results() {
		let source = r#"return {
	mount = function(ui) ui.el("row", "", "button"); ui.text("row", "file"); ui.bind("row", "contextmenu") end,
	event = function(ui, ev)
		if ev.ev == "contextmenu" then
			ui.menu("row", {
				{id = "open", label = "Open", keys = "cmd+o"}, "-",
				{id = "trash", label = "Move to Trash", destructive = true},
				{id = "gone", label = "Gone", disabled = true},
			}, {x = ev.clientX, y = ev.clientY})
		elseif ev.ev == "menu" then
			ui.send("row", "menu", ev.value)
			if ev.value == "trash" then
				ui.confirm("row", {
					title = "Move to Trash?",
					message = "The file will be removed from this folder.",
					confirm = "Move",
					destructive = true,
					default = "cancel",
				})
			end
		elseif ev.ev == "confirm" then ui.send("row", "confirm", ev.value) end
	end,
}"#;
		let mut doc = Document::new();
		doc.set_viewport(800.0, 600.0, 1.0);
		let body = doc.body();
		let a = Instance::mount(source, &mut doc, body, Json::Null).unwrap();
		let heard = Rc::new(RefCell::new(Vec::new()));
		let sink = heard.clone();
		a.set_service_sink(Rc::new(move |ev: &UiEvent| {
			sink.borrow_mut().push((ev.name.clone(), ev.value.clone()));
		}));
		let row = a.state.borrow().tree.node("row").unwrap();
		let focused = |doc: &Document| doc.text_content(doc.focused().unwrap());
		doc.focus(row);
		press(&mut doc, row, PointerButton::Secondary, mods(false, false));
		assert!(focused(&doc).starts_with("Open"), "the first enabled row takes focus");
		key(&mut doc, Key::Down);
		assert_eq!(focused(&doc), "Move to Trash", "the separator is skipped");
		key(&mut doc, Key::Down);
		assert!(focused(&doc).starts_with("Open"), "the disabled row is skipped, wrapping");
		key(&mut doc, Key::Up);
		key(&mut doc, Key::Enter);
		assert_eq!(&*heard.borrow(), &[("menu".into(), "trash".into())]);
		assert_eq!(focused(&doc), "Cancel", "a destructive confirmation defaults to Cancel");
		let subtitles = doc.query_all(".mdl-alert .mdl-sub:not([hidden])").unwrap();
		let [subtitle] = subtitles.as_slice() else {
			panic!("expected one visible confirmation message");
		};
		assert_eq!(doc.text_content(*subtitle), "The file will be removed from this folder.");
		key(&mut doc, Key::Escape);
		assert_eq!(heard.borrow().last().unwrap(), &("confirm".into(), "cancel".into()));
		assert_eq!(doc.focused(), Some(row), "focus returns to the anchor");
		press(&mut doc, row, PointerButton::Secondary, mods(false, false));
		key(&mut doc, Key::Escape);
		assert_eq!(heard.borrow().last().unwrap(), &("menu".into(), String::new()));
		assert_eq!(heard.borrow().len(), 3, "each popup answers exactly once");
		assert!(
			doc.children(a.root())
				.iter()
				.all(|&n| !doc.has_class(n, "pop"))
		);
	}

	#[test]
	fn text_updates_pass_a_generated_after_box() {
		// A value with its unit as `::after` content (the task manager's
		// `29` + `%`): its later samples rewrite the text, not children.
		let mut doc = Document::new();
		doc.add_sheet("test", ".pct::after{content:'%'}");
		let body = doc.body();
		let a = Instance::mount(
			r#"return {mount=function(ui,d)ui.el("v","","span");ui.classes("v","pct");ui.text("v",d)end,
				update=function(ui,d)ui.text("v",d)end}"#,
			&mut doc,
			body,
			Json::from("29"),
		)
		.unwrap();
		frame(&mut doc, 0.0);
		a.update(&mut doc, Json::from("31")).unwrap();
		assert!(a.enabled(), "{}", doc.text_content(a.root()));
		let v = a.state.borrow().tree.node("v").unwrap();
		assert_eq!(doc.text_content(v), "31");
	}

	#[test]
	fn kit_skeleton_sizes_bars_with_a_custom_property_not_inline_css() {
		let mut doc = Document::new();
		let body = doc.body();
		let a = Instance::mount(
			r#"local v=tern.kit.view() return {mount=function(ui)v.render(ui,"",nil,function(r)tern.kit.skeleton(r,"s","Loading",3)end)end}"#,
			&mut doc,
			body,
			Json::Null,
		)
		.unwrap();
		assert!(a.enabled());
		let bar = a.state.borrow().tree.node("s/body/2/bar").unwrap();
		assert!(doc.attr(bar, "style").is_none());
		let styled = Instance::mount(
			r#"return {mount=function(ui)ui.el("x","","i");ui.attr("x","style","width:1px")end}"#,
			&mut doc,
			body,
			Json::Null,
		)
		.unwrap();
		assert!(!styled.enabled(), "inline style stays a resource fault");
	}

	/// One host frame at `now` ms: the timers due, then layout and its
	/// effects (post-layout callbacks and size observers), as a window's
	/// driver runs them.
	fn frame(doc: &mut Document, now: f64) {
		doc.begin_layout_batch();
		doc.update(now);
		doc.run_callbacks();
		doc.finish_layout(|_| {});
	}

	fn hear(sink: impl FnOnce(crate::replica::ServiceSink)) -> Rc<RefCell<Vec<UiEvent>>> {
		let heard = Rc::new(RefCell::new(Vec::new()));
		let to = heard.clone();
		sink(Rc::new(move |ev: &UiEvent| to.borrow_mut().push(ev.clone())));
		heard
	}

	fn names(heard: &Rc<RefCell<Vec<UiEvent>>>) -> Vec<(String, String)> {
		heard
			.borrow()
			.iter()
			.map(|e| (e.name.clone(), e.value.clone()))
			.collect()
	}

	fn pair(name: &str, value: &str) -> (String, String) {
		(name.into(), value.into())
	}

	#[test]
	fn pointer_moves_coalesce_per_frame_land_before_release_and_die_with_a_cancel() {
		let mut doc = Document::new();
		doc.set_viewport(800.0, 600.0, 1.0);
		doc.add_sheet("test", ".scrub{display:block;width:200px;height:40px}");
		let body = doc.body();
		let a = Instance::mount(
			r#"return {mount=function(ui)ui.el("s","","div");ui.classes("s","scrub")
				ui.bind("s","pointermove");ui.bind("s","pointerup");ui.bind("s","pointercancel")end}"#,
			&mut doc,
			body,
			Json::Null,
		)
		.unwrap();
		let heard = hear(|sink| a.set_service_sink(sink));
		let s = a.state.borrow().tree.node("s").unwrap();
		frame(&mut doc, 0.0);
		let r = doc.rect(s).raw();
		let (x, y) = (r.x + 10.0, r.y + 20.0);
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		doc.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		for step in 1..=3 {
			doc.handle_input(InputEvent::PointerMove { x: x + step as f32 * 10.0, y, pointer, mods });
		}
		assert!(heard.borrow().is_empty(), "moves wait for the frame");
		doc.handle_input(InputEvent::PointerUp { x: x + 30.0, y, button, pointer, mods });
		{
			let h = heard.borrow();
			let order: Vec<&str> = h.iter().map(|e| e.name.as_str()).collect();
			assert_eq!(
				order,
				["pointermove", "pointerup"],
				"a scrubber hears where it ended before the release"
			);
			let p = h[0].pointer.expect("typed pointer");
			assert_eq!(
				(h[0].x, p.coalesced, p.id, p.device),
				(40, 3, 1, crate::replica::Device::Mouse)
			);
		}
		heard.borrow_mut().clear();
		// Hovering, moves arrive once a frame with the latest position.
		doc.handle_input(InputEvent::PointerMove { x: x + 50.0, y, pointer, mods });
		doc.handle_input(InputEvent::PointerMove { x: x + 60.0, y, pointer, mods });
		assert!(heard.borrow().is_empty());
		frame(&mut doc, 20.0);
		assert_eq!(heard.borrow().iter().map(|e| e.x).collect::<Vec<_>>(), [70]);
		heard.borrow_mut().clear();
		// A cancelled drag never reports the moves it held.
		doc.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		doc.handle_input(InputEvent::PointerMove { x: x + 5.0, y, pointer, mods });
		doc.handle_input(InputEvent::PointerCancel { id: pointer.id });
		frame(&mut doc, 40.0);
		assert_eq!(names(&heard), [pair("pointercancel", "")]);
		heard.borrow_mut().clear();
		// A pane hidden before the frame runs nothing for the move it held.
		doc.handle_input(InputEvent::PointerMove { x: x + 7.0, y, pointer, mods });
		doc.set_attr(a.root(), "hidden", true);
		frame(&mut doc, 60.0);
		assert!(heard.borrow().is_empty());
	}

	#[test]
	fn canvas_routes_hover_wheel_and_clicks_through_clips_and_transforms() {
		use crate::replica::draw::{Draw, DrawList, Ink};
		let mut doc = Document::new();
		doc.set_viewport(800.0, 600.0, 1.0);
		// An author `display` outranks the UA `[hidden]` rule, as on the web.
		doc.add_sheet("test", ".cv{display:block;width:300px;height:200px}.cv[hidden]{display:none}");
		let body = doc.body();
		let mut tree = Tree::mount(&mut doc, body);
		let heard = hear(|sink| tree.set_service_sink(sink));
		let rect = |r: [i32; 4], hit: &str| Draw::Rect {
			rect:   r,
			radius: 0,
			fill:   Some(Ink::parse("--accent").unwrap()),
			stroke: None,
			hit:    hit.into(),
		};
		// A 40 px knob moved to (100, 50), its right half clipped away.
		let list = DrawList {
			items: vec![rect([0, 0, 30_000, 20_000], "bg"), Draw::Transform {
				matrix: [10_000, 0, 0, 10_000, 10_000, 5_000],
				items:  vec![Draw::Clip {
					rect:   [0, 0, 2_000, 4_000],
					radius: 0,
					items:  vec![rect([0, 0, 4_000, 4_000], "knob")],
				}],
			}],
		};
		tree
			.patch(&mut doc, &[
				UiOp::El("c".into(), String::new(), "div".into()),
				UiOp::Classes("c".into(), "cv".into()),
				UiOp::Canvas("c".into(), list),
				UiOp::Bind("c".into(), "wheel".into()),
				UiOp::Bind("c".into(), "pointercancel".into()),
			])
			.unwrap();
		let c = tree.node("c").unwrap();
		frame(&mut doc, 0.0);
		let r = doc.rect(c).raw();
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		let to = |doc: &mut Document, x: f32, y: f32| {
			doc.handle_input(InputEvent::PointerMove { x: r.x + x, y: r.y + y, pointer, mods });
		};
		to(&mut doc, 110.0, 60.0);
		frame(&mut doc, 20.0);
		assert_eq!(names(&heard), [pair("hover", "knob")]);
		assert!(doc.attr(c, "data-hit").is_some(), "the region shows for CSS cursors");
		heard.borrow_mut().clear();
		// Where the clip cut the knob away, the background answers.
		to(&mut doc, 130.0, 60.0);
		to(&mut doc, 131.0, 60.0);
		frame(&mut doc, 40.0);
		assert_eq!(names(&heard), [pair("hover", "bg")], "one hover per change, not per move");
		heard.borrow_mut().clear();
		to(&mut doc, 110.0, 60.0);
		doc.handle_input(InputEvent::Wheel {
			x: r.x + 110.0,
			y: r.y + 60.0,
			dx: 0.0,
			dy: 12.0,
			precise: true,
			phase: stencil_ui::ScrollPhase::None,
			momentum: stencil_ui::ScrollPhase::None,
			mods,
		});
		assert_eq!(
			names(&heard),
			[pair("hover", "knob"), pair("wheel", "knob")],
			"the hover lands before the wheel"
		);
		heard.borrow_mut().clear();
		for (x, hit) in [(110.0, "knob"), (130.0, "bg")] {
			let (x, y) = (r.x + x, r.y + 60.0);
			doc.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
			doc.handle_input(InputEvent::PointerUp { x, y, button, pointer, mods });
			assert!(names(&heard).contains(&pair("hit", hit)), "a click at {x} hits {hit}");
			heard.borrow_mut().clear();
		}
		to(&mut doc, 500.0, 500.0);
		frame(&mut doc, 80.0);
		assert_eq!(names(&heard), [pair("hover", "")]);
		assert!(doc.attr(c, "data-hit").is_none());
		heard.borrow_mut().clear();
		// A cancel retracts moves, not where the pointer is: the held hover
		// still lands, before the cancel.
		to(&mut doc, 110.0, 60.0);
		let (x, y) = (r.x + 110.0, r.y + 60.0);
		doc.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		doc.handle_input(InputEvent::PointerCancel { id: pointer.id });
		frame(&mut doc, 100.0);
		assert_eq!(names(&heard), [pair("hover", "knob"), pair("pointercancel", "")]);
		heard.borrow_mut().clear();
		// A hover dropped while hidden never counts as heard: back over the
		// region the script last heard, nothing repeats; leaving it reports.
		to(&mut doc, 130.0, 60.0);
		doc.set_attr(c, "hidden", true);
		frame(&mut doc, 120.0);
		doc.remove_attr(c, "hidden");
		frame(&mut doc, 140.0);
		to(&mut doc, 110.0, 60.0);
		frame(&mut doc, 160.0);
		assert!(heard.borrow().is_empty(), "the script already has knob: {:?}", names(&heard));
		to(&mut doc, 130.0, 60.0);
		frame(&mut doc, 180.0);
		assert_eq!(names(&heard), [pair("hover", "bg")]);
	}

	#[test]
	fn frame_scroll_reports_the_latest_offset_before_the_burst_ends() {
		let mut doc = Document::new();
		doc.set_viewport(400.0, 300.0, 1.0);
		doc.add_sheet(
			"test",
			".box{display:block;height:100px;overflow:auto}
			 .page{display:block;height:800px;position:relative}
			 .row{position:absolute;top:var(--top,0px);height:20px}",
		);
		let body = doc.body();
		let a = Instance::mount(
			r#"local calls = {live=0, default=0}
			return {mount=function(ui)
				for _,k in {"live","default"} do
					ui.el(k,"","div");ui.classes(k,"box")
					ui.el(k.."p",k,"div");ui.classes(k.."p","page")
					ui.el(k.."r",k.."p","div");ui.classes(k.."r","row")
					ui.bind(k,"scroll")
				end
				ui.bind("live","scroll","frame")
			end, event=function(ui,ev)
				assert(ev.ev=="scroll" and ev.clientHeight==100 and ev.scrollHeight==800)
				local k=ev.key
				calls[k]+=1
				ui.attr(k.."r","--top",ev.scrollTop.."px")
				ui.text(k.."r",calls[k]..":"..(1+ev.scrollTop//20))
			end}"#,
			&mut doc,
			body,
			Json::Null,
		)
		.unwrap();
		frame(&mut doc, 0.0);
		let node = |key: &str| a.state.borrow().tree.node(key).unwrap();
		let wheel = |doc: &mut Document, dy| {
			for key in ["live", "default"] {
				let r = doc.rect(node(key)).raw();
				doc.handle_input(InputEvent::Wheel {
					x: r.x + 10.0,
					y: r.y + 10.0,
					dx: 0.0,
					dy,
					precise: true,
					phase: stencil_ui::ScrollPhase::None,
					momentum: stencil_ui::ScrollPhase::None,
					mods: Modifiers::default(),
				});
			}
		};
		wheel(&mut doc, 20.0);
		frame(&mut doc, 16.0);
		wheel(&mut doc, 160.0);
		wheel(&mut doc, 160.0);
		frame(&mut doc, 32.0);
		assert_eq!(doc.text_content(node("liver")), "2:18");
		assert_eq!(doc.text_content(node("defaultr")), "1:2");
		assert_eq!(doc.rect(node("liver")).raw().y, doc.rect(node("live")).raw().y);
		frame(&mut doc, 160.0);
		assert_eq!(doc.text_content(node("liver")), "2:18");
		assert_eq!(doc.text_content(node("defaultr")), "2:18");
	}

	#[test]
	fn returning_to_burst_keeps_the_pending_frame_report() {
		let mut doc = Document::new();
		doc.set_viewport(400.0, 300.0, 1.0);
		doc.add_sheet(
			"test",
			".box{display:block;height:100px;overflow:auto}.page{display:block;height:800px}",
		);
		let body = doc.body();
		let a = Instance::mount(
			r#"return {mount=function(ui)
				ui.el("box","","div");ui.classes("box","box")
				ui.el("page","box","div");ui.classes("page","page")
				ui.bind("box","scroll","frame")
			end, update=function(ui) ui.bind("box","scroll") end}"#,
			&mut doc,
			body,
			Json::Null,
		)
		.unwrap();
		let heard = hear(|sink| a.set_service_sink(sink));
		let n = a.state.borrow().tree.node("box").unwrap();
		let offsets = || heard.borrow().iter().map(|ev| ev.dy).collect::<Vec<_>>();
		frame(&mut doc, 0.0);
		doc.scroll_to(n, 0.0, 20.0, stencil_ui::ScrollBehavior::Auto);
		assert!(doc.dispatch_pending());
		assert!(heard.borrow().is_empty());
		a.update(&mut doc, true.into()).unwrap();
		frame(&mut doc, 16.0);
		assert_eq!(offsets(), [20]);
		doc.scroll_to(n, 0.0, 40.0, stencil_ui::ScrollBehavior::Auto);
		frame(&mut doc, 32.0);
		doc.scroll_to(n, 0.0, 60.0, stencil_ui::ScrollBehavior::Auto);
		frame(&mut doc, 48.0);
		assert_eq!(offsets(), [20, 40]);
		frame(&mut doc, 160.0);
		assert_eq!(offsets(), [20, 40, 60]);
	}

	#[test]
	fn only_scroll_accepts_frame_cadence() {
		let script = Script::new(
			r#"return {mount=function(ui,args) ui.bind("box",args.event,args.cadence) end}"#,
		)
		.unwrap();
		for (event, cadence) in [("wheel", "frame"), ("scroll", "unknown")] {
			let args = serde_json::json!({"event": event, "cadence": cadence});
			let error = script.model(true, &args).unwrap_err();
			assert!(error.contains("only scroll supports the 'frame' cadence"), "{error}");
		}
	}

	#[test]
	fn follow_holds_the_end_until_the_user_scrolls_back_and_resumes_there() {
		let mut doc = Document::new();
		doc.set_viewport(400.0, 300.0, 1.0);
		doc.add_sheet(
			"test",
			".log{display:block;height:100px;overflow:auto} .line{display:block;height:20px}",
		);
		let body = doc.body();
		let mut tree = Tree::mount(&mut doc, body);
		let heard = hear(|sink| tree.set_service_sink(sink));
		let el = |k: &str, p: &str| UiOp::El(k.into(), p.into(), "div".into());
		tree
			.patch(&mut doc, &[
				el("log", ""),
				UiOp::Classes("log".into(), "log".into()),
				UiOp::Follow("log".into(), true),
			])
			.unwrap();
		let mut lines = 0;
		let mut grow = |doc: &mut Document, tree: &mut Tree, n: usize| {
			for _ in 0..n {
				lines += 1;
				let k = format!("l{lines}");
				tree
					.patch(doc, &[el(&k, "log"), UiOp::Classes(k.clone(), "line".into())])
					.unwrap();
			}
		};
		let log = tree.node("log").unwrap();
		let mut now = 0.0;
		let mut settle = |doc: &mut Document| {
			for _ in 0..3 {
				now += 20.0;
				doc.rect(log);
				frame(doc, now);
			}
		};
		grow(&mut doc, &mut tree, 20);
		settle(&mut doc);
		let end = |doc: &Document| doc.max_scroll(log).y;
		assert_eq!(end(&doc), 300.0);
		assert_eq!(doc.node(log).scroll.y, 300.0, "growth keeps the end in sight");
		// The user scrolls back: growth leaves their place alone.
		let r = doc.rect(log).raw();
		doc.handle_input(InputEvent::Wheel {
			x:        r.x + 10.0,
			y:        r.y + 10.0,
			dx:       0.0,
			dy:       -100.0,
			precise:  true,
			phase:    stencil_ui::ScrollPhase::None,
			momentum: stencil_ui::ScrollPhase::None,
			mods:     Modifiers::default(),
		});
		settle(&mut doc);
		let back = doc.node(log).scroll.y;
		assert!(back < 300.0);
		grow(&mut doc, &mut tree, 5);
		settle(&mut doc);
		assert_eq!(doc.node(log).scroll.y, back, "scrolled back stays put");
		assert!(names(&heard).contains(&pair("follow", "0")));
		// Back at the end, following resumes.
		heard.borrow_mut().clear();
		let max = end(&doc);
		doc.scroll_to(log, 0.0, max, stencil_ui::ScrollBehavior::Instant);
		settle(&mut doc);
		assert_eq!(names(&heard), [pair("follow", "1")]);
		grow(&mut doc, &mut tree, 5);
		settle(&mut doc);
		assert_eq!(doc.node(log).scroll.y, end(&doc));
		assert_eq!(end(&doc), 500.0);
		// Turned off, growth no longer moves the view.
		tree
			.patch(&mut doc, &[UiOp::Follow("log".into(), false)])
			.unwrap();
		grow(&mut doc, &mut tree, 5);
		settle(&mut doc);
		assert_eq!(doc.node(log).scroll.y, 500.0);
		assert_eq!(end(&doc), 600.0);
	}

	#[test]
	fn scroll_into_view_moves_only_the_instance_scrollers() {
		let mut doc = Document::new();
		doc.set_viewport(400.0, 300.0, 1.0);
		doc.add_sheet(
			"test",
			".box{display:block;height:100px;overflow:auto} .line{display:block;height:50px}",
		);
		let body = doc.body();
		let mut tree = Tree::mount(&mut doc, body);
		let el = |k: &str, p: &str| UiOp::El(k.into(), p.into(), "div".into());
		let mut ops = vec![el("box", ""), UiOp::Classes("box".into(), "box".into())];
		for i in 0..10 {
			ops.push(el(&format!("l{i}"), "box"));
			ops.push(UiOp::Classes(format!("l{i}"), "line".into()));
		}
		tree.patch(&mut doc, &ops).unwrap();
		let boxed = tree.node("box").unwrap();
		frame(&mut doc, 0.0);
		tree
			.patch(&mut doc, &[UiOp::IntoView("l6".into(), "start".into())])
			.unwrap();
		assert_eq!(doc.node(boxed).scroll.y, 300.0);
		assert!(
			tree
				.patch(&mut doc, &[UiOp::IntoView("l6".into(), "middle".into())])
				.is_err()
		);
		// A moment, never replayed.
		let mut scene = super::super::Scene::default();
		scene.patch(&ops).unwrap();
		scene
			.patch(&[UiOp::IntoView("l6".into(), "end".into())])
			.unwrap();
		assert!(
			!scene
				.checkpoint()
				.iter()
				.any(|op| matches!(op, UiOp::IntoView(..)))
		);
	}

	#[test]
	fn labelled_claims_list_only_in_their_live_focus_scope_and_run_there() {
		use crate::replica::ScopedAction;
		let mut doc = Document::new();
		let body = doc.body();
		let a = Instance::mount(
			r#"return {mount=function(ui)
				ui.el("pane","","section");ui.el("row","pane","button");ui.text("row","r")
				ui.el("other","","button");ui.text("other","o")
				ui.shortcut("pane","cmd+k","clear",{label="Clear",category="Log"})
				ui.shortcut("pane","cmd+j","jump",{label="Jump"})
				ui.shortcut("pane","down","next")
				ui.shortcut("row","cmd+j","row-jump")
			end}"#,
			&mut doc,
			body,
			Json::Null,
		)
		.unwrap();
		let heard = hear(|sink| a.set_service_sink(sink));
		let node = |k: &str| a.state.borrow().tree.node(k).unwrap();
		let (pane, row, other) = (node("pane"), node("row"), node("other"));
		let labels = |doc: &Document, at| -> Vec<(String, String)> {
			ScopedAction::in_scope(doc, at)
				.into_iter()
				.map(|s| (s.label, s.category))
				.collect()
		};
		assert_eq!(
			labels(&doc, pane),
			[pair("Clear", "Log"), pair("Jump", "")],
			"unlabelled claims stay off the lists"
		);
		assert_eq!(labels(&doc, row), [pair("Clear", "Log")], "the row's own ⌘J shadows the pane's");
		assert!(labels(&doc, other).is_empty(), "nothing outside the claiming node");
		let clear = ScopedAction::in_scope(&doc, row).remove(0);
		assert!(!clear.run(&mut doc, other), "out of scope it does not run");
		assert!(heard.borrow().is_empty());
		assert!(clear.run(&mut doc, row));
		let ev = heard.borrow()[0].clone();
		assert_eq!(
			(ev.key.as_str(), ev.name.as_str(), ev.value.as_str(), ev.target.as_str()),
			("pane", "shortcut", "clear", "row")
		);
		a.unmount(&mut doc).unwrap();
		assert!(!clear.run(&mut doc, row), "an unmounted owner claims nothing");
		assert!(ScopedAction::in_scope(&doc, body).is_empty());
	}
}
