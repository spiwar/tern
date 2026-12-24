//! Shared language servers for the host's open documents. Disabling LSP keeps
//! rope snapshots for reattachment but never resolves or launches a program.

use std::{
	borrow::Cow,
	ffi::{OsStr, OsString},
	path::{Path, PathBuf},
	sync::{Arc, Weak},
	time::{Duration, Instant},
};

use flume::{Receiver, Sender};
use parking_lot::Mutex;
use stencil_hash::HashMap;
use stencil_textbuf::{ChangeSet, Rope};
use stencil_thread::Qos;

use crate::{
	LspError,
	client::{LspClient, ServerEvent},
	registry::{language_id_for_text, resolve_server, server_group},
	types::{Diagnostic, LspConfig, ServerCapabilities, ServerStatus},
	uri::uri_to_path,
};

const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ServerKey {
	group:             String,
	workspace:         PathBuf,
	/// One language's arguments/options cannot configure another's process.
	override_language: Option<&'static str>,
}

struct TrackedDoc {
	editor:   bool,
	queries:  u32,
	language: &'static str,
	version:  i32,
	text:     Rope,
	server:   Option<ServerKey>,
}

enum State {
	/// Dropping this slot cancels a stale or disabled initialize request.
	Starting {
		_alive: Sender<()>,
		/// All waiters wake when this state (and its only sender) is dropped.
		ready:  Receiver<()>,
	},
	Running(Arc<LspClient>),
	Failed(String),
}

struct Slot {
	instance:   u64,
	name:       String,
	state:      State,
	restarts:   Vec<Instant>,
	idle_since: Option<Instant>,
}

/// The server actually serving an individual document (including its root).
#[derive(Clone, Debug)]
pub struct DocumentStatus {
	/// Registry name or configured language override.
	pub server:       String,
	/// This document's language, not the language that started the server.
	pub language:     String,
	/// Workspace passed to `initialize`.
	pub workspace:    PathBuf,
	/// Current lifecycle state.
	pub status:       ServerStatus,
	/// Capabilities after initialization.
	pub capabilities: Option<ServerCapabilities>,
}

/// Document-scoped events forwarded by the host to attached windows.
#[derive(Clone, Debug)]
pub enum ManagerEvent {
	/// Published diagnostics (an empty vector clears the file).
	Diagnostics {
		/// File path.
		path:        PathBuf,
		/// Current diagnostics.
		diagnostics: Vec<Diagnostic>,
	},
	/// This document's server changed state.
	Status {
		/// File path.
		path: PathBuf,
		/// Server, root and capabilities for this document.
		info: DocumentStatus,
	},
}

struct Inner {
	config:        LspConfig,
	docs:          HashMap<PathBuf, TrackedDoc>,
	servers:       HashMap<ServerKey, Slot>,
	idle_wake:     Option<Sender<()>>,
	next_instance: u64,
	diagnostics:   HashMap<PathBuf, Vec<Diagnostic>>,
	/// Last startup error per server group, so reopening files does not repeat
	/// the warning.
	start_errors:  HashMap<String, String>,
}

impl Inner {
	fn wake_idle(&self) {
		if let Some(wake) = &self.idle_wake {
			let _ = wake.try_send(());
		}
	}

	/// Only running slots with no attached documents have an idle timestamp.
	/// Returns the start of the oldest remaining idle period.
	fn expire_idle(&mut self, ttl: Duration) -> Option<Instant> {
		let now = Instant::now();
		let mut oldest = None;
		for (_, slot) in self.servers.extract_if(|_, slot| {
			let Some(since) = slot.idle_since else {
				return false;
			};
			if now.duration_since(since) >= ttl {
				return true;
			}
			oldest = Some(since.min(oldest.unwrap_or(since)));
			false
		}) {
			if let State::Running(client) = slot.state {
				close(client);
			}
		}
		oldest
	}

	fn client_for(&self, path: &Path) -> Option<&Arc<LspClient>> {
		let key = self.docs.get(path)?.server.as_ref()?;
		match &self.servers.get(key)?.state {
			State::Running(client) => Some(client),
			_ => None,
		}
	}

	fn status_for(&self, path: &Path) -> Option<DocumentStatus> {
		let doc = self.docs.get(path)?;
		let key = doc.server.as_ref()?;
		let slot = self.servers.get(key)?;
		let (status, capabilities) = match &slot.state {
			State::Starting { .. } => (ServerStatus::Starting, None),
			State::Running(client) => (ServerStatus::Ready, Some(client.capabilities())),
			State::Failed(msg) => (ServerStatus::Error(msg.clone()), None),
		};
		Some(DocumentStatus {
			server: slot.name.clone(),
			language: doc.language.to_owned(),
			workspace: key.workspace.clone(),
			status,
			capabilities,
		})
	}
}

/// The host environment for executable discovery and for the process itself.
pub enum HostEnvironment {
	/// Inherit the daemon environment with this search path.
	Inherit(OsString),
	/// A full login environment captured by the host, without daemon-only
	/// variables.
	Login(Cow<'static, [(String, String)]>),
}

impl Default for HostEnvironment {
	fn default() -> Self {
		Self::Inherit(std::env::var_os("PATH").unwrap_or_default())
	}
}

impl HostEnvironment {
	fn path(&self) -> &OsStr {
		match self {
			Self::Inherit(path) => path,
			Self::Login(vars) => vars
				.iter()
				.rev()
				.find(|(k, _)| k == "PATH" || (cfg!(windows) && k.eq_ignore_ascii_case("PATH")))
				.map_or(OsStr::new(""), |(_, path)| OsStr::new(path)),
		}
	}

	/// The host's variable `name`.
	fn var(&self, name: &str) -> Option<OsString> {
		match self {
			Self::Inherit(_) => std::env::var_os(name),
			Self::Login(vars) => vars
				.iter()
				.rev()
				.find(|(k, _)| k == name || (cfg!(windows) && k.eq_ignore_ascii_case(name)))
				.map(|(_, v)| OsString::from(v)),
		}
	}

	fn vars(&self) -> Option<&[(String, String)]> {
		match self {
			Self::Inherit(_) => None,
			Self::Login(vars) => Some(vars.as_ref()),
		}
	}
}

/// Manages server processes, workspace routing and open document snapshots.
pub struct LspManager {
	inner:    Mutex<Inner>,
	out_tx:   Sender<ManagerEvent>,
	out_rx:   Receiver<ManagerEvent>,
	host_env: fn(&str) -> HostEnvironment,
}

/// Keeps a document attached for a query without taking editor ownership.
pub struct TransientLease {
	mgr:  Arc<LspManager>,
	path: PathBuf,
}

impl Drop for TransientLease {
	fn drop(&mut self) {
		let mut inner = self.mgr.inner.lock();
		let doc = inner.docs.get_mut(&self.path).expect("leased document");
		doc.queries -= 1;
		if doc.queries == 0 && !doc.editor {
			self.mgr.forget(&mut inner, &self.path);
		}
	}
}

fn close(client: Arc<LspClient>) {
	let _ = stencil_thread::Builder::new("lsp-close", Qos::Utility).spawn(move || {
		client.shutdown();
	});
}

impl LspManager {
	/// Creates a manager that resolves programs on this process's PATH.
	#[must_use]
	pub fn new(config: LspConfig) -> Arc<Self> {
		Self::with_host_env(config, |_| HostEnvironment::default())
	}

	/// Supplies the host's login environment, evaluated only on a startup
	/// worker.
	#[must_use]
	pub fn with_host_env(config: LspConfig, host_env: fn(&str) -> HostEnvironment) -> Arc<Self> {
		let (out_tx, out_rx) = flume::unbounded();
		Arc::new(Self {
			inner: Mutex::new(Inner {
				config,
				docs: HashMap::default(),
				servers: HashMap::default(),
				idle_wake: None,
				next_instance: 1,
				diagnostics: HashMap::default(),
				start_errors: HashMap::default(),
			}),
			out_tx,
			out_rx,
			host_env,
		})
	}

	/// Outward diagnostics and status changes.
	#[must_use]
	pub const fn events(&self) -> &Receiver<ManagerEvent> {
		&self.out_rx
	}

	/// Current configuration.
	#[must_use]
	pub fn config(&self) -> LspConfig {
		self.inner.lock().config.clone()
	}

	/// Whether the host may launch servers.
	#[must_use]
	pub fn is_enabled(&self) -> bool {
		self.inner.lock().config.enabled
	}

	/// Applies host configuration and rebinds open files when launch settings
	/// change.
	pub fn set_config(self: &Arc<Self>, config: LspConfig) {
		let mut inner = self.inner.lock();
		if inner.config == config {
			return;
		}
		let rebind = inner.config.enabled != config.enabled || inner.config.servers != config.servers;
		let idle_changed = inner.config.idle_timeout_secs != config.idle_timeout_secs;
		inner.config = config;
		if !inner.config.diagnostics {
			for (path, _) in inner.diagnostics.drain() {
				let _ = self
					.out_tx
					.send(ManagerEvent::Diagnostics { path, diagnostics: Vec::new() });
			}
		}
		if !rebind {
			if idle_changed && inner.idle_wake.is_some() {
				if inner.config.idle_timeout_secs == 0 {
					inner.expire_idle(Duration::ZERO);
				}
				inner.wake_idle();
			}
			return;
		}
		let clients = self.detach(&mut inner, None);
		if inner.config.enabled {
			let paths: Vec<_> = inner.docs.keys().cloned().collect();
			for path in paths {
				self.attach(&mut inner, &path);
			}
		}
		drop(inner);
		if !clients.is_empty() {
			let _ = stencil_thread::Builder::new("lsp-shutdown", Qos::Utility).spawn(move || {
				for client in clients {
					client.shutdown();
				}
			});
		}
	}

	/// Tracks an open buffer, binding it to a process if enabled.
	pub fn did_open(self: &Arc<Self>, path: PathBuf, version: i32, text: Rope) {
		let mut inner = self.inner.lock();
		if let Some(doc) = inner.docs.get_mut(&path) {
			if doc.editor {
				return;
			}
			doc.editor = true;
			doc.version = version;
			doc.text = text;
			let key = doc.server.take();
			if let Some(Slot { state: State::Running(client), .. }) =
				key.as_ref().and_then(|k| inner.servers.get(k))
			{
				let _ = client.did_close(&path);
			}
		} else {
			let Some(language) = language_id_for_text(&path, &text) else {
				return;
			};
			inner.docs.insert(path.clone(), TrackedDoc {
				language,
				version,
				text,
				server: None,
				editor: true,
				queries: 0,
			});
		}
		if inner.config.enabled {
			self.attach(&mut inner, &path);
		}
	}

	/// Keeps the latest snapshot during startup. Once ready, the change is
	/// queued under the same lock as `didOpen`, never ahead of it.
	pub fn did_change(
		&self,
		path: &Path,
		version: i32,
		before: &Rope,
		changes: &ChangeSet,
		after: Rope,
	) {
		let mut inner = self.inner.lock();
		let Inner { docs, servers, .. } = &mut *inner;
		let Some(doc) = docs.get_mut(path) else {
			return;
		};
		doc.version = version;
		doc.text = after;
		if let Some(Slot { state: State::Running(client), .. }) =
			doc.server.as_ref().and_then(|k| servers.get(k))
		{
			let _ = client.did_change(path, version, before, changes, &doc.text);
		}
	}

	/// Sends a save notification to the file's server if running.
	pub fn did_save(&self, path: &Path, text: Option<&Rope>) {
		if let Some(client) = self.inner.lock().client_for(path) {
			let _ = client.did_save(path, text);
		}
	}

	/// Releases the editor's snapshot when the last query has also finished.
	pub fn did_close(self: &Arc<Self>, path: &Path) {
		let mut inner = self.inner.lock();
		if let Some(doc) = inner.docs.get_mut(path)
			&& doc.queries > 0
		{
			doc.editor = false;
			self.clear_diagnostics(&mut inner.diagnostics, path);
			return;
		}
		self.forget(&mut inner, path);
	}

	fn forget(self: &Arc<Self>, inner: &mut Inner, path: &Path) {
		if let Some(client) = inner.client_for(path) {
			let _ = client.did_close(path);
		}
		let key = inner.docs.remove(path).and_then(|doc| doc.server);
		self.clear_diagnostics(&mut inner.diagnostics, path);
		if let Some(key) = key
			&& !inner
				.docs
				.values()
				.any(|doc| doc.server.as_ref() == Some(&key))
		{
			self.retire(inner, &key);
		}
	}

	fn retire(self: &Arc<Self>, inner: &mut Inner, key: &ServerKey) {
		if inner.config.idle_timeout_secs != 0
			&& let Some(slot) = inner.servers.get_mut(key)
			&& matches!(slot.state, State::Running(_))
		{
			slot.idle_since = Some(Instant::now());
			if inner.idle_wake.is_some() {
				inner.wake_idle();
				return;
			}
			let owner = Arc::downgrade(self);
			let (wake, rx) = flume::bounded(1);
			// macOS may defer background timers well beyond the idle timeout.
			match stencil_thread::Builder::new("lsp-idle", Qos::Utility)
				.spawn(move || Self::idle_timer(&owner, &rx))
			{
				Ok(_) => {
					inner.idle_wake = Some(wake);
					return;
				},
				Err(err) => tracing::warn!(%err, "Could not start LSP idle timer"),
			}
		}
		if let Some(Slot { state: State::Running(client), .. }) = inner.servers.remove(key) {
			close(client);
		}
	}

	fn idle_timer(owner: &Weak<Self>, wake: &Receiver<()>) {
		loop {
			let deadline = {
				let Some(mgr) = owner.upgrade() else { return };
				let mut inner = mgr.inner.lock();
				let ttl = Duration::from_secs(inner.config.idle_timeout_secs);
				let Some(oldest) = inner.expire_idle(ttl) else {
					inner.idle_wake = None;
					return;
				};
				oldest.checked_add(ttl)
			};
			if let Some(deadline) = deadline {
				if matches!(wake.recv_deadline(deadline), Err(flume::RecvTimeoutError::Disconnected)) {
					return;
				}
			} else if wake.recv().is_err() {
				return;
			}
		}
	}

	/// Attaches a document until the returned lease drops. An open editor's text
	/// wins.
	pub fn transient_open(
		self: &Arc<Self>,
		path: PathBuf,
		text: Rope,
	) -> Result<TransientLease, LspError> {
		let mut inner = self.inner.lock();
		if !inner.config.enabled {
			return Err(LspError::Disabled);
		}
		let missing = || LspError::NoServer(path.display().to_string());
		if let Some(doc) = inner.docs.get_mut(&path) {
			if doc.server.is_none() {
				return Err(missing());
			}
			doc.queries += 1;
		} else {
			let language = language_id_for_text(&path, &text).ok_or_else(missing)?;
			inner.docs.insert(path.clone(), TrackedDoc {
				language,
				version: 0,
				text,
				server: None,
				editor: false,
				queries: 1,
			});
			self.attach(&mut inner, &path);
			if inner.docs[&path].server.is_none() {
				inner.docs.remove(&path);
				return Err(missing());
			}
		}
		Ok(TransientLease { mgr: Arc::clone(self), path })
	}

	/// Waits for initialization, then queues a request under the same lock as
	/// document sync. The callback must only enqueue; wait for the reply after
	/// this returns.
	pub fn wait_client<T>(
		&self,
		path: &Path,
		deadline: Instant,
		stop: &Receiver<()>,
		enqueue: impl FnOnce(&Arc<LspClient>, &Rope) -> T,
	) -> Result<T, LspError> {
		let missing = || LspError::NoServer(path.display().to_string());
		loop {
			let ready = {
				let inner = self.inner.lock();
				if stop.is_disconnected() {
					return Err(LspError::Canceled);
				}
				if !inner.config.enabled {
					return Err(LspError::Disabled);
				}
				let doc = inner.docs.get(path).ok_or_else(missing)?;
				let slot = doc
					.server
					.as_ref()
					.and_then(|k| inner.servers.get(k))
					.ok_or_else(missing)?;
				match &slot.state {
					State::Running(client) => return Ok(enqueue(client, &doc.text)),
					State::Failed(detail) => {
						return Err(LspError::Initialize {
							server: slot.name.clone(),
							detail: detail.clone(),
						});
					},
					State::Starting { ready, .. } => ready.clone(),
				}
			};
			flume::Selector::new()
				.recv(&ready, |_| Ok(()))
				.recv(stop, |_| Err(LspError::Canceled))
				.wait_deadline(deadline)
				.map_err(|_| LspError::Timeout)??;
		}
	}

	/// Snapshots the text currently tracked for a document.
	#[must_use]
	pub fn doc_text(&self, path: &Path) -> Option<Rope> {
		self
			.inner
			.lock()
			.docs
			.get(path)
			.map(|doc| doc.text.snapshot())
	}

	/// Returns a ready client only after this document's `didOpen` is queued.
	#[must_use]
	pub fn client_for(&self, path: &Path) -> Option<Arc<LspClient>> {
		self.inner.lock().client_for(path).cloned()
	}

	/// Returns one consistent snapshot, including an installation or startup
	/// error.
	#[must_use]
	pub fn status_for(&self, path: &Path) -> Option<DocumentStatus> {
		self.inner.lock().status_for(path)
	}

	/// Returns the cached diagnostics for `path`.
	#[must_use]
	pub fn diagnostics_for(&self, path: &Path) -> Vec<Diagnostic> {
		self
			.inner
			.lock()
			.diagnostics
			.get(path)
			.cloned()
			.unwrap_or_default()
	}

	/// Retries executable discovery and initialization for the server of `path`,
	/// or for all tracked files when explicitly requested with `None`. Returns
	/// false when disabled or when no matching server exists.
	pub fn restart(self: &Arc<Self>, path: Option<&Path>) -> bool {
		let mut inner = self.inner.lock();
		if !inner.config.enabled || inner.servers.is_empty() {
			return false;
		}
		let key = match path {
			Some(path) => {
				let Some(key) = inner.docs.get(path).and_then(|doc| doc.server.clone()) else {
					return false;
				};
				Some(key)
			},
			None => None,
		};
		let paths: Vec<_> = inner
			.docs
			.iter()
			.filter(|(_, doc)| key.is_none() || doc.server == key)
			.map(|(path, _)| path.clone())
			.collect();
		let clients = self.detach(&mut inner, key.as_ref());
		for path in paths {
			self.attach(&mut inner, &path);
		}
		drop(inner);
		for client in clients {
			client.shutdown();
		}
		true
	}

	/// Stops active processes and invalidates any initialization still in
	/// flight.
	pub fn shutdown_all(&self) {
		let mut inner = self.inner.lock();
		inner.config.enabled = false;
		let clients = self.detach(&mut inner, None);
		drop(inner);
		for client in clients {
			client.shutdown();
		}
	}

	fn clear_diagnostics(&self, diagnostics: &mut HashMap<PathBuf, Vec<Diagnostic>>, path: &Path) {
		if diagnostics.remove(path).is_some() {
			let _ = self.out_tx.send(ManagerEvent::Diagnostics {
				path:        path.to_owned(),
				diagnostics: Vec::new(),
			});
		}
	}

	fn detach(&self, inner: &mut Inner, target: Option<&ServerKey>) -> Vec<Arc<LspClient>> {
		for (path, doc) in &mut inner.docs {
			let Some(key) = &doc.server else { continue };
			if target.is_some_and(|target| target != key) {
				continue;
			}
			let _ = self.out_tx.send(ManagerEvent::Status {
				path: path.clone(),
				info: DocumentStatus {
					server:       inner.servers[key].name.clone(),
					workspace:    key.workspace.clone(),
					language:     doc.language.to_owned(),
					status:       ServerStatus::Stopped,
					capabilities: None,
				},
			});
			doc.server = None;
			self.clear_diagnostics(&mut inner.diagnostics, path);
		}
		let mut clients = Vec::new();
		inner.servers.retain(|key, slot| {
			if target.is_some_and(|target| target != key) {
				return true;
			}
			if let State::Running(client) = &slot.state {
				clients.push(Arc::clone(client));
			}
			false
		});
		inner.wake_idle();
		clients
	}

	fn publish(&self, inner: &Inner, path: &Path) {
		if let Some(info) = inner.status_for(path) {
			let _ = self
				.out_tx
				.send(ManagerEvent::Status { path: path.to_owned(), info });
		}
	}

	fn publish_group(&self, inner: &Inner, key: &ServerKey) {
		for (path, doc) in &inner.docs {
			if doc.server.as_ref() == Some(key) {
				self.publish(inner, path);
			}
		}
	}

	fn attach(self: &Arc<Self>, inner: &mut Inner, path: &Path) {
		let doc = inner.docs.get_mut(path).expect("tracked document");
		let Some((group, workspace)) = server_group(path, doc.language, &inner.config) else {
			return;
		};
		let override_language = inner
			.config
			.servers
			.get(doc.language)
			.filter(|o| o.args.is_some() || o.initialization_options.is_some())
			.map(|_| doc.language);
		let key = ServerKey { group, workspace, override_language };
		doc.server = Some(key.clone());
		let language = doc.language;
		if let Some(slot) = inner.servers.get_mut(&key) {
			if let State::Running(client) = &slot.state {
				let _ = client.did_open(path, language, doc.version, &doc.text);
			}
			if slot.idle_since.take().is_some() {
				inner.wake_idle();
			}
			self.publish(inner, path);
		} else {
			self.start(inner, key, language, Vec::new());
		}
	}

	fn start(
		self: &Arc<Self>,
		inner: &mut Inner,
		key: ServerKey,
		lang: &'static str,
		restarts: Vec<Instant>,
	) {
		let instance = inner.next_instance;
		inner.next_instance += 1;
		let (alive, stop) = flume::bounded(0);
		inner.servers.insert(key.clone(), Slot {
			instance,
			name: key.group.clone(),
			state: State::Starting { _alive: alive, ready: stop.clone() },
			restarts,
			idle_since: None,
		});
		self.publish_group(inner, &key);
		let owner = Arc::downgrade(self);
		let config = inner.config.clone();
		let host_env = self.host_env;
		let worker_key = key.clone();
		let started = stencil_thread::Builder::new(format!("lsp-{}", key.group), Qos::Utility).spawn(
			move || {
				if stop.is_disconnected() {
					return;
				}
				let (tx, rx) = flume::unbounded();
				let env = host_env(&worker_key.group);
				let zed = crate::registry::zed_languages(|name| env.var(name));
				let launch =
					match resolve_server(lang, &worker_key.workspace, &config, env.path(), &zed) {
						Ok(spec) => {
							let result = LspClient::start(&spec, env.vars(), tx, &stop)
								.map_err(|err| err.to_string());
							(spec.name, result)
						},
						Err(err) => (worker_key.group.clone(), Err(err)),
					};
				Self::serve(&owner, &worker_key, instance, lang, launch, &rx);
			},
		);
		if let Err(err) = started {
			inner.servers.get_mut(&key).expect("new slot").state = State::Failed(err.to_string());
			self.publish_group(inner, &key);
		}
	}

	/// Each instance has its own channel: EOF during initialize is a startup
	/// failure, not a second concurrent restart; a superseded instance cannot
	/// publish diagnostics, mark its replacement ready or restart it.
	fn serve(
		owner: &Weak<Self>,
		key: &ServerKey,
		instance: u64,
		lang: &'static str,
		(name, launch): (String, Result<Arc<LspClient>, String>),
		rx: &Receiver<ServerEvent>,
	) {
		{
			let Some(mgr) = owner.upgrade() else { return };
			let mut inner = mgr.inner.lock();
			if !inner
				.servers
				.get(key)
				.is_some_and(|slot| slot.instance == instance)
			{
				return;
			}
			inner.servers.get_mut(key).expect("current instance").name = name;
			match launch {
				Ok(client) => {
					inner.start_errors.remove(&key.group);
					for (path, doc) in &inner.docs {
						if doc.server.as_ref() == Some(key) {
							let _ = client.did_open(path, doc.language, doc.version, &doc.text);
						}
					}
					let slot = inner.servers.get_mut(key).expect("current instance");
					slot.state = State::Running(client);
				},
				Err(msg) => {
					if inner.start_errors.get(&key.group) == Some(&msg) {
						tracing::debug!(server = %key.group, error = %msg, "LSP server failed to start again");
					} else {
						tracing::warn!(server = %key.group, error = %msg, "LSP server failed to start");
						inner.start_errors.insert(key.group.clone(), msg.clone());
					}
					inner.servers.get_mut(key).expect("current instance").state = State::Failed(msg);
					mgr.publish_group(&inner, key);
					return;
				},
			}
			mgr.publish_group(&inner, key);
		}
		while let Ok(ev) = rx.recv() {
			let Some(mgr) = owner.upgrade() else { return };
			let mut inner = mgr.inner.lock();
			if !inner
				.servers
				.get(key)
				.is_some_and(|slot| slot.instance == instance)
			{
				return;
			}
			match ev {
				ServerEvent::Diagnostics(params) => {
					if !inner.config.diagnostics {
						continue;
					}
					let Ok(path) = uri_to_path(&params.uri) else {
						continue;
					};
					let Some(doc) = inner.docs.get(&path) else {
						continue;
					};
					if !doc.editor
						|| doc.server.as_ref() != Some(key)
						|| params.version.is_some_and(|v| v != doc.version)
					{
						continue;
					}
					if params.diagnostics.is_empty() {
						inner.diagnostics.remove(&path);
					} else {
						inner
							.diagnostics
							.insert(path.clone(), params.diagnostics.clone());
					}
					let _ = mgr
						.out_tx
						.send(ManagerEvent::Diagnostics { path, diagnostics: params.diagnostics });
				},
				ServerEvent::Exited(reason) => {
					let mut old = inner.servers.remove(key).expect("current instance");
					let now = Instant::now();
					old.restarts
						.retain(|t| now.duration_since(*t) < RESTART_WINDOW);
					let Inner { docs, diagnostics, .. } = &mut *inner;
					let mut used = false;
					for (path, doc) in docs.iter() {
						if doc.server.as_ref() == Some(key) {
							used = true;
							mgr.clear_diagnostics(diagnostics, path);
						}
					}
					let client = old.state;
					if old.idle_since.is_some() {
						inner.wake_idle();
					} else if old.restarts.len() < MAX_RESTARTS && used {
						old.restarts.push(now);
						mgr.start(&mut inner, key.clone(), lang, old.restarts);
					} else {
						old.state =
							State::Failed(format!("Language server crashed repeatedly: {reason}"));
						inner.servers.insert(key.clone(), old);
						mgr.publish_group(&inner, key);
					}
					drop(inner);
					if let State::Running(client) = client {
						client.shutdown();
					}
					return;
				},
			}
		}
	}
}

impl Drop for LspManager {
	fn drop(&mut self) {
		self.shutdown_all();
	}
}
