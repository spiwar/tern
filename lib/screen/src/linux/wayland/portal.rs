//! The desktop portal over the D-Bus session bus: creating, selecting and
//! starting a `RemoteDesktop` (or `ScreenCast`-only) session, its signals, and
//! the calls input and the clipboard make.
//!
//! Portal methods that may ask the person at the host answer later: the
//! call returns a request object and its `org.freedesktop.portal.Request`
//! `Response` signal carries the outcome (0 granted, 1 declined, 2 ended
//! otherwise). The signal thread subscribes to everything the portal emits
//! before the first call, so no answer is missed, and routes answers to the
//! caller, the session's `Closed` to the sink and clipboard signals to the
//! chores thread. It never calls the portal itself: only that thread reads
//! signals off the connection, so a call it waited on could never be
//! answered while the signals queue up.

use std::{
	collections::HashMap,
	fs,
	future::{Future, poll_fn},
	io::Write,
	num::NonZeroUsize,
	os::fd::OwnedFd,
	path::{Path, PathBuf},
	pin::Pin,
	sync::{
		Arc,
		atomic::{AtomicU32, Ordering},
	},
	thread::JoinHandle,
	time::{Duration, Instant},
};

use futures_core::Stream as _;
use parking_lot::Mutex;
use stencil_thread::Qos;
use zbus::{
	Connection, DynamicType, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant,
	Variant,
	connection::Builder,
	export::serde::Serialize,
	message::{Flags, Type as MessageType},
};

use super::{
	DEVICE_KEYBOARD, DEVICE_POINTER, Status, Target,
	chores::Chore,
	options,
	restore::{RESTORES, Slot},
};
use crate::{Failure, FailureKind, proto::SessionEnv};

/// The longest the host's sharing dialog may stay unanswered.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(180);
/// The longest a portal call may take to return (not its dialog's answer,
/// which comes later as a signal).
const METHOD_TIMEOUT: Duration = Duration::from_secs(25);
/// The longest [`offers_virtual`] waits: listing displays cannot wait as long
/// as sharing one.
const LIST_TIMEOUT: Duration = Duration::from_secs(3);

/// The portal's bus name.
const DESTINATION: &str = "org.freedesktop.portal.Desktop";
/// The portal's object.
const PATH: &str = "/org/freedesktop/portal/desktop";
/// Screen capture streams.
const SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";
/// Input into the desktop (and capture with it).
const REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
/// The clipboard of a `RemoteDesktop` session.
const CLIPBOARD: &str = "org.freedesktop.portal.Clipboard";
/// Request objects (their `Response` signal).
const REQUEST: &str = "org.freedesktop.portal.Request";
/// Session objects (`Close`, the `Closed` signal).
const SESSION: &str = "org.freedesktop.portal.Session";
/// Object properties.
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// `ScreenCast` source types: a monitor.
const SOURCE_MONITOR: u32 = 1;
/// `ScreenCast` source types: a virtual monitor made for the session.
const SOURCE_VIRTUAL: u32 = 4;
/// `ScreenCast` cursor modes: drawn into the frames.
const CURSOR_EMBEDDED: u32 = 2;
/// `ScreenCast` cursor modes: sent as stream metadata.
const CURSOR_METADATA: u32 = 4;
/// Persist modes: until the person revokes it.
const PERSIST_UNTIL_REVOKED: u32 = 2;

/// A [`Response`] code no portal sends: the session closed instead.
const SESSION_CLOSED: u32 = u32::MAX;

/// A portal answer's results (`a{sv}`).
pub type Results = HashMap<String, OwnedVariant>;

/// One request's answer, as its `Response` signal carried it.
struct Response {
	/// The request object.
	path:    OwnedObjectPath,
	/// 0 granted, 1 declined, 2 ended otherwise.
	code:    u32,
	/// What was granted.
	results: Results,
}

/// What the host's portal offers, and so how a session goes.
#[derive(Clone, Copy, Debug)]
pub struct Plan {
	/// What it shares.
	target:        Target,
	/// The `ScreenCast` interface's version.
	screen_cast:   u32,
	/// The `RemoteDesktop` interface's version, if the portal has it.
	remote:        Option<u32>,
	/// The portal has the `Clipboard` interface (with `RemoteDesktop`).
	pub clipboard: bool,
	/// The `ScreenCast` cursor mode to ask for.
	cursor_mode:   u32,
}

impl Plan {
	/// Whether sessions take input (`RemoteDesktop`).
	pub const fn remote(&self) -> bool {
		self.remote.is_some()
	}

	/// Whether the pointer comes as stream metadata, not in the frames.
	pub const fn cursor_metadata(&self) -> bool {
		self.screen_cast >= 2 && self.cursor_mode == CURSOR_METADATA
	}
}

/// A started session.
pub struct Session {
	/// Its handle.
	pub path:      OwnedObjectPath,
	/// The stream shared.
	pub stream:    Stream,
	/// The `RemoteDesktop` devices granted; `None` for a `ScreenCast`-only
	/// session (no input at all).
	pub devices:   Option<u32>,
	/// The portal shares the host's clipboard with it.
	pub clipboard: bool,
}

/// A stream a started session shares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stream {
	/// Its `PipeWire` node.
	pub node: u32,
	/// Its size in the compositor's logical coordinates (what input speaks).
	pub size: Option<(u32, u32)>,
	/// Its `ScreenCast` source type, from portals that say.
	source:   Option<u32>,
}

/// What `Start` granted.
#[derive(Debug, Default, PartialEq, Eq)]
struct Started {
	/// The streams shared.
	streams:       Vec<Stream>,
	/// The devices granted (`RemoteDesktop`).
	devices:       u32,
	/// The clipboard is shared.
	clipboard:     bool,
	/// Restores this choice next time without a dialog.
	restore_token: Option<String>,
}

/// A connection to the portal and its signal thread.
pub struct Portal {
	/// The session bus.
	conn:      Connection,
	/// The connection's unique name as request paths spell it.
	sender:    String,
	/// Answers to requests, from the signal thread.
	responses: flume::Receiver<Response>,
	/// The session, once created (the signal thread watches for its end).
	session:   Arc<Mutex<Option<OwnedObjectPath>>>,
	/// Where the session's end goes.
	status:    Arc<Status>,
	/// The signal thread, until [`Portal::shutdown`].
	signals:   Mutex<Option<JoinHandle<()>>>,
	/// Where restore tokens are kept ([`token_dir`]).
	tokens:    Option<PathBuf>,
	/// The restore that must finish before this connection closes.
	restore:   Slot,
}

impl Portal {
	/// Connects to the session bus of the graphical session `env` names and
	/// starts routing the portal's signals: the session's end to `status`,
	/// clipboard signals to `chores`.
	pub fn connect(
		env: &SessionEnv,
		status: Arc<Status>,
		chores: flume::Sender<Chore>,
	) -> Result<Self, Failure> {
		let conn = connect_bus(&session_bus(env), METHOD_TIMEOUT).map_err(|e| {
			Failure::new(
				FailureKind::Unsupported,
				stencil_i18n::tr!("portal.dbus_unreachable", error = stencil_i18n::Arg::display(&e)),
			)
		})?;
		let sender = conn
			.unique_name()
			.map_or_default(|name| name.trim_start_matches(':').replace('.', "_"));
		let messages = MatchRule::builder()
			.msg_type(MessageType::Signal)
			.sender(DESTINATION)
			.path_namespace(PATH)
			.build()
			.and_then(|rule| wait(MessageStream::for_match_rule(rule, &conn, NonZeroUsize::new(1024))))
			.map_err(|e| {
				Failure::new(
					FailureKind::Other,
					stencil_i18n::tr!("portal.watch", error = stencil_i18n::Arg::display(&e)),
				)
			})?;
		let (responses_tx, responses) = flume::unbounded();
		let session = Arc::new(Mutex::new(None));
		let (watched, told) = (session.clone(), status.clone());
		let signals = stencil_thread::Builder::new("stencil-screen-portal", Qos::User)
			.spawn(move || route(messages, &responses_tx, &watched, &told, &chores))
			.map_err(|e| {
				Failure::new(
					FailureKind::Other,
					stencil_i18n::tr!("capture.thread_start", error = stencil_i18n::Arg::display(&e)),
				)
			})?;
		let signals = Mutex::new(Some(signals));
		Ok(Self {
			conn,
			sender,
			responses,
			session,
			status,
			signals,
			tokens: token_dir(),
			restore: Slot::default(),
		})
	}

	/// What the portal offers a session sharing `target`.
	///
	/// # Errors
	///
	/// [`FailureKind::Unsupported`] without the `ScreenCast` interface.
	pub fn plan(&self, target: Target) -> Result<Plan, Failure> {
		let screen_cast = self.version(SCREEN_CAST).ok_or_else(|| {
			Failure::new(FailureKind::Unsupported, stencil_i18n::tr!("portal.no_screencast"))
		})?;
		let remote = self.version(REMOTE_DESKTOP);
		let clipboard = remote.is_some() && self.version(CLIPBOARD).is_some();
		let cursor_modes = if screen_cast >= 2 {
			property_u32(&self.conn, SCREEN_CAST, "AvailableCursorModes").unwrap_or(0)
		} else {
			0
		};
		tracing::debug!(
			?target,
			screen_cast,
			remote_desktop = ?remote,
			clipboard,
			cursor_modes,
			"desktop portal"
		);
		Ok(Plan { target, screen_cast, remote, clipboard, cursor_mode: cursor_mode(cursor_modes) })
	}

	/// Creates a session, selects keyboard, pointer and the plan's target (and
	/// the clipboard) and starts it: the host's dialog shows unless a remembered
	/// choice restores it. When the portal lists `RemoteDesktop` but its
	/// session fails (the frontend offers it while the backend serving the
	/// desktop lacks it: GNOME's under niri; or a `RemoteDesktop`-only
	/// backend's session reaches a `ScreenCast` backend that never made it:
	/// Hyprland's), the session is closed and the screen shared alone through
	/// a `ScreenCast` session, view only.
	pub fn start(&self, plan: &Plan) -> Result<Session, Failure> {
		if let Some(version) = plan.remote {
			match self.share(plan, Some(version)) {
				Err(failure)
					if view_only_instead(&failure) && !self.status.closing.load(Ordering::Acquire) =>
				{
					tracing::warn!(
						error = %failure,
						"the desktop portal's remote desktop session failed; sharing view only"
					);
				},
				shared => return shared,
			}
		}
		self.share(plan, None)
	}

	/// A view-only fallback must not spend or replace a remote-control
	/// grant. Keep the original file for the host's primary interface.
	fn share(&self, plan: &Plan, remote: Option<u32>) -> Result<Session, Failure> {
		let main = if remote.is_some() {
			REMOTE_DESKTOP
		} else {
			SCREEN_CAST
		};
		let persist = remote.map_or(plan.screen_cast >= 4, |version| version >= 2);
		let file = self
			.tokens
			.as_deref()
			.filter(|_| persist)
			.map(|dir| dir.join(token_name(plan.target, remote.is_none() && plan.remote())));
		let (started, (path, stream, clipboard)) =
			with_restore(file.as_deref(), &self.restore, |restore| {
				// The source went: neither spend the grant nor ask the host.
				if self.status.closing.load(Ordering::Acquire) {
					return Err(
						Failure::new(FailureKind::Other, stencil_i18n::tr!("portal.closed")).into(),
					);
				}
				// A rejected selection cannot be repeated on the same session.
				self.abandon();
				let path = self.create_session(main)?;
				let (started, clipboard) = self.select_and_start(plan, remote, &path, restore)?;
				let stream = plan.target.stream(&started)?;
				Ok((started, (path, stream, clipboard)))
			})?;
		Ok(Session {
			path,
			stream,
			devices: remote.map(|_| started.devices),
			clipboard: clipboard && started.clipboard,
		})
	}

	/// Selects the devices, target and clipboard and starts the session.
	fn select_and_start(
		&self,
		plan: &Plan,
		remote: Option<u32>,
		path: &OwnedObjectPath,
		restore: Option<&str>,
	) -> Result<(Started, bool), RequestFailure> {
		let Plan { target, screen_cast, clipboard, cursor_mode, .. } = *plan;
		let main = if remote.is_some() {
			REMOTE_DESKTOP
		} else {
			SCREEN_CAST
		};
		tracing::debug!(remote = remote.is_some(), restoring = restore.is_some(), "portal session");

		if let Some(version) = remote {
			let available = property_u32(&self.conn, REMOTE_DESKTOP, "AvailableDeviceTypes")
				.unwrap_or(DEVICE_KEYBOARD | DEVICE_POINTER);
			let token = new_token();
			let mut options = HashMap::from([
				("handle_token", Variant::from(token.as_str())),
				("types", Variant::from((DEVICE_KEYBOARD | DEVICE_POINTER) & available)),
			]);
			if version >= 2 {
				persist_options(&mut options, restore);
			}
			self.request(REMOTE_DESKTOP, "SelectDevices", &token, &(path, options))?;
		}

		let token = new_token();
		let mut options = HashMap::from([
			("handle_token", Variant::from(token.as_str())),
			("types", Variant::from(target.source_type())),
			("multiple", Variant::from(false)),
		]);
		if screen_cast >= 2 {
			options.insert("cursor_mode", Variant::from(cursor_mode));
		}
		if remote.is_none() && screen_cast >= 4 {
			persist_options(&mut options, restore);
		}
		self
			.request(SCREEN_CAST, "SelectSources", &token, &(path, options))
			.map_err(|error| {
				// For RemoteDesktop this call did not carry the token. A
				// ScreenCast backend rejecting a foreign session needs the
				// view-only fallback, not another remote-control session.
				if remote.is_some() {
					error.failure().into()
				} else {
					error
				}
			})?;

		let clipboard = clipboard
			&& remote.is_some()
			&& self
				.call(PATH, CLIPBOARD, "RequestClipboard", &(path, super::options()))
				.inspect_err(|e| tracing::debug!(error = %e, "no clipboard for the session"))
				.is_ok();

		let token = new_token();
		let options = HashMap::from([("handle_token", Variant::from(token.as_str()))]);
		let results = self.request(main, "Start", &token, &(path, "", options))?;
		Ok((parse_start(&results), clipboard))
	}

	/// Creates a session of `iface` (`RemoteDesktop` or `ScreenCast`) and
	/// watches for its end.
	fn create_session(&self, iface: &str) -> Result<OwnedObjectPath, Failure> {
		let (token, session_token) = (new_token(), new_token());
		let options = HashMap::from([
			("handle_token", Variant::from(token.as_str())),
			("session_handle_token", Variant::from(session_token.as_str())),
		]);
		let created = self
			.request(iface, "CreateSession", &token, &(options,))
			.map_err(RequestFailure::failure)?;
		let path = session_handle(&created)
			.ok_or_else(|| Failure::new(FailureKind::Other, stencil_i18n::tr!("portal.no_session")))?;
		*self.session.lock() = Some(path.clone());
		Ok(path)
	}

	/// Closes the session that failed to start; its end, signaled or still
	/// to come, ends nothing.
	fn abandon(&self) {
		let mut session = self.session.lock();
		let Some(path) = session.take() else {
			return;
		};
		self.status.closed.store(false, Ordering::SeqCst);
		drop(session);
		if let Err(e) = send(&self.conn, path.as_str(), SESSION, "Close", &()) {
			tracing::debug!(error = %e, "cannot close the failed portal session");
		}
	}

	/// Whether `path` is the session's.
	fn current(&self, path: &str) -> bool {
		self
			.session
			.lock()
			.as_ref()
			.is_some_and(|session| session.as_str() == path)
	}

	/// The `PipeWire` remote that streams the session's frames.
	pub fn pipewire_remote(&self, session: &OwnedObjectPath) -> Result<OwnedFd, Failure> {
		let reply = self
			.call(PATH, SCREEN_CAST, "OpenPipeWireRemote", &(session, options()))
			.map_err(|e| {
				Failure::new(
					FailureKind::Other,
					stencil_i18n::tr!("portal.open_stream", error = stencil_i18n::Arg::display(&e)),
				)
			})?;
		let fd: zbus::OwnedFd = reply.body().deserialize().map_err(|e| {
			Failure::new(
				FailureKind::Other,
				stencil_i18n::tr!("portal.open_stream", error = stencil_i18n::Arg::display(&e)),
			)
		})?;
		Ok(fd.into())
	}

	/// Makes a `RemoteDesktop` `Notify*` call ([`notify`]).
	pub fn notify<B>(&self, method: &str, body: &B) -> Result<(), Failure>
	where
		B: Serialize + DynamicType,
	{
		notify(&self.conn, method, body)
	}

	/// Offers text on the host's clipboard (the chores thread hands it over
	/// when an application asks).
	pub fn set_selection(&self, session: &OwnedObjectPath) -> Result<(), Failure> {
		let options = HashMap::from([(
			"mime_types",
			Variant::from(stencil_filetype::clipboard::LINUX_TEXT.to_vec()),
		)]);
		self
			.call(PATH, CLIPBOARD, "SetSelection", &(session, options))
			.map(drop)
			.map_err(|e| {
				Failure::new(
					FailureKind::Other,
					stencil_i18n::tr!("portal.set_clipboard", error = stencil_i18n::Arg::display(&e)),
				)
			})
	}

	/// A clone of the connection, for the chores thread.
	pub fn connection(&self) -> Connection {
		self.conn.clone()
	}

	/// Ends the session (sharing stops, the host's indicator goes), closes
	/// the connection (the portal drops whatever else it still has for it:
	/// a dialog up, a request pending, whose callers then fail) and joins the
	/// signal thread, whose message stream ends with it. Once; later calls do
	/// nothing.
	pub fn shutdown(&self) {
		let Some(signals) = self.signals.lock().take() else {
			return;
		};
		RESTORES.settle(&self.restore);
		let session = self.session.lock().clone();
		if let Some(session) = session
			&& let Err(e) = send(&self.conn, session.as_str(), SESSION, "Close", &())
		{
			tracing::debug!(error = %e, "cannot close the portal session");
		}
		if let Err(e) = wait(self.conn.clone().close()) {
			tracing::debug!(error = %e, "cannot close the session bus connection");
		}
		let _ = signals.join();
	}

	/// Calls `method` and returns the reply.
	fn call<B>(&self, path: &str, iface: &str, method: &str, body: &B) -> zbus::Result<Message>
	where
		B: Serialize + DynamicType,
	{
		call(&self.conn, path, iface, method, body)
	}

	/// Calls a request method and waits for its answer (a dialog's, at most
	/// [`ANSWER_TIMEOUT`]); `token` is the `handle_token` in `body`.
	fn request<B>(
		&self,
		iface: &str,
		method: &str,
		token: &str,
		body: &B,
	) -> Result<Results, RequestFailure>
	where
		B: Serialize + DynamicType,
	{
		let _span = tracing::debug_span!("portal_request", method).entered();
		let expected = format!("{PATH}/request/{}/{token}", self.sender);
		let label = Call { iface, method };
		let handle: OwnedObjectPath = self
			.call(PATH, iface, method, body)
			.and_then(|reply| reply.body().deserialize())
			.map_err(|e| {
				let failure = request_error(&label, &e);
				match e {
					zbus::Error::MethodError(name, ..)
						if matches!(
							name.as_str(),
							"org.freedesktop.portal.Error.InvalidArgument"
								| "org.freedesktop.DBus.Error.InvalidArgs"
						) =>
					{
						RequestFailure::Rejected(failure)
					},
					_ => RequestFailure::Failed(failure),
				}
			})?;
		let deadline = Instant::now() + ANSWER_TIMEOUT;
		loop {
			let left = deadline.saturating_duration_since(Instant::now());
			match self.responses.recv_timeout(left) {
				Ok(response)
					if response.code == SESSION_CLOSED && self.current(response.path.as_str()) =>
				{
					return Err(
						Failure::new(FailureKind::DisplayGone, stencil_i18n::tr!("portal.ended")).into(),
					);
				},
				Ok(response)
					if response.path.as_str() == handle.as_str()
						|| response.path.as_str() == expected =>
				{
					tracing::debug!(code = response.code, "portal answered");
					return response.answer(&label);
				},
				Ok(_) => {},
				Err(flume::RecvTimeoutError::Timeout) => {
					let _ = send(&self.conn, handle.as_str(), REQUEST, "Close", &());
					return Err(
						Failure::new(FailureKind::CapturePermission, stencil_i18n::tr!("portal.timeout"))
							.into(),
					);
				},
				Err(_) => {
					return Err(
						Failure::new(FailureKind::Other, stencil_i18n::tr!("portal.closed")).into(),
					);
				},
			}
		}
	}

	/// The `version` property of `iface`; `None` when the portal lacks it.
	fn version(&self, iface: &str) -> Option<u32> {
		property_u32(&self.conn, iface, "version")
	}
}

impl Drop for Portal {
	fn drop(&mut self) {
		self.shutdown();
	}
}

impl Target {
	/// The `ScreenCast` source type a session asks for.
	const fn source_type(self) -> u32 {
		match self {
			Self::Monitor => SOURCE_MONITOR,
			Self::Virtual => SOURCE_VIRTUAL,
		}
	}

	/// The stream `started` shares of it. A portal may ignore the source type
	/// asked for and share something real: that is no virtual display.
	fn stream(self, started: &Started) -> Result<Stream, Failure> {
		let stream = *started
			.streams
			.first()
			.ok_or_else(|| Failure::new(FailureKind::Other, stencil_i18n::tr!("portal.no_screen")))?;
		if self == Self::Virtual && stream.source.is_some_and(|source| source != SOURCE_VIRTUAL) {
			return Err(Failure::new(
				FailureKind::Unsupported,
				stencil_i18n::tr!("portal.no_virtual_display"),
			));
		}
		Ok(stream)
	}
}

/// Whether the portal of the graphical session `env` names makes virtual
/// displays.
///
/// Not Hyprland's: it lists the source type for regions and workspaces of
/// real monitors, and shares those.
pub fn offers_virtual(env: &SessionEnv) -> bool {
	/// The session bus whose portal last offered them. A portal too slow to
	/// answer again must not take a display being shared off the list.
	static OFFERED: Mutex<Option<String>> = Mutex::new(None);

	let hyprland = env.get("HYPRLAND_INSTANCE_SIGNATURE").is_some()
		|| env
			.get("XDG_CURRENT_DESKTOP")
			.is_some_and(|desktops| desktops.split(':').any(|name| name == "Hyprland"));
	if hyprland {
		return false;
	}
	let address = session_bus(env);
	if OFFERED.lock().as_deref() == Some(address.as_str()) {
		return true;
	}
	let types = connect_bus(&address, LIST_TIMEOUT)
		.inspect_err(|e| tracing::debug!(error = %e, "no session bus to ask for virtual displays"))
		.ok()
		.and_then(|conn| property_u32(&conn, SCREEN_CAST, "AvailableSourceTypes"));
	let offered = types.is_some_and(|types| types & SOURCE_VIRTUAL != 0);
	if offered {
		*OFFERED.lock() = Some(address);
	}
	offered
}

/// Connects to the session bus at `address`, whose calls take at most
/// `timeout`. The connection's tasks and timers run on the shared I/O runtime.
fn connect_bus(address: &str, timeout: Duration) -> zbus::Result<Connection> {
	let _runtime = stencil_os::io(Qos::User).enter();
	wait(Builder::address(address).method_timeout(timeout).build())
}

/// Calls the portal's `method` on `path` over `conn` and returns the reply.
fn call<B>(
	conn: &Connection,
	path: &str,
	iface: &str,
	method: &str,
	body: &B,
) -> zbus::Result<Message>
where
	B: Serialize + DynamicType,
{
	wait(conn.call_method(Some(DESTINATION), path, Some(iface), method, body))
}

/// A `u32` property of the portal's `iface`.
fn property_u32(conn: &Connection, iface: &str, name: &str) -> Option<u32> {
	let reply = call(conn, PATH, PROPERTIES, "Get", &(iface, name)).ok()?;
	let value: OwnedVariant = reply.body().deserialize().ok()?;
	match unwrap(&value) {
		Variant::U32(value) => Some(*value),
		_ => None,
	}
}

/// Calls `RemoteDesktop`'s `method` over `conn`, waiting for the answer:
/// the portal handles each call on a thread of its own, so input sent
/// without waiting can reach the compositor out of order (a key's release
/// before its press).
pub fn notify<B>(conn: &Connection, method: &str, body: &B) -> Result<(), Failure>
where
	B: Serialize + DynamicType,
{
	wait(conn.call_method(Some(DESTINATION), PATH, Some(REMOTE_DESKTOP), method, body))
		.map(drop)
		.map_err(|e| {
			Failure::new(
				FailureKind::Other,
				stencil_i18n::tr!("portal.send_input", error = stencil_i18n::Arg::display(&e)),
			)
		})
}

/// Calls the portal's `method` on `path` without waiting for an answer.
fn send<B>(conn: &Connection, path: &str, iface: &str, method: &str, body: &B) -> zbus::Result<()>
where
	B: Serialize + DynamicType,
{
	let message = Message::method_call(path, method)
		.destination(DESTINATION)
		.interface(iface)
		.with_flags(Flags::NO_REPLY_EXPECTED)
		.build(body)?;
	wait(conn.send(&message))
}

/// Calls the Clipboard portal's `method` over `conn` and returns the reply.
pub fn clipboard_call<B>(conn: &Connection, method: &str, body: &B) -> zbus::Result<Message>
where
	B: Serialize + DynamicType,
{
	wait(conn.call_method(Some(DESTINATION), PATH, Some(CLIPBOARD), method, body))
}

/// Waits on the calling thread for `future`, a call or a wait on the bus.
/// The connection's own work (reading its socket, its timeouts) runs on the
/// I/O runtime it was built on, so this never blocks that runtime's thread.
fn wait<F: Future>(future: F) -> F::Output {
	pollster::block_on(future)
}

/// The next message of `stream`, waiting for it; `None` once the connection
/// closed.
fn next(stream: &mut MessageStream) -> Option<zbus::Result<Message>> {
	wait(poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)))
}

/// The signal thread: routes what the portal emits until the connection
/// closes.
fn route(
	mut messages: MessageStream,
	responses: &flume::Sender<Response>,
	session: &Mutex<Option<OwnedObjectPath>>,
	status: &Status,
	chores: &flume::Sender<Chore>,
) {
	let ours = |path: &str| {
		session
			.lock()
			.as_ref()
			.is_some_and(|session| session.as_str() == path)
	};
	while let Some(message) = next(&mut messages) {
		let Ok(message) = message else { break };
		let header = message.header();
		let (Some(interface), Some(member), Some(path)) =
			(header.interface(), header.member(), header.path())
		else {
			continue;
		};
		let body = message.body();
		match (interface.as_str(), member.as_str()) {
			(REQUEST, "Response") => {
				if let Ok((code, results)) = body.deserialize::<(u32, Results)>() {
					let path = OwnedObjectPath::from(path.to_owned());
					let _ = responses.send(Response { path, code, results });
				}
			},
			(SESSION, "Closed") => {
				// Under the lock: a session [`Portal::abandon`]s ends nothing.
				{
					let current = session.lock();
					if current
						.as_ref()
						.is_none_or(|session| session.as_str() != path.as_str())
					{
						continue;
					}
					status.session_closed();
				}
				// Ends a request still waiting for its answer.
				let path = OwnedObjectPath::from(path.to_owned());
				let _ =
					responses.send(Response { path, code: SESSION_CLOSED, results: Results::new() });
			},
			(CLIPBOARD, "SelectionOwnerChanged") => {
				if let Ok((target, options)) = body.deserialize::<(OwnedObjectPath, Results)>()
					&& ours(target.as_str())
				{
					let types = string_list(options.get("mime_types"));
					let own = matches!(
						options.get("session_is_owner").map(|value| unwrap(value)),
						Some(Variant::Bool(true))
					);
					let _ = chores.send(Chore::Owner { types, own });
				}
			},
			(CLIPBOARD, "SelectionTransfer") => {
				if let Ok((target, mime, serial)) = body.deserialize::<(OwnedObjectPath, String, u32)>()
					&& ours(target.as_str())
				{
					let _ = chores.send(Chore::Transfer { mime, serial });
				}
			},
			_ => {},
		}
	}
	tracing::debug!("portal signals ended");
}

/// The session bus of the graphical session `env` names: its
/// `DBUS_SESSION_BUS_ADDRESS`, else its runtime directory's `bus` socket (an
/// environment from outside the session).
fn session_bus(env: &SessionEnv) -> String {
	env.get("DBUS_SESSION_BUS_ADDRESS").map_or_else(
		|| format!("unix:path={}/bus", crate::linux::runtime_dir(env).display()),
		str::to_owned,
	)
}

/// A fresh `handle_token` / `session_handle_token` (a valid path element,
/// unique to this connection).
fn new_token() -> String {
	static NEXT: AtomicU32 = AtomicU32::new(0);
	format!("stencil_screen_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The cursor mode to ask for among the `available` ones.
const fn cursor_mode(available: u32) -> u32 {
	if available & CURSOR_METADATA != 0 {
		CURSOR_METADATA
	} else {
		CURSOR_EMBEDDED
	}
}

/// Asks the portal to remember the choice, restoring `restore` if any.
fn persist_options<'a>(options: &mut HashMap<&str, Variant<'a>>, restore: Option<&'a str>) {
	options.insert("persist_mode", Variant::from(PERSIST_UNTIL_REVOKED));
	if let Some(restore) = restore {
		options.insert("restore_token", Variant::from(restore));
	}
}

/// A request's outcome from its response code.
fn answer(method: impl std::fmt::Display, code: u32, results: Results) -> Result<Results, Failure> {
	match code {
		0 => Ok(results),
		1 => Err(Failure::new(FailureKind::CapturePermission, stencil_i18n::tr!("portal.declined"))),
		_ => Err(Failure::new(
			FailureKind::Other,
			stencil_i18n::tr!("portal.request_ended", method = stencil_i18n::Arg::display(&method)),
		)),
	}
}

/// A portal method as people read it: `ScreenCast.Start`.
struct Call<'a> {
	/// Its interface (`org.freedesktop.portal.ScreenCast`).
	iface:  &'a str,
	/// Its name.
	method: &'a str,
}

impl std::fmt::Display for Call<'_> {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		let iface = self.iface.rsplit('.').next().unwrap_or(self.iface);
		write!(f, "{iface}.{}", self.method)
	}
}

/// Whether a `RemoteDesktop` session that failed leaves a `ScreenCast`
/// session to try: the portal failed a call, ended a request itself (code
/// 2, as when no backend implements the interface), closed the session (its
/// backend went away) or shared no screen; not when the host declined or
/// never answered.
fn view_only_instead(failure: &Failure) -> bool {
	matches!(failure.kind, FailureKind::Other | FailureKind::DisplayGone)
}

/// A portal call's error, for people.
fn request_error(method: impl std::fmt::Display, error: &impl std::fmt::Display) -> Failure {
	Failure::new(
		FailureKind::Other,
		stencil_i18n::tr!(
			"portal.request_failed",
			method = stencil_i18n::Arg::display(&method),
			error = stencil_i18n::Arg::display(error)
		),
	)
}

/// The value inside any variants wrapping `value`.
fn unwrap<'a, 'v>(value: &'a Variant<'v>) -> &'a Variant<'v> {
	match value {
		Variant::Variant(inner) => unwrap(inner),
		value => value,
	}
}

/// The `session_handle` a `CreateSession` answer carries (a string by the
/// specification, an object path from older portals).
fn session_handle(results: &Results) -> Option<OwnedObjectPath> {
	match unwrap(results.get("session_handle")?) {
		Variant::Str(path) => OwnedObjectPath::try_from(path.as_str()).ok(),
		Variant::ObjectPath(path) => Some(path.clone().into()),
		_ => None,
	}
}

/// The strings of an `as` value.
fn string_list(value: Option<&OwnedVariant>) -> Vec<String> {
	match value.map(|value| unwrap(value)) {
		Some(Variant::Array(array)) => array
			.inner()
			.iter()
			.filter_map(|item| match unwrap(item) {
				Variant::Str(text) => Some(text.as_str().to_owned()),
				_ => None,
			})
			.collect(),
		_ => Vec::new(),
	}
}

/// What a `Start` answer granted: `streams` (`a(ua{sv})`: node, then
/// properties with the logical `size` as `(ii)` and the `source_type` as
/// `u`), `devices` (`u`), `clipboard_enabled` (`b`), `restore_token` (`s`).
fn parse_start(results: &Results) -> Started {
	let mut started = Started::default();
	if let Some(Variant::U32(devices)) = results.get("devices").map(|value| unwrap(value)) {
		started.devices = *devices;
	}
	if let Some(Variant::Bool(enabled)) = results.get("clipboard_enabled").map(|value| unwrap(value))
	{
		started.clipboard = *enabled;
	}
	if let Some(Variant::Str(token)) = results.get("restore_token").map(|value| unwrap(value)) {
		started.restore_token = Some(token.as_str().to_owned()).filter(|token| !token.is_empty());
	}
	if let Some(Variant::Array(streams)) = results.get("streams").map(|value| unwrap(value)) {
		started.streams = streams.inner().iter().filter_map(stream).collect();
	}
	started
}

/// One `(ua{sv})` stream.
fn stream(value: &Variant<'_>) -> Option<Stream> {
	let Variant::Structure(stream) = unwrap(value) else {
		return None;
	};
	let [node, properties] = stream.fields() else {
		return None;
	};
	let Variant::U32(node) = unwrap(node) else {
		return None;
	};
	let (mut size, mut source) = (None, None);
	if let Variant::Dict(properties) = unwrap(properties) {
		for (key, value) in properties.iter() {
			let Variant::Str(key) = unwrap(key) else {
				continue;
			};
			match (key.as_str(), unwrap(value)) {
				("size", Variant::Structure(pair)) => {
					if let [Variant::I32(width), Variant::I32(height)] = pair.fields()
						&& *width > 0
						&& *height > 0
					{
						size = Some((*width as u32, *height as u32));
					}
				},
				("source_type", Variant::U32(kind)) => source = Some(*kind),
				_ => {},
			}
		}
	}
	Some(Stream { node: *node, size, source })
}

/// Only a portal rejection of a selection or Start can be a rejected
/// restore. Never re-prompt on cancel, timeout, lost connection or teardown.
enum RequestFailure {
	Rejected(Failure),
	Failed(Failure),
}

impl Response {
	/// The user cancelled (1) or the portal ended the request (2).
	fn answer(self, method: impl std::fmt::Display) -> Result<Results, RequestFailure> {
		answer(method, self.code, self.results).map_err(|failure| {
			if self.code == 2 {
				RequestFailure::Rejected(failure)
			} else {
				RequestFailure::Failed(failure)
			}
		})
	}
}

impl RequestFailure {
	fn failure(self) -> Failure {
		match self {
			Self::Rejected(failure) | Self::Failed(failure) => failure,
		}
	}
}

impl From<Failure> for RequestFailure {
	fn from(failure: Failure) -> Self {
		Self::Failed(failure)
	}
}

/// Portals normally prompt in Start itself if a grant is gone. If they
/// reject the restore instead, ask once without it, on a fresh session.
/// A rejection is ambiguous, so replace the saved choice only on success.
///
/// The attempt with the saved token counts among [`RESTORES`] until the token
/// it is answered with is saved.
fn with_restore<T>(
	file: Option<&Path>,
	slot: &Slot,
	mut start: impl FnMut(Option<&str>) -> Result<(Started, T), RequestFailure>,
) -> Result<(Started, T), Failure> {
	let restore = file.and_then(load_token);
	let restoring = restore.is_some().then(|| RESTORES.begin(slot));
	let result = match start(restore.as_deref()) {
		Err(error) if restore.is_some() => {
			let rejected = matches!(error, RequestFailure::Rejected(_));
			let failure = error.failure();
			tracing::warn!(
				error = %failure,
				"screen sharing restore token did not restore the session; check for a sharing request on the host"
			);
			if !rejected {
				return Err(failure);
			}
			// The grant is gone, and the host's answer may take minutes.
			drop(restoring);
			start(None).map_err(RequestFailure::failure)?
		},
		result => result.map_err(RequestFailure::failure)?,
	};
	if let Some(path) = file {
		save_token(path, result.0.restore_token.as_deref());
	}
	Ok(result)
}

/// Where restore tokens live: `$XDG_STATE_HOME/stencil-screen/`
/// (`~/.local/state` by default).
fn token_dir() -> Option<PathBuf> {
	let state = std::env::var_os("XDG_STATE_HOME")
		.map(PathBuf::from)
		.filter(|dir| dir.is_absolute())
		.or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))?;
	Some(state.join("stencil-screen"))
}

/// The file of the restore token of sessions sharing `target`. A grant
/// restores what it was given for, so each target keeps its own.
const fn token_name(target: Target, view_only_fallback: bool) -> &'static str {
	match (target, view_only_fallback) {
		(Target::Monitor, false) => "portal-restore-token",
		(Target::Monitor, true) => "portal-screencast-restore-token",
		(Target::Virtual, false) => "portal-virtual-restore-token",
		(Target::Virtual, true) => "portal-virtual-screencast-restore-token",
	}
}

/// The restore token the last session saved.
fn load_token(path: &Path) -> Option<String> {
	let token = fs::read_to_string(path).ok()?;
	Some(token.trim().to_owned()).filter(|token| !token.is_empty())
}

/// Keeps `token` for the next session (only its owner may read it); `None`
/// forgets the spent one.
fn save_token(path: &Path, token: Option<&str>) {
	let Some(token) = token else {
		if let Err(error) = fs::remove_file(path)
			&& error.kind() != std::io::ErrorKind::NotFound
		{
			tracing::warn!(%error, "cannot forget the screen sharing restore token");
		}
		return;
	};
	let saved = (|| {
		let dir = path.parent().ok_or(std::io::ErrorKind::NotFound)?;
		stencil_os::fs::private_dirs().recursive(true).create(dir)?;
		let partial = path.with_extension(new_token());
		let mut file = stencil_os::fs::private_files()
			.write(true)
			.create(true)
			.truncate(true)
			.open(&partial)?;
		file.write_all(token.as_bytes())?;
		file.sync_all()?;
		fs::rename(&partial, path)
	})();
	if let Err(e) = saved {
		tracing::warn!(error = %e, "cannot save the screen sharing restore token");
	}
}

#[cfg(test)]
mod tests {
	use std::os::unix::net::UnixListener;

	use zbus::{
		Guid, ObjectPath,
		names::BusName,
		wire::{self, LE, serialized::Context},
	};

	use super::*;
	use crate::{
		linux::wayland::{Lines, Wayland},
		server::Shared,
		source::Sink,
	};

	/// How long [`MockPortal::remembering`]'s portal takes to start a session.
	const STARTING: Duration = Duration::from_millis(300);

	/// A session bus with only a portal on it, which grants every session at
	/// once and shares a stream of source type `shares`.
	struct MockPortal {
		/// The bus socket.
		socket:   PathBuf,
		/// The source types sessions selected, in order.
		asked:    flume::Receiver<u32>,
		/// Sessions the client closed.
		closed:   flume::Receiver<()>,
		/// Grants sessions took to restore.
		spent:    flume::Receiver<()>,
		/// Sessions that asked the person at the host.
		prompted: flume::Receiver<()>,
		/// The grant it remembers.
		granted:  Arc<Mutex<Option<String>>>,
		/// Where its clients keep their tokens.
		tokens:   PathBuf,
	}

	/// What a [`MockPortal`]'s thread serves, and tells the test.
	struct Serving {
		/// The source types it says it offers.
		available: u32,
		/// The source type of the stream it shares.
		shares:    u32,
		/// Whether it has restore tokens.
		remembers: bool,
		/// [`MockPortal::asked`].
		asked:     flume::Sender<u32>,
		/// [`MockPortal::closed`].
		closed:    flume::Sender<()>,
		/// [`MockPortal::spent`].
		spent:     flume::Sender<()>,
		/// [`MockPortal::prompted`].
		prompted:  flume::Sender<()>,
		/// [`MockPortal::granted`].
		granted:   Arc<Mutex<Option<String>>>,
	}

	impl MockPortal {
		/// Serves connections until the test ends; the portal says it offers
		/// `available` source types, and has no restore tokens.
		fn start(available: u32, shares: u32) -> Self {
			Self::serving(available, shares, false)
		}

		/// A portal that keeps grants as `xdg-desktop-portal` does: a token
		/// is spent once a session selects its devices with it, and good
		/// again once that session's start is answered to a client still
		/// there.
		fn remembering() -> Self {
			Self::serving(SOURCE_MONITOR, SOURCE_MONITOR, true)
		}

		fn serving(available: u32, shares: u32, remembers: bool) -> Self {
			let socket = std::env::temp_dir().join(new_token());
			let tokens = socket.with_added_extension("tokens");
			let listener = UnixListener::bind(&socket).expect("bus socket");
			let (asked_tx, asked) = flume::unbounded();
			let (closed_tx, closed) = flume::unbounded();
			let (spent_tx, spent) = flume::unbounded();
			let (prompted_tx, prompted) = flume::unbounded();
			let granted = Arc::new(Mutex::new(None));
			let serving = Serving {
				available,
				shares,
				remembers,
				asked: asked_tx,
				closed: closed_tx,
				spent: spent_tx,
				prompted: prompted_tx,
				granted: granted.clone(),
			};
			stencil_thread::Builder::new("mock-portal", Qos::User)
				.spawn(move || {
					while let Ok((stream, _)) = listener.accept() {
						// Subscribed before it reads: the client's first call may
						// come right behind the handshake.
						let messages = {
							let _runtime = stencil_os::io(Qos::User).enter();
							let bus = Builder::unix_stream(stream).server(Guid::generate()).p2p();
							wait(bus.build_message_stream()).expect("handshake")
						};
						serve(messages, &serving);
					}
				})
				.expect("thread");
			Self { socket, asked, closed, spent, prompted, granted, tokens }
		}

		/// A client of it, sharing nothing yet.
		fn connect(&self, target: Target) -> Result<Portal, Failure> {
			let status = Arc::new(Status::new(Sink(Arc::new(Shared::detached())), target));
			let (chores, _) = flume::unbounded();
			let mut portal = Portal::connect(&self.env(), status, chores)?;
			portal.tokens = Some(self.tokens.clone());
			Ok(portal)
		}

		/// A source still starting its session, as [`super::super::open`]
		/// returns it.
		fn open(&self) -> Wayland {
			let portal = Arc::new(self.connect(Target::Monitor).expect("connected"));
			let plan = portal.plan(Target::Monitor).expect("a plan");
			let starting = portal.clone();
			let handshake = stencil_thread::Builder::new("mock-handshake", Qos::User)
				.spawn(move || drop(starting.start(&plan)))
				.expect("thread");
			Wayland {
				status: portal.status.clone(),
				portal,
				live: Arc::default(),
				handshake: Some(handshake),
				remote: plan.remote(),
				clipboard: None,
				lines: Lines::default(),
			}
		}

		/// A session on this bus.
		fn env(&self) -> SessionEnv {
			let address = format!("unix:path={}", self.socket.display());
			std::iter::once(("DBUS_SESSION_BUS_ADDRESS", address.as_str())).collect()
		}

		/// Starts a session sharing `target`, and leaves it again.
		fn share(&self, target: Target) -> Result<Session, Failure> {
			let portal = self.connect(target)?;
			portal.start(&portal.plan(target)?)
		}
	}

	impl Drop for MockPortal {
		fn drop(&mut self) {
			let _ = fs::remove_file(&self.socket);
			let _ = fs::remove_dir_all(&self.tokens);
		}
	}

	/// Answers one client's calls until it leaves.
	fn serve(mut messages: MessageStream, serving: &Serving) {
		let Serving { available, shares, remembers, asked, closed, spent, prompted, granted } =
			serving;
		// The grant the session restores.
		let mut restores = None;
		let conn = Connection::from(&messages);
		while let Some(Ok(message)) = next(&mut messages) {
			let header = message.header();
			if header.message_type() != MessageType::MethodCall {
				continue;
			}
			let member = header.member().expect("a method").as_str();
			let body = message.body();
			let results = match member {
				"Hello" => {
					wait(conn.reply(&header, &":1.7")).expect("reply");
					continue;
				},
				"Get" => {
					let (iface, name): (String, String) = body.deserialize().expect("a property");
					let value = match (iface.as_str(), name.as_str()) {
						(SCREEN_CAST, "version") => 3 + u32::from(*remembers),
						(SCREEN_CAST, "AvailableSourceTypes") => *available,
						(SCREEN_CAST, "AvailableCursorModes") => CURSOR_EMBEDDED,
						(REMOTE_DESKTOP, "version") => 1 + u32::from(*remembers),
						(REMOTE_DESKTOP, "AvailableDeviceTypes") => DEVICE_KEYBOARD | DEVICE_POINTER,
						_ => {
							let error = "org.freedesktop.DBus.Error.InvalidArgs";
							wait(conn.reply_error(&header, error, &"no such property")).expect("reply");
							continue;
						},
					};
					wait(conn.reply(&header, &Variant::from(value))).expect("reply");
					continue;
				},
				"CreateSession" => {
					HashMap::from([("session_handle", Variant::from("/org/freedesktop/portal/s"))])
				},
				"SelectSources" => {
					let (_, options): (OwnedObjectPath, Results) = body.deserialize().expect("options");
					let Some(Variant::U32(types)) = options.get("types").map(|v| unwrap(v)) else {
						panic!("no source types");
					};
					asked.send(*types).expect("the test listens");
					HashMap::new()
				},
				"Close" => {
					let _ = closed.send(());
					continue;
				},
				"SelectDevices" => {
					let (_, options): (OwnedObjectPath, Results) = body.deserialize().expect("options");
					if let Some(Variant::Str(token)) = options.get("restore_token").map(|v| unwrap(v)) {
						restores = granted.lock().take_if(|grant| grant == token.as_str());
						let _ = spent.send(());
					}
					HashMap::new()
				},
				"Start" => {
					let stream = HashMap::from([("source_type", Variant::from(*shares))]);
					let mut results = HashMap::from([
						("devices", Variant::from(DEVICE_KEYBOARD | DEVICE_POINTER)),
						("streams", Variant::from(vec![(42_u32, stream)])),
					]);
					if *remembers {
						results.insert("restore_token", Variant::from("the-grant"));
					}
					results
				},
				_ => {
					let _ = wait(conn.reply(&header, &()));
					continue;
				},
			};
			let request =
				ObjectPath::try_from(format!("{PATH}/request/{}", new_token())).expect("a path");
			wait(conn.reply(&header, &request)).expect("reply");
			let starts = *remembers && member == "Start";
			if starts {
				if restores.take().is_none() {
					let _ = prompted.send(());
				}
				std::thread::sleep(STARTING);
				*granted.lock() = Some("the-grant".to_owned());
			}
			let answer = (0_u32, results);
			let answered =
				wait(conn.emit_signal(None::<BusName<'_>>, &request, REQUEST, "Response", &answer));
			if starts && answered.is_err() {
				// Its client left: nobody has the grant.
				*granted.lock() = None;
				return;
			}
			answered.expect("signal");
		}
	}

	#[test]
	fn a_source_dropped_while_it_restores_keeps_the_grant() {
		let portal = MockPortal::remembering();
		portal.share(Target::Monitor).expect("approved");
		assert_eq!(portal.prompted.try_iter().count(), 1, "the first session asks");
		let source = portal.open();
		portal
			.spent
			.recv_timeout(METHOD_TIMEOUT)
			.expect("restoring");
		drop(source);
		portal.share(Target::Monitor).expect("restored");
		assert_eq!(portal.prompted.try_iter().count(), 0, "the grant still restores");
	}

	#[test]
	fn a_process_about_to_end_holds_until_the_grant_is_kept() {
		let portal = MockPortal::remembering();
		portal.share(Target::Monitor).expect("approved");
		let source = portal.open();
		portal
			.spent
			.recv_timeout(METHOD_TIMEOUT)
			.expect("restoring");
		assert_eq!(*portal.granted.lock(), None, "spent while it restores");
		let hold = crate::hold_restores();
		assert!(portal.granted.lock().is_some(), "remembered again before the process goes");
		drop(hold);
		drop(source);
	}

	#[test]
	fn a_virtual_display_is_asked_for_only_by_name() {
		let portal = MockPortal::start(SOURCE_MONITOR | SOURCE_VIRTUAL, SOURCE_VIRTUAL);
		let session = portal.share(Target::of("virtual")).expect("shared");
		assert_eq!((session.stream.node, session.devices), (42, Some(3)), "with control");
		assert_eq!(portal.asked.try_recv(), Ok(SOURCE_VIRTUAL));
		let closed = portal.closed.recv_timeout(METHOD_TIMEOUT);
		assert_eq!(closed, Ok(()), "the display goes with its session");
		for id in ["portal", "DP-1"] {
			portal.share(Target::of(id)).expect("shared");
			assert_eq!(portal.asked.try_recv(), Ok(SOURCE_MONITOR), "{id}");
		}
	}

	#[test]
	fn a_real_screen_never_passes_for_a_virtual_display() {
		let portal = MockPortal::start(SOURCE_MONITOR | SOURCE_VIRTUAL, SOURCE_MONITOR);
		let failure = portal.share(Target::Virtual).err().expect("refused");
		assert_eq!(failure.kind, FailureKind::Unsupported);
		// Refused outright: no second, view-only session prompts the host.
		assert_eq!(portal.asked.try_iter().count(), 1);
	}

	#[test]
	fn a_virtual_display_is_listed_where_the_portal_makes_one() {
		let ids = |env: &SessionEnv| {
			let displays = crate::linux::wayland::displays(env).expect("displays");
			assert!(displays[0].primary && displays[1..].iter().all(|d| !d.primary));
			displays.into_iter().map(|d| d.id).collect::<Vec<_>>()
		};
		let monitors = MockPortal::start(SOURCE_MONITOR, SOURCE_MONITOR);
		assert_eq!(ids(&monitors.env()), ["portal"]);
		let makes = MockPortal::start(SOURCE_MONITOR | SOURCE_VIRTUAL, SOURCE_VIRTUAL);
		assert_eq!(ids(&makes.env()), ["portal", "virtual"]);
		// Hyprland's lists the type for parts of real monitors.
		let address = format!("unix:path={}", makes.socket.display());
		let hyprland =
			[("DBUS_SESSION_BUS_ADDRESS", address.as_str()), ("XDG_CURRENT_DESKTOP", "Hyprland")];
		assert_eq!(ids(&hyprland.into_iter().collect()), ["portal"]);
		// No bus at all: what was listed before.
		let nowhere = std::iter::once(("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/bus"));
		assert_eq!(ids(&nowhere.collect()), ["portal"]);
	}

	/// `results` as a portal sends them: through the wire format, so values
	/// arrive wrapped as D-Bus delivers them.
	fn over_the_wire(results: HashMap<&str, Variant<'_>>) -> Results {
		let body = (0_u32, results);
		let bytes = wire::to_bytes(Context::new(LE, 0), &body).expect("serializes");
		let ((code, results), _) = bytes.deserialize::<(u32, Results)>().expect("deserializes");
		assert_eq!(code, 0);
		results
	}

	#[test]
	fn the_session_bus_is_the_named_sessions() {
		let named: SessionEnv =
			[("DBUS_SESSION_BUS_ADDRESS", "unix:path=/tmp/bus-7"), ("XDG_RUNTIME_DIR", "/run/user/7")]
				.into_iter()
				.collect();
		assert_eq!(session_bus(&named), "unix:path=/tmp/bus-7");
		// Without an address: the bus the user manager keeps in the
		// session's runtime directory.
		let bare: SessionEnv = std::iter::once(("XDG_RUNTIME_DIR", "/run/user/7")).collect();
		assert_eq!(session_bus(&bare), "unix:path=/run/user/7/bus");
	}

	#[test]
	fn reads_what_start_granted() {
		let streams = vec![
			(
				61_u32,
				HashMap::from([
					("size", Variant::from((1280_i32, 800_i32))),
					("position", Variant::from((0_i32, 0_i32))),
					("source_type", Variant::from(1_u32)),
				]),
			),
			(62_u32, HashMap::from([("source_type", Variant::from(1_u32))])),
		];
		let results = over_the_wire(HashMap::from([
			("devices", Variant::from(3_u32)),
			("clipboard_enabled", Variant::from(true)),
			("restore_token", Variant::from("0a1b2c3d-token")),
			("streams", Variant::from(streams)),
		]));
		assert_eq!(parse_start(&results), Started {
			streams:       vec![
				Stream { node: 61, size: Some((1280, 800)), source: Some(SOURCE_MONITOR) },
				Stream { node: 62, size: None, source: Some(SOURCE_MONITOR) },
			],
			devices:       3,
			clipboard:     true,
			restore_token: Some("0a1b2c3d-token".to_owned()),
		});
	}

	#[test]
	fn reads_a_bare_screen_cast_start() {
		// xdg-desktop-portal-wlr: a stream, no devices, clipboard or token.
		let streams = vec![(44_u32, HashMap::from([("size", Variant::from((1920_i32, 1080_i32)))]))];
		let results = over_the_wire(HashMap::from([("streams", Variant::from(streams))]));
		assert_eq!(parse_start(&results), Started {
			streams: vec![Stream { node: 44, size: Some((1920, 1080)), source: None }],
			..Started::default()
		});
		assert_eq!(parse_start(&Results::new()), Started::default());
	}

	#[test]
	fn restore_grants_rotate_and_a_revoked_grant_prompts_once() {
		let dir = std::env::temp_dir().join(new_token());
		let path = dir.join("token");
		let slot = Slot::default();
		let grant =
			|token: &str| Started { restore_token: Some(token.to_owned()), ..Started::default() };
		with_restore(Some(&path), &slot, |old| {
			assert_eq!(old, None);
			Ok((grant("first"), ()))
		})
		.unwrap();
		with_restore(Some(&path), &slot, |old| {
			assert_eq!(old, Some("first"));
			Ok((grant("second"), ()))
		})
		.unwrap();
		let refused = |code| {
			Response {
				path: OwnedObjectPath::try_from("/request").expect("path"),
				code,
				results: Results::new(),
			}
			.answer("Start")
		};
		let mut attempts = Vec::new();
		with_restore(Some(&path), &slot, |old| {
			attempts.push(old.map(str::to_owned));
			if old.is_some() {
				refused(2)?;
			}
			Ok((grant("renewed"), ()))
		})
		.expect("fresh approval");
		assert_eq!(attempts, [Some("second".to_owned()), None]);
		for (code, expected, kind) in
			[(1, 1, FailureKind::CapturePermission), (2, 2, FailureKind::Other)]
		{
			let mut calls = 0;
			let failure = with_restore(Some(&path), &slot, |_| {
				calls += 1;
				refused(code)?;
				Ok((Started::default(), ()))
			})
			.expect_err("not granted");
			assert_eq!(calls, expected);
			assert_eq!(failure.kind, kind);
		}
		with_restore(Some(&path), &slot, |old| {
			assert_eq!(old, Some("renewed"));
			Ok((Started::default(), ()))
		})
		.unwrap();
		assert!(!path.exists());
		fs::remove_dir(dir).unwrap();
	}

	#[test]
	fn reads_session_handles_as_strings_or_paths() {
		let path = "/org/freedesktop/portal/desktop/session/1_42/stencil_screen_1_0";
		let as_string = over_the_wire(HashMap::from([("session_handle", Variant::from(path))]));
		let as_path = over_the_wire(HashMap::from([(
			"session_handle",
			Variant::from(ObjectPath::try_from(path).expect("path")),
		)]));
		assert_eq!(
			session_handle(&as_string)
				.as_deref()
				.map(ObjectPath::as_str),
			Some(path)
		);
		assert_eq!(session_handle(&as_path).as_deref().map(ObjectPath::as_str), Some(path));
		assert_eq!(session_handle(&Results::new()), None);
	}

	#[test]
	fn answers_map_to_failures() {
		assert!(answer("Start", 0, Results::new()).is_ok());
		let declined = answer("Start", 1, Results::new()).expect_err("declined");
		assert_eq!(declined.kind, FailureKind::CapturePermission);
		let ended = answer("Start", 2, Results::new()).expect_err("ended");
		assert_eq!(ended.kind, FailureKind::Other);
	}

	#[test]
	fn a_portal_failing_remote_desktop_shares_view_only() {
		// xdg-desktop-portal ends `CreateSession` with code 2 when its
		// backend lacks `org.freedesktop.impl.portal.RemoteDesktop`.
		let ended = answer("CreateSession", 2, Results::new()).expect_err("ended");
		assert!(view_only_instead(&ended));
		let failed = request_error("CreateSession", &"No such interface");
		assert!(view_only_instead(&failed));
		// A `ScreenCast` backend handed a session it never made goes away,
		// and the portal closes the session.
		let gone = Failure::new(FailureKind::DisplayGone, stencil_i18n::tr!("portal.ended"));
		assert!(view_only_instead(&gone));
		// The host's own answers stand.
		let declined = answer("CreateSession", 1, Results::new()).expect_err("declined");
		assert!(!view_only_instead(&declined));
		let unanswered =
			Failure::new(FailureKind::CapturePermission, stencil_i18n::tr!("portal.timeout"));
		assert!(!view_only_instead(&unanswered));
	}

	#[test]
	fn a_failed_call_names_its_interface() {
		let call = Call { iface: SCREEN_CAST, method: "SelectSources" };
		let failed = request_error(&call, &"Disconnected");
		assert!(failed.message.contains("ScreenCast.SelectSources"), "{}", failed.message);
	}

	#[test]
	fn prefers_cursor_metadata() {
		assert_eq!(cursor_mode(1 | 2 | 4), CURSOR_METADATA);
		assert_eq!(cursor_mode(1 | 2), CURSOR_EMBEDDED);
		assert_eq!(cursor_mode(0), CURSOR_EMBEDDED);
	}

	#[test]
	fn reads_clipboard_types() {
		let results = over_the_wire(HashMap::from([(
			"mime_types",
			Variant::from(vec!["text/html", "text/plain;charset=utf-8"]),
		)]));
		assert_eq!(string_list(results.get("mime_types")), ["text/html", "text/plain;charset=utf-8"]);
		assert!(string_list(None).is_empty());
	}
}
