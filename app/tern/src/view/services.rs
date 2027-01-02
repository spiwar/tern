//! A producer keeps its own queue (and its own rules for combining results).
//! The bus carries readiness, not payloads. A subscriber interested in two
//! producers gets one delivery even if both finish in the same daemon read.

use std::{
	rc::Rc,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
};

use stencil_hash::HashMap;
use stencil_thread::{PriorityMutex, Wake};
use stencil_ui::{Document, NodeId};

use super::{Tern, defer, defer_tracked};
use crate::session::Polled;

/// Independently signalled services of a window and its daemon connections.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Capability {
	Session,
	Git,
	Files,
	FileTree,
	Browse,
	Picker,
	Palette,
	Widgets,
	Procs,
	Notebooks,
	Canvases,
	Profiles,
	Disasm,
	Explorer,
	GitHub,
	Termlinks,
	Screen,
	Sqlite,
	Carly,
	Draft,
	Runs,
	Plugins,
	Caps,
	#[cfg(native)]
	Find,
	#[cfg(native)]
	Hosts,
	Open,
	#[cfg(native)]
	Picture,
	#[cfg(native)]
	Scan,
	#[cfg(native)]
	Upload,
	#[cfg(native)]
	Push,
	#[cfg(native)]
	Predictions,
	#[cfg(native)]
	Icons,
	#[cfg(target_os = "macos")]
	WebExtensions,
	#[cfg(desktop)]
	Background,
	#[cfg(desktop)]
	Account,
	#[cfg(desktop)]
	Update,
	#[cfg(desktop)]
	Managed,
	#[cfg(desktop)]
	Cloud,
	#[cfg(desktop)]
	CloudEnv,
	#[cfg(desktop)]
	Pair,
	#[cfg(desktop)]
	SessionLink,
	#[cfg(desktop)]
	Recordings,
	#[cfg(desktop)]
	Workplane,
	#[cfg(desktop)]
	Prefs,
	#[cfg(wasm)]
	Fonts,
	#[cfg(wasm)]
	Embed,
}

#[derive(Clone)]
struct Subscriber {
	tx:      flume::Sender<()>,
	// Readiness outlives the mailbox if its owner is removed mid-delivery.
	pending: Arc<AtomicBool>,
}

#[derive(Default)]
struct Routes {
	listeners:   HashMap<Capability, Vec<Subscriber>>,
	wake:        Wake,
	unsignalled: bool,
}

/// Shared by the window, the session and its clients. Replacing the window
/// wake does not orphan callbacks already handed to workers. The UI thread
/// and every producer take the lock, so a waiter lends the holder its
/// priority.
#[derive(Clone, Default)]
pub(crate) struct CapabilityBus(Arc<PriorityMutex<Routes>>);

fn enqueue(listeners: &mut Vec<Subscriber>) -> bool {
	let mut sent = false;
	listeners.retain(|listener| match listener.tx.try_send(()) {
		Ok(()) => {
			listener.pending.store(true, Ordering::Release);
			sent = true;
			true
		},
		Err(flume::TrySendError::Full(())) => true,
		Err(flume::TrySendError::Disconnected(())) => false,
	});
	sent
}

impl CapabilityBus {
	/// Routes are installed before a driver attaches. Until the bus can
	/// actually wake one, callers must be able to make progress in a poll.
	#[cfg(native)]
	pub(crate) fn has_driver(&self) -> bool {
		match &self.0.lock().wake {
			Wake::Noop => false,
			Wake::Channel(tx) => !tx.is_disconnected(),
			Wake::Fn(_) | Wake::Later(_) => true,
		}
	}

	pub(crate) fn set_wake(&self, wake: Wake) {
		let mut routes = self.0.lock();
		routes.wake = wake;
		// Readiness may already be queued behind the previous driver.
		routes.unsignalled = routes
			.listeners
			.values()
			.flatten()
			.any(|s| !s.tx.is_empty());
	}

	#[cfg(test)]
	pub(crate) fn listen(&self, services: &[Capability]) -> flume::Receiver<()> {
		self.register(services, Arc::default())
	}

	fn register(&self, services: &[Capability], pending: Arc<AtomicBool>) -> flume::Receiver<()> {
		let (tx, rx) = flume::bounded(1);
		let subscriber = Subscriber { tx, pending };
		let mut routes = self.0.lock();
		let mut catch_up = false;
		for &service in services {
			if let Some(listeners) = routes.listeners.get_mut(&service) {
				// An empty route was published before anyone could listen. A
				// replacement can also mount during a batch, before or after
				// the previous owner was removed. Prime only the new mailbox.
				catch_up |= listeners.is_empty();
				listeners.retain(|s| {
					catch_up |= !s.tx.is_empty() || s.pending.load(Ordering::Acquire);
					!s.tx.is_disconnected()
				});
				listeners.push(subscriber.clone());
			} else {
				routes.listeners.insert(service, vec![subscriber.clone()]);
			}
		}
		if catch_up {
			subscriber.pending.store(true, Ordering::Release);
			let _ = subscriber.tx.try_send(());
			let wake = routes.wake.clone();
			drop(routes);
			wake.wake();
		}
		rx
	}

	/// Queue without signalling, for a batch of replies on one connection.
	pub(crate) fn notify(&self, service: Capability) {
		let mut routes = self.0.lock();
		let sent = enqueue(routes.listeners.entry(service).or_default());
		routes.unsignalled |= sent;
	}

	/// Connections can be replaced while their consumers still have requests
	/// in flight. Everyone must observe the transition, including cold views.
	pub(crate) fn notify_all(&self) {
		let mut routes = self.0.lock();
		let mut sent = false;
		for listeners in routes.listeners.values_mut() {
			sent |= enqueue(listeners);
		}
		routes.unsignalled |= sent;
	}

	pub(crate) fn signal(&self) {
		let wake = {
			let mut routes = self.0.lock();
			if !std::mem::take(&mut routes.unsignalled) {
				return;
			}
			routes.wake.clone()
		};
		// No bus lock across user code: even a synchronous wake can publish.
		wake.wake();
	}

	/// The harness's control channel has its own receiver, outside the UI.
	pub(crate) fn wake_window(&self) {
		let wake = self.0.lock().wake.clone();
		wake.wake();
	}

	pub(crate) fn publish(&self, service: Capability) {
		self.notify(service);
		self.signal();
	}

	pub(crate) fn resync(&self) {
		self.notify_all();
		self.signal();
	}

	pub(crate) fn waker(&self, service: Capability) -> Wake {
		let bus = self.clone();
		Wake::new(move || bus.publish(service))
	}
}

/// Whether a subscriber renders what it changes itself.
#[derive(Clone, Copy)]
enum Renders {
	/// Unknown: the drain that delivers presents every view again
	/// ([`defer`]).
	Fallback,
	/// It renders (or marks screens stale) exactly when it must
	/// ([`defer_tracked`]).
	Itself,
}

/// The receiver is gone as soon as the node is unmounted. A preceding
/// delivery can also unmount it *after* a batch has entered the effect queue.
fn receive(
	doc: &mut Document,
	owner: NodeId,
	rx: flume::Receiver<()>,
	pending: Arc<AtomicBool>,
	renders: Renders,
	f: impl Fn(&mut Tern) + 'static,
) -> Wake {
	let delivery = Rc::new((std::cell::Cell::new(false), pending, f));
	doc.receive(owner, rx, move |doc, ()| {
		if delivery.0.replace(true) {
			return;
		}
		let delivery = Rc::clone(&delivery);
		let task = move |app: &mut Tern| {
			// Re-arm before calling the subscriber. A worker finishing inside
			// the callback still owns a fresh edge on the next turn.
			delivery.0.set(false);
			if app.ui.contains(owner) {
				delivery.1.store(false, Ordering::Release);
				(delivery.2)(app);
			}
		};
		match renders {
			Renders::Fallback => defer(doc, task),
			Renders::Itself => defer_tracked(doc, task),
		}
	})
}

fn register(
	doc: &mut Document,
	owner: NodeId,
	services: &[Capability],
	renders: Renders,
	f: impl Fn(&mut Tern) + 'static,
) {
	let bus = doc
		.state::<CapabilityBus>(doc.root())
		.expect("window services installed");
	let pending = Arc::default();
	let rx = bus.register(services, Arc::clone(&pending));
	receive(doc, owner, rx, pending, renders, f);
}

/// Also available during block mounting, when only the document is borrowed.
/// The views a delivery may change are unknown, so the drain that runs `f`
/// presents every view again afterwards (once, however many deliveries it
/// ran).
pub(crate) fn subscribe(
	doc: &mut Document,
	owner: NodeId,
	services: &[Capability],
	f: impl Fn(&mut Tern) + 'static,
) {
	register(doc, owner, services, Renders::Fallback, f);
}

/// [`subscribe`] for a consumer that renders, or marks the screens stale,
/// exactly when what it changed needs it: a stream of output or frames must
/// not cost a full presentation per delivery. A consumer whose news needs
/// every view presented asks with [`Tern::render_heard`], which the
/// deliveries of one drain share.
pub(crate) fn subscribe_tracked(
	doc: &mut Document,
	owner: NodeId,
	services: &[Capability],
	f: impl Fn(&mut Tern) + 'static,
) {
	register(doc, owner, services, Renders::Itself, f);
}

impl Tern {
	pub(crate) fn subscribe(
		&mut self,
		owner: NodeId,
		services: &[Capability],
		f: impl Fn(&mut Self) + 'static,
	) {
		subscribe(&mut self.ui, owner, services, f);
	}

	/// [`subscribe_tracked`] on the window's document.
	pub(crate) fn subscribe_tracked(
		&mut self,
		owner: NodeId,
		services: &[Capability],
		f: impl Fn(&mut Self) + 'static,
	) {
		subscribe_tracked(&mut self.ui, owner, services, f);
	}

	pub(crate) fn service_wake(&self, service: Capability) -> Wake {
		self.wakes.bus.waker(service)
	}

	/// Dedicated workers without a shared service need only one subscriber.
	#[cfg(native)]
	pub(crate) fn worker_wake(&mut self, owner: NodeId, f: impl Fn(&mut Self) + 'static) -> Wake {
		let (tx, rx) = flume::bounded(1);
		let wake = receive(&mut self.ui, owner, rx, Arc::default(), Renders::Fallback, f);
		Wake::new(move || {
			if tx.try_send(()).is_ok() {
				wake.wake();
			}
		})
	}

	/// A hidden window still processes results, but does not draw a frame.
	pub(super) fn deliver_services(&mut self) {
		self.stage.reclaim_terms(&mut self.session);
		self.wakes.bus.0.lock().unsignalled = false;
		self.ui.drain_work();
		self.drain_deferred();
	}

	/// More output than the parse budget, or a synchronized update expired.
	pub(super) fn resume_session(&mut self) {
		self.wakes.bus.notify(Capability::Session);
		self.deliver_services();
	}
}

/// Before plugin and block construction; no shell is started here.
///
/// A bus waker needs no driver: what it publishes waits in the mailboxes
/// until one attaches ([`CapabilityBus::set_wake`]). Producers get theirs
/// here, before the first render mounts restored blocks whose workers clone
/// the wake they hold at spawn: a no-op wake would park their results until
/// something else published the same service.
pub(super) fn install(app: &mut Tern) {
	let bus = app.wakes.bus.clone();
	app.ui.set_state(app.ui.root(), bus.clone());
	app.files.set_wake(bus.waker(Capability::Files));
	super::board::set_wake(app, bus.waker(Capability::Files));
	// A process view restored by the first render leases the sampler then.
	super::procs::set_wake(app, bus.waker(Capability::Procs));
	#[cfg(native)]
	app.sqlite.set_wake(bus.waker(Capability::Sqlite));
	app.notebooks.set_wake(bus.waker(Capability::Notebooks));
	app.runs.set_wake(bus.waker(Capability::Runs));
	app.canvases.set_wake(bus.waker(Capability::Canvases));
	app.profiles.set_wake(bus.waker(Capability::Profiles));
	crate::plugins::set_wake(app, bus.waker(Capability::Plugins));
	app.session.set_bus(bus);
}

/// Connecting pre-existing clients can report their backlog before a single
/// receiver exists. Replay once, after the first render mounted the panes.
/// A driver arriving later will wake for these already occupied mailboxes.
pub(super) fn ready(app: &Tern) {
	app.wakes.bus.resync();
}

/// Shared providers precede views consuming the same batch of results.
pub(super) fn mount(app: &mut Tern) {
	let stage = app.stage.root();
	super::block::subscribe(app, stage);
	#[cfg(desktop)]
	app.subscribe_tracked(stage, &[Capability::Background], super::background::video_ready);
	#[cfg(wasm)]
	{
		app.subscribe(app.ui.root(), &[Capability::Fonts], crate::web::fonts::land);
		app.subscribe(stage, &[Capability::Embed], crate::web::embed::poll);
	}
	app.subscribe_tracked(stage, &[Capability::Git], |app| {
		if app.session.poll_git() {
			app.render_heard();
		}
	});
}

/// A session may rebuild a block, so apply its state and dependent effects
/// after all view deliveries, including blocks mounted after these listeners.
pub(crate) fn after_views(
	app: &mut Tern,
	owner: NodeId,
	services: &[Capability],
	f: fn(&mut Tern),
) {
	app.subscribe_tracked(owner, services, move |app| {
		defer_tracked(&mut app.ui, move |app| {
			if app.ui.contains(owner) {
				f(app);
			}
		});
	});
}

/// Window-lifetime services. Feature-specific consumers subscribe at mount.
pub(super) fn session(app: &mut Tern) {
	use Capability::{Caps, Carly, Files, Git, Plugins, Runs, Session};
	let stage = app.stage.root();
	let window = app.ui.root();
	#[cfg(native)]
	{
		app.subscribe(stage, &[Capability::Upload], super::upload::poll);
		#[cfg(desktop)]
		app.subscribe(stage, &[Capability::Upload], super::transfer::poll);
		// Every output delivery reaches it. It only settles awaitables; their
		// continuations run, and render, in `plugin_events`.
		app.subscribe_tracked(
			window,
			&[Plugins, Carly, Session, Files, Git, Caps],
			crate::plugins::pending::poll,
		);
		let wake = app.worker_wake(window, crate::syntaxes::poll);
		app.syntaxes.listen(wake);
	}
	app.subscribe_tracked(stage, &[Runs], |app| {
		if super::runs::poll(app) {
			app.wakes.screens_stale = true;
		}
	});
	after_views(app, stage, &[Session], session_news);
	#[cfg(native)]
	{
		crate::caps::window::install(app);
		after_views(
			app,
			window,
			&[Caps, Session, Files, Git, Plugins],
			crate::plugins::cx::cap::publish,
		);
	}
	// Tool waits depend on PTY, browser, file and process results as well as
	// agent news.
	let carly = super::carly::root(app);
	after_views(
		app,
		carly,
		&[
			Carly,
			Session,
			Files,
			Git,
			Plugins,
			Caps,
			Runs,
			Capability::Procs,
			#[cfg(native)]
			Capability::Predictions,
			#[cfg(native)]
			Capability::Upload,
		],
		super::carly::poll_shared,
	);
	after_views(app, stage, &[Session, Git, Files], super::surface_media::poll);
	after_views(app, stage, &[Session, Files], super::surface_read::poll);
	#[cfg(desktop)]
	after_views(app, stage, &[Session, Files, Git], super::surface_commit::poll);
	#[cfg(native)]
	after_views(app, stage, &[Session, Files], super::file::served::poll);
	after_views(app, window, &[Session], super::plugins::effects);
	#[cfg(desktop)]
	{
		let prefs = super::prefs::root(app);
		after_views(app, prefs, &[Capability::Prefs], super::prefs::poll);
	}
	after_views(app, window, &[Session], window_requests);
	after_views(app, stage, &[Session], super::automation::run);
	// A provider can settle a VM awaitable without changing session state.
	after_views(
		app,
		window,
		&[Session, Plugins, Carly, Caps, Files, Git, Capability::Procs, Capability::Canvases],
		plugin_events,
	);
}

#[cfg(native)]
pub(super) fn find_results(app: &mut Tern) {
	if super::find::poll(app) {
		app.wakes.screens_stale = true;
	}
}

fn session_news(app: &mut Tern) {
	app.session.set_window_shown(!app.ui.occluded());
	let polled = app.session.poll();
	if polled != Polled::Nothing {
		super::workplane::heard(app);
	}
	// Reconnected hosts must reach their block sessions before rendering.
	super::reconnect::poll(app);
	if super::record::poll(app) || polled == Polled::State {
		app.render_heard();
	} else if polled == Polled::Screens {
		app.wakes.screens_stale = true;
	} else {
		// A password prompt transition alone need not cause either render.
		super::secure::sync(app);
	}
	app.wake_for_sync();
}

fn window_requests(app: &mut Tern) {
	match app.session.out.take_window_reload() {
		Some(plugin) if !plugin.is_empty() => crate::plugins::reload_one(app, &plugin),
		Some(_) => crate::plugins::reload(app),
		None => {},
	}
	let auto_updates = app.session.out.take_auto_updates();
	#[cfg(desktop)]
	{
		super::hosts::update::reconcile(app);
		for host in auto_updates {
			super::hosts::update::auto(app, host);
		}
	}
	#[cfg(not(desktop))]
	let _ = auto_updates;
	#[cfg(desktop)]
	if app.session.out.take_relaunch() {
		super::update::relaunch(app);
	}
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	{
		if app.session.out.take_quit() {
			app.quit = true;
		}
		for what in app.session.out.take_shows() {
			super::windows::tray_asked(app, what);
		}
	}
}

pub(super) fn plugin_events(app: &mut Tern) {
	if let Some(due) = crate::plugins::poll(app) {
		app.wake_for_plugins(due);
	}
}

#[cfg(test)]
mod tests {
	use std::cell::RefCell;

	use stencil_ui::Tag;

	use super::*;
	use crate::{session::Session, settings::Settings};

	#[test]
	fn queued_before_mount_reaches_the_first_listener_and_late_driver() {
		let bus = CapabilityBus::default();
		bus.publish(Capability::Files);
		let files = bus.listen(&[Capability::Files]);
		let other = bus.listen(&[Capability::Git]);
		let (wake, driver) = flume::unbounded();
		bus.set_wake(Wake::Channel(wake));
		bus.signal();
		driver
			.try_recv()
			.expect("the driver must not sleep over the initial result");
		files.try_recv().expect("the reply predates the first view");
		assert!(files.is_empty() && other.is_empty());
	}

	#[test]
	fn combined_service_batch_preserves_a_reentrant_wake() {
		let bus = CapabilityBus::default();
		let files = bus.listen(&[Capability::Files, Capability::Git]);
		let git = bus.listen(&[Capability::Git]);
		let (wake, driver) = flume::unbounded();
		bus.set_wake(Wake::Channel(wake));
		bus.notify(Capability::Git);
		bus.notify(Capability::Files);
		assert!(driver.is_empty());
		bus.signal();
		driver.try_recv().unwrap();
		files.try_recv().unwrap();
		assert!(files.is_empty() && driver.is_empty());

		// First consumer drained, second still awaiting its first delivery.
		bus.publish(Capability::Git);
		driver.try_recv().unwrap();
		files.try_recv().unwrap();
		git.try_recv().unwrap();
		assert!(files.is_empty() && git.is_empty() && driver.is_empty());
	}

	#[test]
	fn removed_owner_cannot_consume_a_replacements_result() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let stage = app.stage.root();
		let owner = app.ui.create(Tag::Div);
		app.ui.append(stage, owner);
		let calls = Rc::new(RefCell::new(Vec::new()));
		let old = Rc::clone(&calls);
		app.subscribe(owner, &[Capability::Screen], move |_| old.borrow_mut().push("old"));
		let wake = app.service_wake(Capability::Screen);
		wake.wake();
		// Cancellation after receipt, before deferred effects run.
		app.ui.drain_work();
		app.ui.remove(owner);
		let replacement = app.ui.create(Tag::Div);
		app.ui.append(stage, replacement);
		let new = Rc::clone(&calls);
		app.subscribe(replacement, &[Capability::Screen], move |_| new.borrow_mut().push("new"));
		app.deliver_services();
		assert_eq!(&*calls.borrow(), &["new"]);

		wake.wake();
		app.deliver_services();
		assert_eq!(&*calls.borrow(), &["new", "new"]);
	}
}
