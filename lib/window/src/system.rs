//! A document's system integration beyond its window, as an extension
//! (Electron's `dialog`, `shell`, `Notification`, `clipboard` writes,
//! `app.dock` / taskbar state, `app.addRecentDocument`, `globalShortcut`,
//! `powerSaveBlocker`, `screen`, the accent color, `ShareMenu`,
//! `app.setAsDefaultProtocolClient`, `systemPreferences`' privacy access
//! checks and `app.setLoginItemSettings`, plus a global input monitor and
//! sound playback). The `system` feature turns it on.
//!
//! The app keeps a [`System`] in each document that uses it and calls it
//! from any handler without a [`Host`]; the document implements
//! [`HasSystem`] and lists [`service`] in its `Doc::SERVICES`, and the app
//! registers the [`Integration`] extension
//! (`#[app(extensions = [..., stencil_window::system::Integration])]`).
//! After every event, wake and frame the extension pushes the requests to
//! the window's host (state only when it changed). A dialog's answer runs
//! the continuation its `*_then` call gave; the other answers
//! ([`SystemEvent`]s: notification clicks, files and URLs to open, second
//! launches, global shortcuts, power and accent changes, failed calls)
//! arrive at [`HasSystem::system_event`] on every driver.
//!
//! Headless sessions record every request (the `system` command) and
//! answer them deterministically through the extension's words ([`commands`]:
//! `dialog open /a`, `dialog button 1 checked`, `notification-click ID`,
//! `global-shortcut ACCEL`, `global-input key`, `permission accessibility
//! on`, `open-files`, `receive PATH`, `power lock`, `push-token TOKEN`,
//! `live-activity-answer ID ASK ANSWER`, `share-finish SERVICE`, …);
//! registration there only flips the recorded state.
//!
//! ```ignore
//! // In a click handler:
//! let pick = OpenDialog { multiple: true, ..OpenDialog::default() };
//! notes.system.open_dialog_then(pick, |notes: &mut Notes, result| {
//! 	if let DialogResult::Open { files, .. } = result {
//! 		notes.import_files(&files);
//! 	}
//! });
//! notes.system.set_badge(Some("3"));
//!
//! impl Doc for Notes {
//! 	const SERVICES: &'static [stencil_window::Service] =
//! 		&[stencil_window::system::service::<Self>()];
//! }
//!
//! impl HasSystem for Notes {
//! 	fn system(&mut self) -> &mut System {
//! 		&mut self.system
//! 	}
//!
//! 	fn system_event(&mut self, event: &SystemEvent) {
//! 		match event {
//! 			SystemEvent::Failed { error, .. } => self.toast(error.to_string()),
//! 			_ => {},
//! 		}
//! 	}
//! }
//!
//! // Headless: `click .import`, then `dialog open /tmp/a.md /tmp/b.md`.
//! ```

#[cfg(native)]
pub mod commands;
mod extension;
#[cfg(any(target_os = "macos", windows, all(test, native)))]
mod opening;

use std::{
	any::Any,
	fmt,
	marker::PhantomData,
	path::{Path, PathBuf},
};
#[cfg(native)]
use std::{collections::VecDeque, fs, sync::Arc};

#[cfg(native)]
use parking_lot::Mutex;
#[cfg(native)]
use serde_json::{Value, json};
use stencil_platform::{
	self as platform, Accelerator, ClipboardData, Event, Host, HostError, Rect, ShareData,
};
pub use stencil_platform::{
	AppPhase, Contents, DialogId, DialogResult, Display, FileFilter, GlobalInput, HapticCapability,
	HapticFeedback, HapticOutcome, KeepAwake, LiveActivity, LiveActivityEnd, MessageBox,
	MessageKind, Notification, NotificationAction, NotificationChannel, OpenDialog, Permission,
	Pick, PickSource, PowerEvent, Progress, PushKey, PushService, PushToken, SaveDialog, Sound,
};
#[cfg(native)]
use stencil_thread::{Builder, Qos};

#[cfg(native)]
use self::commands::DialogAnswer;
pub use self::extension::Integration;
use crate::{Service, associations};

/// A document with system integration: it keeps a [`System`] and hears what
/// the system tells it. Listed in the document's `Doc::SERVICES` through
/// [`service`].
pub trait HasSystem {
	/// The document's [`System`].
	fn system(&mut self) -> &mut System;

	/// A system event: a notification click, files or a URL to open, a
	/// second launch, a global shortcut, a power or accent color change,
	/// changed displays, or a failed [`System`] call (every driver; headless
	/// through the extension's words).
	fn system_event(&mut self, _event: &SystemEvent) {}
}

/// How the extension finds a document's [`HasSystem`] among its services
/// ([`service`]).
pub(crate) struct SystemService(pub(crate) fn(&mut dyn Any) -> Option<&mut dyn HasSystem>);

/// The service entry for a document of type `T` with system integration.
struct Cast<T>(PhantomData<T>);

impl<T: HasSystem + 'static> Cast<T> {
	/// `T`'s entry.
	const SERVICE: Service = &SystemService(cast::<T>);
}

/// `doc` as a `T`'s [`HasSystem`], when it is a `T`.
fn cast<T: HasSystem + 'static>(doc: &mut dyn Any) -> Option<&mut dyn HasSystem> {
	doc.downcast_mut::<T>().map(|doc| doc as &mut dyn HasSystem)
}

/// The entry a document of type `T` lists in its `Doc::SERVICES` so the
/// [`Integration`] extension reaches its [`HasSystem`].
#[must_use]
pub const fn service<T: HasSystem + 'static>() -> Service {
	Cast::<T>::SERVICE
}

/// Answers `doc`'s open dialog `id` with `result` as a driver does, without
/// one (tests): runs its continuation. Nothing happens for a dialog not open.
pub fn answer_dialog<T: HasSystem + 'static>(doc: &mut T, id: DialogId, result: DialogResult) {
	if let Some(then) = doc.system().resolve(id) {
		then.run(doc, result);
	}
}

/// How many requests the `system` command's `log` keeps.
#[cfg(native)]
const LOG_LEN: usize = 256;

/// Seconds between re-reads of the permissions while one asked for is not
/// granted yet.
const PERMISSION_POLL: f64 = 2.0;

/// The [`SystemEvent`] a host event is, or the event back when it is none.
/// A dialog's id is still the host's.
///
/// # Errors
/// `event` is not a system event.
pub(crate) fn system_event(event: Event) -> Result<SystemEvent, Event> {
	Ok(match event {
		Event::NotificationClicked { id, action } => SystemEvent::NotificationClicked { id, action },
		Event::PushToken(token) => SystemEvent::PushToken(token),
		Event::LiveActivityToken { id, token } => SystemEvent::LiveActivityToken { id, token },
		Event::LiveActivityAnswer { id, ask, answer } => {
			SystemEvent::LiveActivityAnswer { id, ask, answer }
		},
		Event::OpenFiles(paths) => SystemEvent::OpenFiles(paths),
		Event::OpenUrl(url) => SystemEvent::OpenUrl(url),
		Event::Received(paths) => SystemEvent::Received(paths),
		Event::SecondInstance { args, cwd } => SystemEvent::SecondInstance { args, cwd },
		Event::GlobalShortcut(accelerator) => SystemEvent::GlobalShortcut(accelerator),
		Event::GlobalInput(input) => SystemEvent::GlobalInput(input),
		Event::Power(power) => SystemEvent::Power(power),
		Event::AppPhase(phase) => SystemEvent::AppPhase(phase),
		Event::AccentColor(color) => SystemEvent::AccentColor(color),
		Event::DisplaysChanged => SystemEvent::DisplaysChanged,
		Event::ShareFinished(service) => SystemEvent::ShareFinished(service),
		other => return Err(other),
	})
}

/// A semantic haptic request, unique within its [`System`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HapticId(pub u64);

/// A system service call that can fail, named in [`SystemEvent::Failed`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
	/// [`System::open_url`].
	OpenUrl(String),
	/// [`System::open_path`].
	OpenPath(PathBuf),
	/// [`System::reveal_path`].
	RevealPath(PathBuf),
	/// [`System::trash_path`].
	TrashPath(PathBuf),
	/// [`System::notify`] of the notification with this id.
	Notify(String),
	/// [`System::register_global_shortcut`] (the shortcut is dropped).
	RegisterShortcut(Accelerator),
	/// [`System::share`] of this data.
	Share(ShareData),
	/// [`System::register_associations`].
	RegisterAssociations,
	/// [`System::unregister_associations`].
	UnregisterAssociations,
	/// [`System::open_permission_settings`] of this permission.
	PermissionSettings(Permission),
	/// [`System::play_sound`] under this key.
	PlaySound(&'static str),
}

/// What the system tells a document
/// ([`HasSystem::system_event`](crate::system::HasSystem::system_event)).
///
/// Delivered on every driver: headless through the scenario's `dialog`,
/// `notification-click`, `open-files`, `open-url`, `receive`,
/// `second-instance`, `global-shortcut`, `global-input`, `power`, `app-phase`,
/// `push-token`, `live-activity-token`, `live-activity-answer`, `share-finish`
/// and `haptic-reply` commands.
#[derive(Clone, Debug, PartialEq)]
pub enum SystemEvent {
	/// A haptic request was submitted, refused, or answered by a headless
	/// scenario. `Submitted` is not proof of physical hardware delivery.
	Haptic {
		/// The id returned by [`System::haptic`].
		id:       HapticId,
		/// The requested semantic pattern.
		feedback: HapticFeedback,
		/// Backend acknowledgement or explicit failure.
		result:   Result<HapticOutcome, HostError>,
	},
	/// A notification [`System::notify`] posted was clicked (it is gone
	/// then).
	NotificationClicked {
		/// Its [`Notification::id`].
		id:     String,
		/// The action button's id, `None` for the notification itself.
		action: Option<String>,
	},
	/// The device's push token, or why it has none: the answer to
	/// [`System::register_push`], and again whenever the system replaces the
	/// token (iOS and Android; never sent on a desktop or the web).
	PushToken(Result<PushToken, String>),
	/// A push token of a live surface ([`System::live_activity`]), which a
	/// server updates it through while the app does not run (iOS only).
	LiveActivityToken {
		/// The surface's [`LiveActivity::id`]; `None`: the token that
		/// starts one by push.
		id:    Option<String>,
		/// The token as lowercase hex; `None`: it is gone.
		token: Option<String>,
	},
	/// A button on a live surface was pressed; the system may have launched
	/// the app in the background just to deliver it.
	LiveActivityAnswer {
		/// The surface's [`LiveActivity::id`].
		id:     String,
		/// The question the button answers, as the surface's state named
		/// it.
		ask:    String,
		/// The answer the button stands for.
		answer: String,
	},
	/// The system asked the app to open files (Finder "Open With", the Dock
	/// icon, file associations, `--open-file` on the launch's or a second
	/// launch's command line).
	OpenFiles(Vec<PathBuf>),
	/// The system asked the app to open a URL of a scheme it registered
	/// (also `--open-url` on the launch's or a second launch's command line).
	OpenUrl(String),
	/// Another app shared these files with this one through the system's
	/// share sheet (iOS and Android): copies in the app's temporary storage,
	/// the app's to read
	/// ([`Event::Received`](stencil_platform::Event::Received)).
	Received(Vec<PathBuf>),
	/// Another launch handed over its command line (`single_instance` in
	/// [`#[app]`](crate::app)); its `--open-url` / `--open-file`
	/// requests follow as [`SystemEvent::OpenUrl`] / [`SystemEvent::OpenFiles`].
	SecondInstance {
		/// Its arguments, without the program name and open requests.
		args: Vec<String>,
		/// Its working directory.
		cwd:  PathBuf,
	},
	/// A global shortcut [`System::register_global_shortcut`] registered was
	/// pressed.
	GlobalShortcut(Accelerator),
	/// The user typed or scrolled anywhere on the system while the global
	/// input monitor was on ([`System::set_input_monitor`]).
	GlobalInput(GlobalInput),
	/// The system slept, woke, locked or unlocked.
	Power(PowerEvent),
	/// A phone app became active, was interrupted or left the screen (never
	/// sent on a desktop).
	AppPhase(AppPhase),
	/// The system accent color changed ([`System::accent_color`] has it
	/// too).
	AccentColor(stencil_ui::color::Rgba),
	/// Displays were connected, removed, rearranged or rescaled
	/// ([`System::displays`] has the new set).
	DisplaysChanged,
	/// The share UI of [`System::share`] (or of a
	/// [`MenuItem::Share`](stencil_platform::MenuItem::Share) row) closed:
	/// the service that shared (`com.apple.share.Mail.compose`, …; Windows
	/// and the web report `share`), `None` when canceled or failed.
	ShareFinished(Option<String>),
	/// [`System::register_associations`] (`registered`) or
	/// [`System::unregister_associations`] succeeded.
	Associations {
		/// Whether the associations are now registered.
		registered: bool,
	},
	/// The answer of [`System::is_default_for_scheme`].
	DefaultForScheme {
		/// The scheme asked about.
		scheme:  String,
		/// Whether the app is its default handler.
		default: bool,
	},
	/// A service call did not run.
	Failed {
		/// What was asked.
		call:  Call,
		/// Why it did not run.
		error: HostError,
	},
}

/// A dialog request.
#[derive(Debug)]
enum Dialog {
	/// [`System::open_dialog_then`].
	Open(OpenDialog),
	/// [`System::save_dialog_then`].
	Save(SaveDialog),
	/// [`System::save_file_then`].
	SaveFile(SaveDialog, Contents),
	/// [`System::message_box_then`].
	Message(MessageBox),
}

/// What runs with a dialog's answer: the app's document value, downcast to
/// the type the `*_then` call named, and the result.
pub(crate) struct Then(Continuation);

/// A boxed dialog continuation over a type-erased document.
type Continuation = Box<dyn FnOnce(&mut dyn Any, DialogResult)>;

impl Then {
	/// Wraps `then` for documents of type `A`.
	fn new<A: 'static>(then: impl FnOnce(&mut A, DialogResult) + 'static) -> Self {
		Self(Box::new(move |doc: &mut dyn Any, result| {
			if let Some(app) = doc.downcast_mut::<A>() {
				then(app, result);
			} else {
				tracing::error!(
					document = std::any::type_name::<A>(),
					"a dialog continuation was named for another document type; dropped"
				);
			}
		}))
	}

	/// Runs it on `doc` with `result`.
	pub(crate) fn run(self, doc: &mut dyn Any, result: DialogResult) {
		(self.0)(doc, result);
	}
}

impl fmt::Debug for Then {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("Then")
	}
}

/// A one-shot request waiting for the next push.
#[derive(Debug)]
enum Request {
	/// Show the pending dialog with this id.
	Dialog(DialogId),
	/// Open a URL, a file or a settings pane, reveal a file, or trash it.
	Shell(Call),
	/// Post (or replace) a notification.
	Notify(Notification),
	/// Ask for permission to post notifications ahead of the first one.
	NotificationPermission,
	/// Remove a notification.
	RemoveNotification(String),
	/// Register with the system's push service.
	PushRegister,
	/// Replace the keys pushed payloads are opened with.
	PushKeys(Vec<PushKey>),
	/// Show a live surface, or update it when it runs.
	LiveActivity(LiveActivity),
	/// End a live surface.
	EndLiveActivity {
		/// Its id.
		id:    String,
		/// The state it ends on; `None`: the one it shows.
		state: Option<String>,
		/// When it leaves the screen.
		end:   LiveActivityEnd,
	},
	/// Submit a semantic haptic under this runtime id.
	Haptic(HapticId, HapticFeedback),
	/// The system alert sound.
	Beep,
	/// Bounce the Dock icon / flash the taskbar button (`true`: until the
	/// app is activated).
	Attention(bool),
	/// Bring the app to the front ([`System::activate_app`]).
	Activate,
	/// The same with a launcher's token
	/// ([`System::activate_app_with_token`]).
	ActivateWithToken(String),
	/// Hide the app ([`System::hide_app`]).
	Hide,
	/// Write the clipboard.
	Clipboard(ClipboardData),
	/// Add a recent document.
	AddRecent(PathBuf),
	/// Clear the recent documents.
	ClearRecent,
	/// Show the share UI anchored at a rect (view points).
	Share(ShareData, Rect),
	/// A blocking URL-scheme / file-type call.
	Associations(AssocJob),
	/// Show the system's prompt for a permission.
	PermissionPrompt(Permission),
	/// Play a sound under a key.
	PlaySound(&'static str, Sound),
	/// Stop what plays under a key.
	StopSound(&'static str),
}

/// A URL-scheme / file-type call; blocking, so windows run it on a thread
/// of its own.
#[derive(Clone, Debug)]
enum AssocJob {
	/// [`System::register_associations`].
	Register,
	/// [`System::unregister_associations`].
	Unregister,
	/// [`System::is_default_for_scheme`].
	IsDefault(String),
}

impl AssocJob {
	/// Runs the call against the system; its result event.
	fn run(self) -> SystemEvent {
		let app = platform::app_identity();
		let (result, call, registered) = match self {
			Self::IsDefault(scheme) => {
				let default = platform::is_default_for_scheme(app, &scheme);
				return SystemEvent::DefaultForScheme { scheme, default };
			},
			Self::Register => {
				(platform::register_associations(app, associations()), Call::RegisterAssociations, true)
			},
			Self::Unregister => (
				platform::unregister_associations(app, associations()),
				Call::UnregisterAssociations,
				false,
			),
		};
		match result {
			Ok(()) => SystemEvent::Associations { registered },
			Err(error) => SystemEvent::Failed { call, error },
		}
	}

	/// Headless: its result without touching the system, given whether the
	/// associations are registered (updated).
	#[cfg(native)]
	fn simulate(self, registered: &mut bool) -> SystemEvent {
		match self {
			Self::Register => {
				*registered = true;
				SystemEvent::Associations { registered: true }
			},
			Self::Unregister => {
				*registered = false;
				SystemEvent::Associations { registered: false }
			},
			Self::IsDefault(scheme) => {
				let default = *registered && associations().schemes.iter().any(|s| s.scheme == scheme);
				SystemEvent::DefaultForScheme { scheme, default }
			},
		}
	}
}

/// Window and app state the host keeps: wanted by the app, or last pushed.
#[derive(Clone, Debug, Default, PartialEq)]
struct State {
	/// Dock / taskbar badge.
	badge:            Option<String>,
	/// Dock / taskbar progress.
	progress:         Progress,
	/// Window title (`None`: the window options' title, never set).
	title:            Option<String>,
	/// Unsaved changes (the close button's dot).
	edited:           bool,
	/// The file the window represents (title-bar proxy icon).
	represented:      Option<PathBuf>,
	/// What is kept awake.
	sleep:            Option<KeepAwake>,
	/// Registered global shortcuts, in registration order.
	shortcuts:        Vec<Accelerator>,
	/// Keystrokes hidden from other processes (effective: the window is
	/// focused and the app or a focused password field wants it).
	secure_input:     bool,
	/// The global input monitor is on.
	input_monitor:    bool,
	/// A phone app keeps running for a while after it leaves the screen.
	background_grace: bool,
}

/// A document's system integration beyond its window.
///
/// Dialogs, shell calls, notifications, a phone's push registration and
/// the keys pushed text is opened with, clipboard writes, Dock / taskbar
/// and window state, recent documents, global shortcuts, sleep prevention,
/// secure keyboard entry, the system share UI, URL-scheme / file-type
/// registration, the global input monitor, privacy permissions (cached
/// answers, prompts, their settings panes), sounds and launching at login,
/// plus cached accent color and display snapshots.
///
/// The app owns one (returned by
/// [`HasSystem::system`](crate::system::HasSystem::system)) and calls it from any
/// handler, without a [`Host`]: drivers push requests to the host after every
/// event, wake and frame (set-state calls such as [`System::set_badge`] only
/// when the state changed). A dialog's answer runs the continuation its
/// `*_then` call gave; the other answers arrive at
/// [`HasSystem::system_event`](crate::system::HasSystem::system_event): share
/// outcomes, registration results, global input, and the failures of shell
/// calls, notifications, shares, registrations, global shortcuts, sounds,
/// permission settings and the login item as [`SystemEvent::Failed`].
/// Windows read the permissions and the login item when they attach, when
/// they gain focus and, while a permission asked for is not granted, every
/// 2 s.
///
/// Headless sessions record every request (the `system` control command)
/// and answer them through scenario commands (`dialog open /a`, `dialog
/// button 1`, `notification-click ID`, `push-token TOKEN`,
/// `live-activity-answer ID ASK ANSWER`, `share-finish`,
/// `haptic-reply`, `global-input key`, `permission accessibility on`, …).
/// Haptics wait for
/// an explicit simulated reply (including unsupported and failed); other
/// requests are accepted, registration and the login item only flip
/// recorded state, sounds are only logged, and permissions answer `None`
/// until a `permission` command sets them. The system and physical feedback
/// hardware are never touched.
/// Clipboard, idle-time and cursor-position reads stay
/// [`Host`](stencil_platform::Host) queries.
#[derive(Debug, Default)]
pub struct System {
	/// One-shot requests since the last push.
	queue:             Vec<Request>,
	/// An external launch in progress, and shell calls that must not overtake
	/// it.
	#[cfg(any(target_os = "macos", windows))]
	shell:             opening::Shell,
	/// The state the app wants.
	want:              State,
	/// The state last pushed.
	pushed:            State,
	/// `want` changed since the last push.
	dirty:             bool,
	/// The app wants secure input while the window is focused.
	secure_wish:       bool,
	/// The last dialog id handed out.
	last_dialog:       u64,
	/// The last haptic id handed out.
	last_haptic:       u64,
	/// Haptic requests awaiting headless replies.
	#[cfg(native)]
	haptics:           Vec<(HapticId, HapticFeedback)>,
	/// The app's haptic preference (false by default, so requests are allowed).
	haptics_disabled:  bool,
	/// Backend capability, read without producing feedback when attached.
	haptic_capability: HapticCapability,
	/// Open dialogs, oldest first.
	pending:           Vec<(DialogId, Dialog)>,
	/// Host dialog ids of the shown dialogs and their runtime ids.
	host_dialogs:      Vec<(platform::DialogId, DialogId)>,
	/// What runs with each `*_then` dialog's answer, by runtime id.
	thens:             Vec<(DialogId, Then)>,
	/// Posted notifications (not clicked or removed).
	posted:            Vec<Notification>,
	/// The app asked to register with the push service, for inspection and
	/// the `push-token` command.
	#[cfg(native)]
	push_asked:        bool,
	/// The keys last given for pushed payloads, for inspection.
	#[cfg(native)]
	push_keys:         Vec<PushKey>,
	/// Whether the host shows live surfaces, as it said at attach and at
	/// the app's last phase; `None` headless.
	live_allowed:      Option<bool>,
	/// The live surfaces shown and not ended, for inspection.
	#[cfg(native)]
	live:              Vec<LiveActivity>,
	/// Recent documents added, oldest first (since the last clear).
	recent:            Vec<PathBuf>,
	/// A clear of the recent documents is the last recent-documents request.
	cleared:           bool,
	/// The system accent color at attach or its last change.
	accent:            Option<stencil_ui::color::Rgba>,
	/// The displays at attach or their last change.
	displays:          Vec<Display>,
	/// The share UI shown (what it shares, its anchor), until it finishes.
	sharing:           Option<(ShareData, Rect)>,
	/// The associations are registered (headless state; windows follow the
	/// results).
	registered:        bool,
	/// Failures and results of the last pushes, for the document.
	events:            Vec<SystemEvent>,
	/// The privacy permissions' answers ([`System::permission`]), in
	/// [`Permission::ALL`] order.
	permissions:       [Option<bool>; Permission::ALL.len()],
	/// The permissions asked for (prompt or settings pane) and not granted
	/// yet, in [`Permission::ALL`] order.
	awaiting:          [bool; Permission::ALL.len()],
	/// Host time of the next permission re-read while one is awaited.
	next_poll:         f64,
	/// Results of calls running on worker threads.
	#[cfg(native)]
	inbox:             Arc<Mutex<Vec<SystemEvent>>>,
	/// The latest one-shot requests, for inspection.
	#[cfg(native)]
	log:               VecDeque<Value>,
}

impl System {
	/// Remembers a one-shot request for the `system` control command.
	#[cfg(native)]
	fn record(&mut self, entry: Value) {
		if self.log.len() == LOG_LEN {
			self.log.pop_front();
		}
		self.log.push_back(entry);
	}

	/// Queues dialog `dialog` under a fresh id whose answer runs `then`.
	fn dialog(&mut self, dialog: Dialog, then: Then) -> DialogId {
		self.last_dialog += 1;
		let id = DialogId(self.last_dialog);
		#[cfg(native)]
		self.record(json!({ "op": "dialog", "id": id.0, "kind": dialog.kind() }));
		self.pending.push((id, dialog));
		self.thens.push((id, then));
		self.queue.push(Request::Dialog(id));
		id
	}

	/// Queues shell call `call`.
	fn shell(&mut self, call: Call) {
		#[cfg(native)]
		self.record(call_json(&call));
		self.queue.push(Request::Shell(call));
	}

	/// The continuation of dialog `id` (taken), if it is still open.
	pub(crate) fn take_then(&mut self, id: DialogId) -> Option<Then> {
		let at = self.thens.iter().position(|(d, _)| *d == id)?;
		Some(self.thens.swap_remove(at).1)
	}

	/// A window's answer to the dialog it showed as `shown`: forgets the
	/// dialog and returns its continuation, `None` when this [`System`] did
	/// not open it.
	pub(crate) fn received_dialog(&mut self, shown: platform::DialogId) -> Option<Then> {
		let at = self.host_dialogs.iter().position(|(h, _)| *h == shown)?;
		let (_, id) = self.host_dialogs.remove(at);
		self.pending.retain(|(p, _)| *p != id);
		self.take_then(id)
	}

	/// Forgets dialog `id` as answered outside a driver
	/// ([`answer_dialog`](crate::system::answer_dialog)): its continuation, if any.
	pub(crate) fn resolve(&mut self, id: DialogId) -> Option<Then> {
		self.pending.retain(|(p, _)| *p != id);
		self.host_dialogs.retain(|(_, p)| *p != id);
		self.take_then(id)
	}

	/// The dialogs opened and not answered yet, oldest first.
	pub fn dialogs(&self) -> impl Iterator<Item = DialogId> + '_ {
		self.pending.iter().map(|(id, _)| *id)
	}

	/// Shows an open-file (or folder) dialog; its answer runs `then` on the
	/// document (an `A`).
	pub fn open_dialog_then<A: 'static>(
		&mut self,
		dialog: OpenDialog,
		then: impl FnOnce(&mut A, DialogResult) + 'static,
	) -> DialogId {
		self.dialog(Dialog::Open(dialog), Then::new(then))
	}

	/// Shows a save-file dialog; its answer (the chosen path) runs `then` on
	/// the document (an `A`).
	pub fn save_dialog_then<A: 'static>(
		&mut self,
		dialog: SaveDialog,
		then: impl FnOnce(&mut A, DialogResult) + 'static,
	) -> DialogId {
		self.dialog(Dialog::Save(dialog), Then::new(then))
	}

	/// Shows a save-file dialog and writes `contents` to the chosen file (the
	/// web's download); whether it was written runs `then` on the document
	/// (an `A`).
	pub fn save_file_then<A: 'static>(
		&mut self,
		dialog: SaveDialog,
		contents: Contents,
		then: impl FnOnce(&mut A, DialogResult) + 'static,
	) -> DialogId {
		self.dialog(Dialog::SaveFile(dialog, contents), Then::new(then))
	}

	/// Shows a message box; the chosen button runs `then` on the document (an
	/// `A`).
	pub fn message_box_then<A: 'static>(
		&mut self,
		message: MessageBox,
		then: impl FnOnce(&mut A, DialogResult) + 'static,
	) -> DialogId {
		self.dialog(Dialog::Message(message), Then::new(then))
	}

	/// Opens `url` in its default app (the browser for web URLs).
	/// On macOS and Windows the launch runs off the UI thread, in order
	/// with this document's other shell calls. Failures arrive as
	/// [`SystemEvent::Failed`].
	pub fn open_url(&mut self, url: impl Into<String>) {
		self.shell(Call::OpenUrl(url.into()));
	}

	/// Opens `path` with its default app, ordered like [`Self::open_url`].
	pub fn open_path(&mut self, path: impl Into<PathBuf>) {
		self.shell(Call::OpenPath(path.into()));
	}

	/// Shows `path` selected in Finder / File Explorer / the Linux desktop's
	/// file manager (`stencil_platform::REVEAL` names the action).
	pub fn reveal_path(&mut self, path: impl Into<PathBuf>) {
		self.shell(Call::RevealPath(path.into()));
	}

	/// Moves `path` to the Trash / Recycle Bin.
	pub fn trash_path(&mut self, path: impl Into<PathBuf>) {
		self.shell(Call::TrashPath(path.into()));
	}

	/// Requests semantic tactile feedback after the handler returns. The
	/// outcome arrives as [`SystemEvent::Haptic`] under the returned id.
	/// iOS plays `UIKit`'s feedback generators, Android
	/// `View.performHapticFeedback` and macOS AppKit's trackpad patterns (see
	/// [`HapticFeedback`] for the mapping); other backends explicitly refuse.
	/// Headless requests wait for `haptic-reply`, without touching hardware.
	///
	/// Pick by what happened: [`HapticFeedback::Selection`] for a discrete
	/// value change, an impact for a snap, threshold or detent, `Success` /
	/// `Warning` / `Error` for an outcome. One per meaningful moment, never
	/// on scrolling or typing.
	///
	/// ```
	/// # use stencil_window::system::{HapticFeedback, System};
	/// # let mut system = System::default();
	/// // A segmented control stepped to its next segment.
	/// let id = system.haptic(HapticFeedback::Selection);
	/// // ...answered later as `SystemEvent::Haptic { id, .. }`.
	/// # let _ = id;
	/// ```
	pub fn haptic(&mut self, feedback: HapticFeedback) -> HapticId {
		self.last_haptic += 1;
		let id = HapticId(self.last_haptic);
		#[cfg(native)]
		self.record(json!({ "op": "haptic", "id": id.0, "feedback": feedback.name() }));
		self.queue.push(Request::Haptic(id, feedback));
		id
	}

	/// Applies the app's haptic preference. Disabled requests report a failure
	/// without reaching the OS; this does not alter any global system setting.
	pub const fn set_haptics_enabled(&mut self, enabled: bool) {
		self.haptics_disabled = !enabled;
	}

	/// Whether the app allows haptic requests (the OS may still suppress them).
	pub const fn haptics_enabled(&self) -> bool {
		!self.haptics_disabled
	}

	/// Capability read at attach, without playing feedback; simulated headless.
	/// `Unverified` deliberately makes no claim about available hardware;
	/// `Available` means the hardware has an actuator, not that the user's
	/// settings let feedback through.
	pub const fn haptic_capability(&self) -> HapticCapability {
		self.haptic_capability
	}

	/// Rejects a request disabled by the app before it can reach hardware.
	fn disabled_haptic(&mut self, id: HapticId, feedback: HapticFeedback) -> bool {
		if !self.haptics_disabled {
			return false;
		}
		self.events.push(SystemEvent::Haptic {
			id,
			feedback,
			result: Err(HostError::Failed(stencil_i18n::tr!("error.haptic_disabled").into_owned())),
		});
		true
	}

	/// Plays the system alert sound.
	pub fn beep(&mut self) {
		#[cfg(native)]
		self.record(json!({ "op": "beep" }));
		self.queue.push(Request::Beep);
	}

	/// Posts `notification`, replacing a posted one with the same id; a
	/// click arrives as [`SystemEvent::NotificationClicked`].
	pub fn notify(&mut self, notification: Notification) {
		#[cfg(native)]
		self.record(json!({ "op": "notify", "id": notification.id }));
		match self.posted.iter_mut().find(|n| n.id == notification.id) {
			Some(posted) => posted.clone_from(&notification),
			None => self.posted.push(notification.clone()),
		}
		self.queue.push(Request::Notify(notification));
	}

	/// Asks the user for permission to post notifications ahead of the first
	/// one, so one posted later can show: the web's
	/// `Notification.requestPermission()` (call it from the key or click
	/// handler under way: browsers may ignore it outside a gesture), the iOS
	/// authorization alert and Android's `POST_NOTIFICATIONS` prompt, where a
	/// notification posted while the app is in the background could not ask.
	/// No-op on macOS, Windows and Linux (posting asks or needs no
	/// permission), and once answered.
	pub fn request_notifications(&mut self) {
		self.queue.push(Request::NotificationPermission);
	}

	/// Registers the device with the system's push service (APNs, FCM), so
	/// a server can notify the user while the app does not run; the token
	/// arrives as [`SystemEvent::PushToken`], and again whenever the system
	/// replaces it. No-op on a desktop and the web, where no event follows.
	pub fn register_push(&mut self) {
		#[cfg(native)]
		{
			self.record(json!({ "op": "register-push" }));
			self.push_asked = true;
		}
		self.queue.push(Request::PushRegister);
	}

	/// Replaces the keys the notification extension (iOS) or messaging
	/// service (Android) opens pushed payloads with: pushed text is sealed,
	/// and what shows it runs while the app does not. No-op on a desktop and
	/// the web.
	pub fn set_push_keys(&mut self, keys: &[PushKey]) {
		#[cfg(native)]
		{
			self.record(json!({
				"op": "push-keys",
				"grants": keys.iter().map(|key| &key.grant).collect::<Vec<_>>(),
			}));
			self.push_keys = keys.to_vec();
		}
		self.queue.push(Request::PushKeys(keys.to_vec()));
	}

	/// Whether live surfaces can show: the system has them (iOS 17.2 and
	/// later, Android) and the user allows them for the app. Read at attach
	/// and again at every [`SystemEvent::AppPhase`], since the user changes
	/// it in the system settings; never on a desktop or the web. Headless
	/// it holds, so a scenario shows and ends them (`system` lists them).
	pub const fn live_activities(&self) -> bool {
		!matches!(self.live_allowed, Some(false))
	}

	/// Shows the live surface `activity` (an iOS Live Activity, an Android
	/// ongoing notification), or updates the running one with its id: what
	/// the user follows without opening the app. Its push tokens arrive as
	/// [`SystemEvent::LiveActivityToken`], a press on one of its buttons as
	/// [`SystemEvent::LiveActivityAnswer`]. A refusal is logged; nothing
	/// shows where [`System::live_activities`] is false.
	pub fn live_activity(&mut self, activity: LiveActivity) {
		#[cfg(native)]
		{
			self.record(json!({
				"op": "live-activity", "id": activity.id, "alert": activity.alert,
			}));
			match self.live.iter_mut().find(|a| a.id == activity.id) {
				Some(shown) => shown.clone_from(&activity),
				None => self.live.push(activity.clone()),
			}
		}
		self.queue.push(Request::LiveActivity(activity));
	}

	/// The live surfaces shown and not ended, oldest first, as `system`
	/// lists them: what a test of a document asserts.
	#[cfg(native)]
	pub fn shown_live_activities(&self) -> &[LiveActivity] {
		&self.live
	}

	/// Ends the live surface `id` on `state` (`None`: the state it shows),
	/// leaving the screen as `end` says. No-op without one.
	pub fn end_live_activity(&mut self, id: &str, state: Option<&str>, end: LiveActivityEnd) {
		#[cfg(native)]
		{
			self.record(json!({
				"op": "end-live-activity",
				"id": id,
				"after_s": match end {
					LiveActivityEnd::Now => 0,
					LiveActivityEnd::After(seconds) => seconds,
				},
			}));
			self.live.retain(|a| a.id != id);
		}
		self.queue.push(Request::EndLiveActivity {
			id: id.to_owned(),
			state: state.map(str::to_owned),
			end,
		});
	}

	/// Shows the system share UI for `data` (the macOS sharing-service
	/// picker, the Windows share sheet, Web Share) anchored at `anchor` in
	/// viewport CSS px (= view points), once the current handler returns;
	/// the outcome arrives as [`SystemEvent::ShareFinished`], a refusal as
	/// [`SystemEvent::Failed`].
	pub fn share(&mut self, data: ShareData, anchor: Rect) {
		#[cfg(native)]
		{
			let mut entry = share_json(&data);
			entry["op"] = json!("share");
			self.record(entry);
		}
		self.sharing = Some((data.clone(), anchor));
		self.queue.push(Request::Share(data, anchor));
	}

	/// Registers the app's URL schemes and file types
	/// ([`set_associations`]) for the current user and makes it the default
	/// handler of its schemes, on a worker thread: success arrives as
	/// [`SystemEvent::Associations`], a refusal as [`SystemEvent::Failed`].
	pub fn register_associations(&mut self) {
		#[cfg(native)]
		self.record(json!({ "op": "register-associations" }));
		self.queue.push(Request::Associations(AssocJob::Register));
	}

	/// Undoes [`System::register_associations`] (restoring earlier handlers
	/// where the platform records them), on a worker thread; like it, the
	/// result arrives as [`SystemEvent::Associations`] or
	/// [`SystemEvent::Failed`].
	pub fn unregister_associations(&mut self) {
		#[cfg(native)]
		self.record(json!({ "op": "unregister-associations" }));
		self.queue.push(Request::Associations(AssocJob::Unregister));
	}

	/// Asks whether the app is the default handler of `scheme` (Electron's
	/// `isDefaultProtocolClient`), on a worker thread; the answer arrives as
	/// [`SystemEvent::DefaultForScheme`].
	pub fn is_default_for_scheme(&mut self, scheme: &str) {
		#[cfg(native)]
		self.record(json!({ "op": "is-default-for-scheme", "scheme": scheme }));
		self
			.queue
			.push(Request::Associations(AssocJob::IsDefault(scheme.to_owned())));
	}

	/// Removes the notification `id` (posted or delivered).
	pub fn remove_notification(&mut self, id: &str) {
		#[cfg(native)]
		self.record(json!({ "op": "remove-notification", "id": id }));
		self.posted.retain(|n| n.id != id);
		self.queue.push(Request::RemoveNotification(id.to_owned()));
	}

	/// Replaces the clipboard with `data`'s flavors.
	pub fn set_clipboard(&mut self, data: ClipboardData) {
		#[cfg(native)]
		self.record(clipboard_json(&data));
		self.queue.push(Request::Clipboard(data));
	}

	/// Bounces the Dock icon / flashes the taskbar button: once, or
	/// (`critical`) until the app is activated.
	pub fn request_attention(&mut self, critical: bool) {
		#[cfg(native)]
		self.record(json!({ "op": "attention", "critical": critical }));
		self.queue.push(Request::Attention(critical));
	}

	/// Brings the app to the front from wherever the user is, as a global
	/// shortcut's quick-terminal toggle does: unhidden and active (macOS),
	/// the window restored and in the foreground (Windows), raised as far as
	/// the server lets (Linux).
	pub fn activate_app(&mut self) {
		#[cfg(native)]
		self.record(json!({ "op": "activate-app" }));
		self.queue.push(Request::Activate);
	}

	/// [`activate_app`](Self::activate_app) on behalf of whoever launched the
	/// app, with their `xdg_activation` token (`XDG_ACTIVATION_TOKEN`), which
	/// a Wayland compositor accepts as leave to raise the window. Only Linux
	/// hands the token on; it is used by this request alone.
	pub fn activate_app_with_token(&mut self, token: String) {
		#[cfg(native)]
		self.record(json!({ "op": "activate-app", "token": true }));
		self.queue.push(Request::ActivateWithToken(token));
	}

	/// Gives the front back to the app before this one: hidden (macOS ⌘H),
	/// the window minimized (Windows, Linux).
	pub fn hide_app(&mut self) {
		#[cfg(native)]
		self.record(json!({ "op": "hide-app" }));
		self.queue.push(Request::Hide);
	}

	/// Adds `path` to the system's recent documents (the Dock menu's and the
	/// File menu's Open Recent, the taskbar jump list).
	pub fn add_recent_document(&mut self, path: &Path) {
		if self.recent.last().is_some_and(|last| last == path) {
			return;
		}
		#[cfg(native)]
		self.record(json!({ "op": "add-recent", "path": path.to_string_lossy() }));
		self.recent.retain(|p| p != path);
		self.recent.push(path.to_owned());
		self.cleared = false;
		self.queue.push(Request::AddRecent(path.to_owned()));
	}

	/// Clears the system's recent documents.
	pub fn clear_recent_documents(&mut self) {
		if self.cleared {
			return;
		}
		#[cfg(native)]
		self.record(json!({ "op": "clear-recent" }));
		self.recent.clear();
		self.cleared = true;
		self.queue.push(Request::ClearRecent);
	}

	/// Sets `want` to `next` (via `field`); marks the state dirty when it
	/// changed.
	fn set<T: PartialEq>(&mut self, field: fn(&mut State) -> &mut T, next: T) {
		let slot = field(&mut self.want);
		if *slot != next {
			*slot = next;
			self.dirty = true;
		}
	}

	/// Sets the Dock / taskbar badge text; `None` removes it.
	pub fn set_badge(&mut self, text: Option<&str>) {
		self.set(|s| &mut s.badge, text.map(str::to_owned));
	}

	/// Sets the Dock / taskbar progress indicator.
	pub fn set_progress(&mut self, progress: Progress) {
		self.set(|s| &mut s.progress, progress);
	}

	/// Sets the window title (the accessibility tree's root name follows).
	pub fn set_title(&mut self, title: &str) {
		if self.want.title.as_deref() != Some(title) {
			self.want.title = Some(title.to_owned());
			self.dirty = true;
		}
	}

	/// Sets the file the window represents (the title bar's proxy icon);
	/// `None` removes it.
	pub fn set_represented_path(&mut self, path: Option<&Path>) {
		self.set(|s| &mut s.represented, path.map(Path::to_owned));
	}

	/// Marks the window as having unsaved changes.
	pub fn set_edited(&mut self, edited: bool) {
		self.set(|s| &mut s.edited, edited);
	}

	/// Whether the window is marked as having unsaved changes
	/// ([`Self::set_edited`]): the dot in macOS's close button, and in the
	/// one an app draws in its place.
	pub const fn edited(&self) -> bool {
		self.want.edited
	}

	/// Keeps the system (or the display too) awake; `None` lets it sleep.
	pub fn prevent_sleep(&mut self, keep: Option<KeepAwake>) {
		self.set(|s| &mut s.sleep, keep);
	}

	/// The app's wish that keystrokes to this window be hidden from other
	/// processes (macOS Secure Keyboard Entry) while the window is focused;
	/// a focused password field asks for it on its own.
	pub const fn set_secure_input(&mut self, on: bool) {
		self.secure_wish = on;
	}

	/// Derives the effective secure-input state from the window's focus, the
	/// app's wish and whether the focused element is a password field.
	pub(crate) fn sync_secure_input(&mut self, focused: bool, password: bool) {
		let on = focused && (self.secure_wish || password);
		self.set(|s| &mut s.secure_input, on);
	}

	/// Registers a system-wide shortcut; presses arrive as
	/// [`SystemEvent::GlobalShortcut`], a refusal as [`SystemEvent::Failed`]
	/// (and the shortcut is dropped).
	pub fn register_global_shortcut(&mut self, accelerator: Accelerator) {
		if !self.want.shortcuts.contains(&accelerator) {
			self.want.shortcuts.push(accelerator);
			self.dirty = true;
		}
	}

	/// Unregisters a global shortcut.
	pub fn unregister_global_shortcut(&mut self, accelerator: Accelerator) {
		let before = self.want.shortcuts.len();
		self.want.shortcuts.retain(|a| *a != accelerator);
		self.dirty |= self.want.shortcuts.len() != before;
	}

	/// Turns the global input monitor on or off: while on, every key down
	/// and scroll anywhere on the system arrives as
	/// [`SystemEvent::GlobalInput`], without the key's identity. macOS needs
	/// Input Monitoring ([`Permission::InputMonitoring`]): without it
	/// nothing arrives (the host retries quietly while on); other platforms
	/// never deliver any.
	pub fn set_input_monitor(&mut self, on: bool) {
		self.set(|s| &mut s.input_monitor, on);
	}

	/// Whether the app turned the global input monitor on.
	pub const fn input_monitor(&self) -> bool {
		self.want.input_monitor
	}

	/// While `on`, a phone app keeps running for a while after it leaves
	/// the screen (iOS: a background task, on the order of 30 s, the
	/// system's to cut short), so it can still post a notification for what
	/// starts calling for the user just then; otherwise iOS suspends it a
	/// fraction of a second later. Ask only while something may happen: it
	/// keeps the app awake. The host hears when the value changes. No-op on
	/// every other platform.
	pub fn set_background_grace(&mut self, on: bool) {
		self.set(|s| &mut s.background_grace, on);
	}

	/// Whether the app holds `permission` (cached; see [`System`] for when
	/// windows re-read it); `None` where the platform has no such gate, and
	/// headless until the `permission` command answers.
	pub const fn permission(&self, permission: Permission) -> Option<bool> {
		self.permissions[slot(permission)]
	}

	/// Asks the user for `permission` with the system's prompt (macOS shows
	/// it once per permission until answered in System Settings); the
	/// answer shows in [`System::permission`] once granted.
	pub fn request_permission(&mut self, permission: Permission) {
		#[cfg(native)]
		self.record(json!({ "op": "request-permission", "permission": permission.name() }));
		self.awaiting[slot(permission)] = true;
		self.queue.push(Request::PermissionPrompt(permission));
	}

	/// Opens `permission`'s pane of the system settings (macOS Privacy &
	/// Security), where the user grants it; the answer shows in
	/// [`System::permission`] once granted, a failure (no such pane off
	/// macOS) arrives as [`SystemEvent::Failed`].
	pub fn open_permission_settings(&mut self, permission: Permission) {
		self.awaiting[slot(permission)] = true;
		self.shell(Call::PermissionSettings(permission));
	}

	/// Plays `sound` under `key`, replacing whatever plays under it; a
	/// failure the host reports at once (undecodable audio on Windows and
	/// Linux, no sound on mobile and the web) arrives as
	/// [`SystemEvent::Failed`]; macOS decodes off the main thread and only
	/// logs its failures.
	pub fn play_sound(&mut self, key: &'static str, sound: Sound) {
		#[cfg(native)]
		self.record(json!({
			"op": "play-sound", "key": key, "bytes": sound.data.len(),
			"volume": sound.clamped_volume(), "looped": sound.looped,
		}));
		self.queue.push(Request::PlaySound(key, sound));
	}

	/// Stops what plays under `key`.
	pub fn stop_sound(&mut self, key: &'static str) {
		#[cfg(native)]
		self.record(json!({ "op": "stop-sound", "key": key }));
		self.queue.push(Request::StopSound(key));
	}

	/// Re-reads the permissions (windows: at attach and when the window
	/// gains focus); granted permissions are no longer awaited.
	pub(crate) fn refresh(&mut self) {
		for permission in Permission::ALL {
			let granted = platform::permission(permission);
			self.permissions[slot(permission)] = granted;
			if granted != Some(false) {
				self.awaiting[slot(permission)] = false;
			}
		}
	}

	/// Re-reads the permissions every [`PERMISSION_POLL`] seconds while one
	/// asked for is not granted, asking `host` for a frame by the next read.
	fn poll_permissions(&mut self, host: &mut Host) {
		if !self.awaiting.contains(&true) {
			return;
		}
		let now = host.now();
		if now >= self.next_poll {
			self.refresh();
			self.next_poll = now + PERMISSION_POLL;
		}
		if self.awaiting.contains(&true) {
			host.request_frame_after(self.next_poll - now);
		}
	}

	/// The system accent color when the window attached or it last
	/// changed; `None` headless and where the platform has none.
	pub const fn accent_color(&self) -> Option<stencil_ui::color::Rgba> {
		self.accent
	}

	/// The connected displays when the window attached or they last changed
	/// (empty headless).
	pub fn displays(&self) -> &[Display] {
		&self.displays
	}

	/// The window title last set.
	pub(crate) fn title(&self) -> Option<&str> {
		self.want.title.as_deref()
	}

	/// Takes the snapshots of the host's accent color and displays (at
	/// attach).
	pub(crate) fn attach(&mut self, host: &Host) {
		self.accent = host.accent_color();
		self.displays = host.displays();
		self.haptic_capability = host.haptic_capability();
		self.live_allowed = Some(host.live_activities());
		self.refresh();
	}

	/// Pushes queued requests and changed state to `host`; failures and
	/// results wait in [`System::take_events`].
	pub(crate) fn push(&mut self, host: &mut Host) {
		#[cfg(any(target_os = "macos", windows))]
		while let Some(call) = self.shell.next(&mut self.events) {
			self.push_shell(host, call);
		}
		for request in std::mem::take(&mut self.queue) {
			match request {
				Request::Dialog(id) => {
					let Some((_, dialog)) = self.pending.iter().find(|(p, _)| *p == id) else {
						continue;
					};
					tracing::debug!(id = id.0, "system request: dialog");
					let shown = match dialog {
						Dialog::Open(dialog) => host.open_dialog(dialog),
						Dialog::Save(dialog) => host.save_dialog(dialog),
						Dialog::SaveFile(dialog, contents) => host.save_file(dialog, contents.clone()),
						Dialog::Message(message) => host.message_box(message),
					};
					self.host_dialogs.push((shown, id));
				},
				Request::Shell(call) => self.push_shell(host, call),
				Request::NotificationPermission => {
					tracing::debug!("system request: notification permission");
					#[cfg(not(desktop))]
					host.request_notification_permission();
				},
				Request::PushRegister => {
					tracing::debug!("system request: push registration");
					#[cfg(not(hosts))]
					host.register_push();
				},
				Request::PushKeys(keys) => {
					tracing::debug!(grants = keys.len(), "system request: push keys");
					#[cfg(not(hosts))]
					host.set_push_keys(&keys);
				},
				Request::LiveActivity(activity) => {
					tracing::debug!("system request: live activity");
					if let Err(error) = host.live_activity(&activity) {
						tracing::warn!(%error, "the host failed to show a live activity");
						#[cfg(native)]
						self.live.retain(|a| a.id != activity.id);
					}
				},
				Request::EndLiveActivity { id, state, end } => {
					tracing::debug!("system request: end live activity");
					host.end_live_activity(&id, state.as_deref(), end);
				},
				Request::Notify(notification) => {
					tracing::debug!("system request: notification");
					if let Err(error) = host.notify(&notification) {
						tracing::warn!(%error, "the host failed to post a notification");
						self.posted.retain(|n| n.id != notification.id);
						let call = Call::Notify(notification.id);
						self.events.push(SystemEvent::Failed { call, error });
					}
				},
				Request::Share(data, anchor) => {
					tracing::debug!("system request: share");
					if let Err(error) = host.share(&data, anchor) {
						tracing::warn!(%error, "the host failed to share");
						self.sharing = None;
						self
							.events
							.push(SystemEvent::Failed { call: Call::Share(data), error });
					}
				},
				Request::Associations(job) => {
					tracing::debug!("system request: associations");
					self.spawn(host, job);
				},
				Request::RemoveNotification(id) => {
					tracing::debug!("system request: remove notification");
					host.remove_notification(&id);
				},
				Request::Haptic(id, feedback) => {
					if !self.disabled_haptic(id, feedback) {
						let result = host.haptic(feedback);
						self
							.events
							.push(SystemEvent::Haptic { id, feedback, result });
					}
				},
				Request::Beep => {
					tracing::debug!("system request: beep");
					host.beep();
				},
				Request::Attention(critical) => {
					tracing::debug!(critical, "system request: attention");
					host.request_attention(critical);
				},
				Request::Activate => {
					tracing::debug!("system request: activate app");
					host.activate_app();
				},
				Request::ActivateWithToken(token) => {
					tracing::debug!("system request: activate app with a launcher's token");
					#[cfg(target_os = "linux")]
					host.activate_app_with_token(token);
					#[cfg(not(target_os = "linux"))]
					{
						drop(token);
						host.activate_app();
					}
				},
				Request::Hide => {
					tracing::debug!("system request: hide app");
					host.hide_app();
				},
				Request::Clipboard(data) => {
					tracing::debug!("system request: clipboard write");
					host.set_clipboard(&data);
				},
				Request::AddRecent(path) => {
					tracing::debug!("system request: add recent document");
					host.add_recent_document(&path);
				},
				Request::ClearRecent => {
					tracing::debug!("system request: clear recent documents");
					host.clear_recent_documents();
				},
				Request::PermissionPrompt(permission) => {
					tracing::debug!(permission = permission.name(), "system request: permission prompt");
					platform::request_permission(permission);
				},
				Request::PlaySound(key, sound) => {
					tracing::trace!(key, "system request: play sound");
					if let Err(error) = host.play_sound(key, sound) {
						tracing::warn!(key, %error, "the host failed to play a sound");
						self
							.events
							.push(SystemEvent::Failed { call: Call::PlaySound(key), error });
					}
				},
				Request::StopSound(key) => {
					tracing::trace!(key, "system request: stop sound");
					host.stop_sound(key);
				},
			}
		}
		if std::mem::take(&mut self.dirty) {
			self.push_state(host);
		}
		self.poll_permissions(host);
	}

	/// Run shell calls in request order. Reveal and trash still need the host;
	/// an earlier open must finish before either can act on the same file.
	fn push_shell(&mut self, host: &mut Host, call: Call) {
		#[cfg(any(target_os = "macos", windows))]
		if self.shell.busy() {
			self.shell.defer(call);
			return;
		}
		tracing::debug!(call = call_kind(&call), "system request: shell call");
		let result = match &call {
			#[cfg(any(target_os = "macos", windows))]
			Call::OpenUrl(_) | Call::OpenPath(_) | Call::PermissionSettings(_) => {
				let proxy = host.proxy();
				self
					.shell
					.start(call, move || proxy.wake(), opening::open, &mut self.events);
				return;
			},
			#[cfg(not(any(target_os = "macos", windows)))]
			Call::OpenUrl(url) => host.open_url(url),
			#[cfg(not(any(target_os = "macos", windows)))]
			Call::OpenPath(path) => host.open_path(path),
			#[cfg(not(any(target_os = "macos", windows)))]
			Call::PermissionSettings(permission) => permission
				.settings_url()
				.ok_or(HostError::Unsupported)
				.and_then(|url| host.open_url(url)),
			Call::RevealPath(path) => host.reveal_path(path),
			Call::TrashPath(path) => host.trash_path(path),
			// Queued as their own requests, never as shell calls.
			Call::Notify(_)
			| Call::RegisterShortcut(_)
			| Call::Share(_)
			| Call::RegisterAssociations
			| Call::UnregisterAssociations
			| Call::PlaySound(_) => unreachable!(),
		};
		if let Err(error) = result {
			self.events.push(shell_failure(call, error));
		}
	}

	/// Runs `job` on a thread of its own that hands its result to the document
	/// through [`System::take_events`] (waking the host); inline where there
	/// are no threads (the web) or none could start.
	fn spawn(&mut self, host: &Host, job: AssocJob) {
		#[cfg(native)]
		{
			let inbox = Arc::clone(&self.inbox);
			let proxy = host.proxy();
			let fallback = job.clone();
			let spawned = Builder::new("stencil-associations", Qos::User).spawn(move || {
				let event = job.run();
				inbox.lock().push(event);
				proxy.wake();
			});
			if let Err(error) = &spawned {
				tracing::warn!(%error, "cannot start the associations thread; running inline");
			}
			if spawned.is_err() {
				self.events.push(fallback.run());
			}
		}
		#[cfg(wasm)]
		{
			let _ = host;
			self.events.push(job.run());
		}
	}

	/// Pushes the fields of the wanted state that differ from the pushed one.
	fn push_state(&mut self, host: &mut Host) {
		let (want, pushed) = (&mut self.want, &self.pushed);
		if want.badge != pushed.badge {
			host.set_badge(want.badge.as_deref());
		}
		if want.progress != pushed.progress {
			host.set_progress(want.progress);
		}
		if want.title != pushed.title
			&& let Some(title) = &want.title
		{
			host.set_title(title);
		}
		if want.edited != pushed.edited {
			host.set_edited(want.edited);
		}
		if want.represented != pushed.represented {
			host.set_represented_path(want.represented.as_deref());
		}
		if want.sleep != pushed.sleep {
			host.prevent_sleep(want.sleep);
		}
		if want.secure_input != pushed.secure_input {
			host.set_secure_input(want.secure_input);
		}
		if want.input_monitor != pushed.input_monitor {
			host.set_input_monitor(want.input_monitor);
		}
		if want.background_grace != pushed.background_grace {
			tracing::debug!(on = want.background_grace, "system state: background grace");
			#[cfg(target_os = "ios")]
			host.set_background_grace(want.background_grace);
		}
		for &gone in &pushed.shortcuts {
			if !want.shortcuts.contains(&gone) {
				host.unregister_global_shortcut(gone);
			}
		}
		let failures = &mut self.events;
		want.shortcuts.retain(|&accelerator| {
			if pushed.shortcuts.contains(&accelerator) {
				return true;
			}
			match host.register_global_shortcut(accelerator) {
				Ok(()) => true,
				Err(error) => {
					tracing::warn!(%error, "the host refused a global shortcut");
					failures
						.push(SystemEvent::Failed { call: Call::RegisterShortcut(accelerator), error });
					false
				},
			}
		});
		self.pushed.clone_from(&self.want);
	}

	/// The failures and results of the pushes (and of their worker threads)
	/// since the last call.
	pub(crate) fn take_events(&mut self) -> Vec<SystemEvent> {
		#[cfg(native)]
		self.events.append(&mut self.inbox.lock());
		std::mem::take(&mut self.events)
	}

	/// A system event from the host: refreshes the display snapshot and, at
	/// a new app phase, whether live surfaces show (the user may have been
	/// in the system settings), then [`System::observe`]s it.
	pub(crate) fn received(&mut self, host: &Host, event: SystemEvent) -> SystemEvent {
		match event {
			SystemEvent::DisplaysChanged => self.displays = host.displays(),
			SystemEvent::AppPhase(_) => self.live_allowed = Some(host.live_activities()),
			_ => {},
		}
		self.observe(&event);
		event
	}

	/// Keeps the snapshots, posted notifications, share UI and registration
	/// state in step with `event`.
	pub(crate) fn observe(&mut self, event: &SystemEvent) {
		match event {
			SystemEvent::AccentColor(color) => self.accent = Some(*color),
			SystemEvent::NotificationClicked { id, .. } => self.posted.retain(|n| n.id != *id),
			SystemEvent::ShareFinished(_) => self.sharing = None,
			SystemEvent::Associations { registered } => self.registered = *registered,
			_ => {},
		}
	}
}

/// Driver answers and inspection.
#[cfg(native)]
impl System {
	/// Headless: applies requests without a host. Haptics wait for an explicit
	/// scenario reply; disabled haptics and registration results wait in
	/// [`System::take_events`]. Returns the last clipboard write.
	pub(crate) fn settle(&mut self) -> Option<ClipboardData> {
		let mut copied = None;
		for request in std::mem::take(&mut self.queue) {
			match request {
				Request::Clipboard(data) => copied = Some(data),
				Request::Haptic(id, feedback) => {
					if !self.disabled_haptic(id, feedback) {
						self.haptics.push((id, feedback));
					}
				},
				Request::Associations(job) => {
					let event = job.simulate(&mut self.registered);
					self.events.push(event);
				},
				_ => {},
			}
		}
		if std::mem::take(&mut self.dirty) {
			self.pushed.clone_from(&self.want);
		}
		copied
	}

	/// Headless: the `permission` command's answer for `permission`.
	pub(crate) const fn answer_permission(&mut self, permission: Permission, granted: bool) {
		self.permissions[slot(permission)] = Some(granted);
		if granted {
			self.awaiting[slot(permission)] = false;
		}
	}

	/// Headless: answers one pending haptic, oldest first unless `id` is given.
	/// A reply is simulated and never reaches a host or physical device.
	pub(crate) fn answer_haptic(
		&mut self,
		id: Option<u64>,
		result: Result<HapticOutcome, HostError>,
	) -> Result<SystemEvent, String> {
		let at = match id {
			Some(id) => self
				.haptics
				.iter()
				.position(|(pending, _)| pending.0 == id)
				.ok_or_else(|| stencil_i18n::tr!("error.haptic_reply_unknown_id", id = id))?,
			None if self.haptics.is_empty() => {
				return Err(stencil_i18n::tr!("error.haptic_reply_missing").into_owned());
			},
			None => 0,
		};
		let (id, feedback) = self.haptics.remove(at);
		self.record(json!({
			"op": "haptic-reply", "id": id.0, "feedback": feedback.name(), "simulated": true,
			"result": haptic_result_json(&result),
		}));
		Ok(SystemEvent::Haptic { id, feedback, result })
	}

	/// Selects a shown native dialog, newest first unless `id` is given,
	/// and validates its answer without removing it or writing any files.
	pub(crate) fn live_dialog(
		&self,
		id: Option<u64>,
		answer: &DialogAnswer,
		showing: impl Fn(platform::DialogId) -> bool,
	) -> Result<(DialogId, platform::DialogId), String> {
		let &(shown, id) = self
			.host_dialogs
			.iter()
			.rev()
			.find(|(shown, pending)| id.is_none_or(|id| pending.0 == id) && showing(*shown))
			.ok_or_else(|| stencil_i18n::tr!("error.dialog_not_showing").into_owned())?;
		let (_, dialog) = self
			.pending
			.iter()
			.find(|(pending, _)| *pending == id)
			.ok_or_else(|| stencil_i18n::tr!("error.dialog_not_showing").into_owned())?;
		dialog.validate(id.0, answer)?;
		Ok((id, shown))
	}

	/// Whether a native dialog is still awaiting its delivered result.
	pub(crate) fn dialog_pending(&self, id: DialogId) -> bool {
		self.host_dialogs.iter().any(|(_, pending)| *pending == id)
	}

	/// Headless: answers the pending dialog `id` (the oldest when `None`)
	/// with `answer`, returning its id and result; a `save` of
	/// [`System::save_file`] writes the file.
	pub(crate) fn answer(
		&mut self,
		id: Option<u64>,
		answer: &DialogAnswer,
	) -> Result<(DialogId, DialogResult), String> {
		let at = match id {
			Some(n) => self
				.pending
				.iter()
				.position(|(p, _)| p.0 == n)
				.ok_or_else(|| stencil_i18n::tr!("error.dialog_pending_unknown_id", id = n))?,
			None if self.pending.is_empty() => {
				return Err(stencil_i18n::tr!("error.dialog_pending_missing",).into_owned());
			},
			None => 0,
		};
		let (id, dialog) = &self.pending[at];
		let result = dialog.answered(id.0, answer)?;
		let (id, _) = self.pending.remove(at);
		Ok((id, result))
	}

	/// The click on posted notification `id` (its button `action`), or why
	/// there is none.
	pub(crate) fn clicked(&self, id: &str, action: Option<&str>) -> Result<SystemEvent, String> {
		let posted = self
			.posted
			.iter()
			.find(|n| n.id == id)
			.ok_or_else(|| stencil_i18n::tr!("error.notification_missing", id = id))?;
		if let Some(action) = action
			&& !posted.actions.iter().any(|a| a.id == action)
		{
			return Err(stencil_i18n::tr!(
				"error.notification_action_missing",
				id = id,
				action = action,
			));
		}
		Ok(SystemEvent::NotificationClicked {
			id:     id.to_owned(),
			action: action.map(str::to_owned),
		})
	}

	/// Whether the app asked to register with the push service (awaiting or
	/// following `push-token`).
	pub(crate) const fn push_asked(&self) -> bool {
		self.push_asked
	}

	/// Whether `accelerator` is a registered global shortcut.
	pub(crate) fn registered(&self, accelerator: Accelerator) -> bool {
		self.want.shortcuts.contains(&accelerator)
	}

	/// Whether a share UI is shown (awaiting `share-finish`).
	pub(crate) const fn sharing(&self) -> bool {
		self.sharing.is_some()
	}

	/// The `system` control command's JSON: pending dialogs, posted
	/// notifications, push registration (whether it was asked, and the
	/// grants keys are set for, never the keys), the live surfaces shown,
	/// window and Dock state,
	/// recent documents, global
	/// shortcuts, sleep prevention, secure input, the shown share UI, the
	/// associations and whether they are registered, snapshots and the latest
	/// one-shot requests.
	pub fn json(&self) -> Value {
		let want = &self.want;
		let share = self.sharing.as_ref().map(|(data, anchor)| {
			let mut share = share_json(data);
			share["anchor"] = json!([anchor.x, anchor.y, anchor.w, anchor.h]);
			share
		});
		let associations = associations();
		json!({
			"dialogs": self.pending.iter().map(|(id, d)| d.json(*id)).collect::<Vec<_>>(),
			"haptics": {
				"capability": self.haptic_capability.name(),
				"enabled": self.haptics_enabled(),
				"pending": self.haptics.iter().map(|(id, feedback)| json!({
					"id": id.0, "feedback": feedback.name(),
				})).collect::<Vec<_>>(),
			},
			"notifications": self.posted.iter().map(notification_json).collect::<Vec<_>>(),
			"push": {
				"registering": self.push_asked,
				"keys": self.push_keys.iter().map(|key| json!({
					"grant": key.grant, "host": key.host,
				})).collect::<Vec<_>>(),
			},
			"liveActivities": {
				"available": self.live_activities(),
				"shown": self.live.iter().map(live_activity_json).collect::<Vec<_>>(),
			},
			"badge": want.badge,
			"progress": progress_json(want.progress),
			"title": want.title,
			"edited": want.edited,
			"represented": want.represented.as_deref().map(Path::to_string_lossy),
			"recent": self.recent.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
			"shortcuts": want.shortcuts.iter().map(ToString::to_string).collect::<Vec<_>>(),
			"sleep": want.sleep.map(|keep| match keep {
				KeepAwake::System => "system",
				KeepAwake::Display => "display",
			}),
			"secure_input": want.secure_input,
			"inputMonitor": want.input_monitor,
			"backgroundGrace": want.background_grace,
			"permissions": Permission::ALL
				.into_iter()
				.map(|p| (p.name().to_owned(), json!(self.permission(p))))
				.collect::<serde_json::Map<_, _>>(),
			"accent": self.accent.map(|color| color.to_rgba8().to_string()),
			"displays": self.displays.iter().map(display_json).collect::<Vec<_>>(),
			"share": share,
			"associations": {
				"registered": self.registered,
				"schemes": associations.schemes.iter().map(|s| &s.scheme).collect::<Vec<_>>(),
				"fileTypes": associations.file_types.iter().map(|t| json!({
					"name": t.name,
					"extensions": t.extensions,
				})).collect::<Vec<_>>(),
				"folders": associations.folders,
			},
			"log": self.log,
		})
	}
}

/// The truthful backend acknowledgement or explicit failure as inspection JSON.
#[cfg(native)]
fn haptic_result_json(result: &Result<HapticOutcome, HostError>) -> Value {
	match result {
		Ok(HapticOutcome::Submitted) => json!({ "status": "submitted" }),
		Err(HostError::Unsupported) => json!({ "status": "unsupported" }),
		Err(HostError::Failed(message) | HostError::Locked(message)) => {
			json!({ "status": "failed", "message": message })
		},
	}
}

/// The index of `permission` in [`Permission::ALL`] (and the arrays of
/// [`System`] that follow it).
const fn slot(permission: Permission) -> usize {
	match permission {
		Permission::Accessibility => 0,
		Permission::InputMonitoring => 1,
		Permission::FullDiskAccess => 2,
		Permission::LocalNetwork => 3,
		Permission::DeveloperTools => 4,
	}
}

/// The `system` JSON of a document without [`System`].
#[cfg(native)]
pub(crate) fn no_system_json() -> Value {
	System::default().json()
}

#[cfg(native)]
impl Dialog {
	/// The kind's JSON name.
	const fn kind(&self) -> &'static str {
		match self {
			Self::Open(_) => "open",
			Self::Save(_) => "save",
			Self::SaveFile(..) => "save-file",
			Self::Message(_) => "message",
		}
	}

	/// The scenario commands that answer it.
	fn answers(&self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Open(_) => stencil_i18n::tr!("error.dialog_open_answers"),
			Self::Save(_) | Self::SaveFile(..) => stencil_i18n::tr!("error.dialog_save_answers"),
			Self::Message(_) => stencil_i18n::tr!("error.dialog_message_answers"),
		}
	}

	/// Rejects incompatible answers without answering or writing a file.
	fn validate(&self, n: u64, answer: &DialogAnswer) -> Result<(), String> {
		match (self, answer) {
			(Self::Open(dialog), DialogAnswer::Open(files)) => {
				if files.len() > 1 && !dialog.multiple {
					return Err(stencil_i18n::tr!("error.dialog_multiple", id = n, count = files.len()));
				}
			},
			(Self::Message(message), DialogAnswer::Button { index, checked }) => {
				let count = message.buttons.len().max(1);
				if *index >= count {
					return Err(stencil_i18n::tr!(
						"error.dialog_buttons",
						id = n,
						count = count,
						index = index.to_string(),
					));
				}
				if checked.is_some() && message.checkbox.is_none() {
					return Err(stencil_i18n::tr!("error.dialog_no_checkbox", id = n));
				}
			},
			(Self::Message(message), DialogAnswer::Cancel) => {
				if message.cancel.is_none() {
					return Err(stencil_i18n::tr!("error.dialog_no_cancel", id = n));
				}
			},
			(_, DialogAnswer::Cancel)
			| (Self::Save(_) | Self::SaveFile(..), DialogAnswer::Save(_)) => {},
			(dialog, _) => {
				return Err(stencil_i18n::tr!(
					"error.dialog_answer_kind",
					id = n,
					kind = dialog.kind(),
					answers = dialog.answers(),
				));
			},
		}
		Ok(())
	}

	/// Its result for `answer` (dialog `n`), writing a [`Dialog::SaveFile`]'s
	/// contents on `save`.
	fn answered(&self, n: u64, answer: &DialogAnswer) -> Result<DialogResult, String> {
		self.validate(n, answer)?;
		Ok(match (self, answer) {
			(Self::Open(_), DialogAnswer::Open(files)) => {
				DialogResult::Open { files: files.clone(), blobs: Vec::new() }
			},
			(Self::Open(_), DialogAnswer::Cancel) => {
				DialogResult::Open { files: Vec::new(), blobs: Vec::new() }
			},
			(Self::Save(_), DialogAnswer::Save(path)) => DialogResult::Save(Some(path.clone())),
			(Self::Save(_), DialogAnswer::Cancel) => DialogResult::Save(None),
			(Self::SaveFile(_, contents), DialogAnswer::Save(path)) => DialogResult::Written(
				fs::write(path, contents)
					.map(|()| true)
					.map_err(|e| e.to_string()),
			),
			(Self::SaveFile(..), DialogAnswer::Cancel) => DialogResult::Written(Ok(false)),
			(Self::Message(message), DialogAnswer::Button { index, checked }) => {
				let initial = message.checkbox.as_ref().is_some_and(|(_, on)| *on);
				DialogResult::Message { button: *index, checked: checked.unwrap_or(initial) }
			},
			(Self::Message(message), DialogAnswer::Cancel) => {
				let button = message
					.cancel
					.ok_or_else(|| stencil_i18n::tr!("error.dialog_no_cancel", id = n))?;
				let checked = message.checkbox.as_ref().is_some_and(|(_, on)| *on);
				DialogResult::Message { button, checked }
			},
			(dialog, _) => {
				return Err(stencil_i18n::tr!(
					"error.dialog_answer_kind",
					id = n,
					kind = dialog.kind(),
					answers = dialog.answers(),
				));
			},
		})
	}

	/// Its JSON: id, kind and spec.
	fn json(&self, id: DialogId) -> Value {
		let mut value = match self {
			Self::Open(d) => json!({
				"title": d.title,
				"message": d.message,
				"button": d.button,
				"directory": d.directory.as_deref().map(Path::to_string_lossy),
				"pick": match d.pick {
					platform::Pick::Files => "files",
					platform::Pick::Directories => "directories",
					platform::Pick::Both => "both",
				},
				"source": match d.source {
					platform::PickSource::Files => "files",
					platform::PickSource::Photos => "photos",
					platform::PickSource::Camera => "camera",
				},
				"multiple": d.multiple,
				"filters": filters_json(&d.filters),
				"showHidden": d.show_hidden,
			}),
			Self::Save(d) | Self::SaveFile(d, _) => json!({
				"title": d.title,
				"message": d.message,
				"button": d.button,
				"directory": d.directory.as_deref().map(Path::to_string_lossy),
				"name": d.name,
				"filters": filters_json(&d.filters),
				"showHidden": d.show_hidden,
			}),
			Self::Message(m) => json!({
				"type": match m.kind {
					platform::MessageKind::None => "none",
					platform::MessageKind::Info => "info",
					platform::MessageKind::Question => "question",
					platform::MessageKind::Warning => "warning",
					platform::MessageKind::Error => "error",
				},
				"title": m.title,
				"message": m.message,
				"detail": m.detail,
				"buttons": m.buttons,
				"default": m.default,
				"cancel": m.cancel,
				"checkbox": m.checkbox.as_ref().map(|(label, on)| json!({ "label": label, "checked": on })),
			}),
		};
		if let Self::SaveFile(_, contents) = self {
			value["bytes"] = json!(contents.len());
		}
		value["id"] = json!(id.0);
		value["kind"] = json!(self.kind());
		value
	}
}

/// File filters as JSON.
#[cfg(native)]
fn filters_json(filters: &[platform::FileFilter]) -> Value {
	filters
		.iter()
		.map(|f| json!({ "name": f.name, "extensions": f.extensions }))
		.collect()
}

/// Preserve the request and its native error for the owning document.
fn shell_failure(call: Call, error: HostError) -> SystemEvent {
	tracing::warn!(call = call_kind(&call), %error, "the host failed a shell call");
	SystemEvent::Failed { call, error }
}

/// The kind of `call` for log lines (never its URL, path or data).
const fn call_kind(call: &Call) -> &'static str {
	match call {
		Call::OpenUrl(_) => "open_url",
		Call::OpenPath(_) => "open_path",
		Call::RevealPath(_) => "reveal_path",
		Call::TrashPath(_) => "trash_path",
		Call::Notify(_) => "notify",
		Call::RegisterShortcut(_) => "register_shortcut",
		Call::Share(_) => "share",
		Call::RegisterAssociations => "register_associations",
		Call::UnregisterAssociations => "unregister_associations",
		Call::PermissionSettings(_) => "permission_settings",
		Call::PlaySound(_) => "play_sound",
	}
}

/// A shell call's log entry.
#[cfg(native)]
fn call_json(call: &Call) -> Value {
	match call {
		Call::OpenUrl(url) => json!({ "op": "open-url", "url": url }),
		Call::OpenPath(path) => json!({ "op": "open-path", "path": path.to_string_lossy() }),
		Call::RevealPath(path) => json!({ "op": "reveal-path", "path": path.to_string_lossy() }),
		Call::TrashPath(path) => json!({ "op": "trash-path", "path": path.to_string_lossy() }),
		Call::Notify(id) => json!({ "op": "notify", "id": id }),
		Call::RegisterShortcut(accelerator) => {
			json!({ "op": "register-shortcut", "accelerator": accelerator.to_string() })
		},
		Call::Share(data) => {
			let mut entry = share_json(data);
			entry["op"] = json!("share");
			entry
		},
		Call::RegisterAssociations => json!({ "op": "register-associations" }),
		Call::UnregisterAssociations => json!({ "op": "unregister-associations" }),
		Call::PermissionSettings(permission) => {
			json!({ "op": "open-permission-settings", "permission": permission.name() })
		},
		Call::PlaySound(key) => json!({ "op": "play-sound", "key": key }),
	}
}

/// What a share carries, as JSON.
#[cfg(native)]
pub(crate) fn share_json(data: &ShareData) -> Value {
	json!({
		"title": data.title,
		"text": data.text,
		"urls": data.urls,
		"files": data.files.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
	})
}

/// A clipboard write's log entry (an image as its pixel size).
#[cfg(native)]
fn clipboard_json(data: &ClipboardData) -> Value {
	json!({
		"op": "clipboard",
		"text": data.text,
		"html": data.html,
		"image": data.image.as_ref().map(|image| [image.width, image.height]),
		"files": data.files.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
	})
}

/// A live surface as JSON, its state as the object it encodes (as text
/// when it is none).
#[cfg(native)]
fn live_activity_json(activity: &LiveActivity) -> Value {
	let state = serde_json::from_str(&activity.state).unwrap_or_else(|_| json!(activity.state));
	json!({
		"id": activity.id,
		"state": state,
		"alert": activity.alert,
		"stale_s": activity.stale_s,
	})
}

/// A notification as JSON.
#[cfg(native)]
fn notification_json(n: &Notification) -> Value {
	json!({
		"id": n.id,
		"title": n.title,
		"subtitle": n.subtitle,
		"body": n.body,
		"actions": n
			.actions
			.iter()
			.map(|a| json!({ "id": a.id, "label": a.label, "unlock": a.unlock }))
			.collect::<Vec<_>>(),
		"silent": n.silent,
		"channel": n
			.channel
			.as_ref()
			.map(|c| json!({ "id": c.id, "name": c.name, "urgent": c.urgent })),
	})
}

/// A progress indicator as JSON: `{"state":…}` plus the fraction when it
/// has one.
#[cfg(native)]
fn progress_json(progress: Progress) -> Value {
	match progress {
		Progress::None => json!({ "state": "none" }),
		Progress::Indeterminate => json!({ "state": "indeterminate" }),
		Progress::Normal(value) => json!({ "state": "normal", "value": value }),
		Progress::Error(value) => json!({ "state": "error", "value": value }),
		Progress::Paused(value) => json!({ "state": "paused", "value": value }),
	}
}

/// A display as JSON (rects as `[x, y, w, h]` in screen points).
#[cfg(native)]
fn display_json(d: &Display) -> Value {
	let rect = |r: platform::Rect| [r.x, r.y, r.w, r.h];
	json!({
		"frame": rect(d.frame),
		"workArea": rect(d.work_area),
		"scale": d.scale,
		"primary": d.primary,
	})
}

#[cfg(all(test, native))]
mod tests {
	use super::*;

	/// A dialog continuation that does nothing.
	fn ignore(_: &mut (), _: DialogResult) {}

	#[test]
	fn live_dialog_selects_newest_showing_or_requested_id_without_consuming_it() {
		let mut system = System::default();
		let first = system.save_dialog_then(SaveDialog::default(), ignore);
		let second = system.save_dialog_then(SaveDialog::default(), ignore);
		let queued = system.save_dialog_then(SaveDialog::default(), ignore);
		let hosts = [DialogId(101), DialogId(102), DialogId(103)];
		system.host_dialogs = vec![(hosts[0], first), (hosts[1], second), (hosts[2], queued)];
		let showing = |id| id != hosts[2];
		assert_eq!(
			system
				.live_dialog(None, &DialogAnswer::Cancel, showing)
				.unwrap(),
			(second, hosts[1])
		);
		assert_eq!(
			system
				.live_dialog(Some(first.0), &DialogAnswer::Cancel, showing)
				.unwrap(),
			(first, hosts[0])
		);
		assert!(
			system
				.live_dialog(Some(queued.0), &DialogAnswer::Cancel, showing)
				.is_err()
		);
		assert_eq!(system.pending.len(), 3);
		assert!(system.dialog_pending(second));
		assert_eq!(system.answer(None, &DialogAnswer::Cancel).unwrap().0, first);
	}

	#[test]
	fn live_dialog_requires_a_showing_dialog() {
		let mut system = System::default();
		let none = "dialog: no dialog is showing";
		assert_eq!(
			system
				.live_dialog(None, &DialogAnswer::Cancel, |_| true)
				.unwrap_err(),
			none
		);
		let id = system.open_dialog_then(OpenDialog::default(), ignore);
		assert_eq!(
			system
				.live_dialog(Some(id.0), &DialogAnswer::Cancel, |_| true)
				.unwrap_err(),
			none
		);
		system.host_dialogs.push((DialogId(101), id));
		assert_eq!(
			system
				.live_dialog(None, &DialogAnswer::Cancel, |_| false)
				.unwrap_err(),
			none
		);
		assert_eq!(
			system
				.live_dialog(Some(999), &DialogAnswer::Cancel, |_| true)
				.unwrap_err(),
			none
		);
	}

	#[test]
	fn live_dialog_rejects_wrong_kind_index_checkbox_and_multiple_without_dismissing() {
		let mut system = System::default();
		let save = system.save_dialog_then(SaveDialog::default(), ignore);
		let open = system.open_dialog_then(OpenDialog::default(), ignore);
		let message = system.message_box_then(
			MessageBox {
				buttons: vec!["Keep".into(), "Discard".into()],
				cancel: Some(0),
				..MessageBox::default()
			},
			ignore,
		);
		system.host_dialogs =
			vec![(DialogId(101), save), (DialogId(102), open), (DialogId(103), message)];
		for (id, answer, error) in [
			(save, DialogAnswer::Button { index: 0, checked: None }, "is a save dialog"),
			(message, DialogAnswer::Button { index: 2, checked: None }, "has 2 button(s)"),
			(message, DialogAnswer::Button { index: 0, checked: Some(true) }, "has no checkbox"),
			(open, DialogAnswer::Open(vec!["a".into(), "b".into()]), "picks one item"),
		] {
			assert!(
				system
					.live_dialog(Some(id.0), &answer, |_| true)
					.unwrap_err()
					.contains(error)
			);
			assert!(system.dialog_pending(id));
		}
		assert_eq!(system.pending.len(), 3);
		assert_eq!(system.host_dialogs.len(), 3);
		assert!(
			system
				.live_dialog(Some(message.0), &DialogAnswer::Button { index: 1, checked: None }, |_| {
					true
				},)
				.is_ok()
		);
		let single = system.message_box_then(MessageBox::default(), ignore);
		system.host_dialogs.push((DialogId(104), single));
		assert!(
			system
				.live_dialog(Some(single.0), &DialogAnswer::Button { index: 1, checked: None }, |_| {
					true
				},)
				.is_err()
		);
		assert!(
			system
				.live_dialog(Some(single.0), &DialogAnswer::Cancel, |_| true)
				.is_err()
		);
	}

	#[test]
	fn headless_haptics_wait_for_explicit_replies_and_keep_request_identity() {
		let mut system = System::default();
		let first = system.haptic(HapticFeedback::ImpactRigid);
		let second = system.haptic(HapticFeedback::Selection);
		system.settle();
		assert!(system.take_events().is_empty(), "no fake success before a reply");
		assert_eq!(
			system.json()["haptics"]["pending"],
			json!([
				{ "id": first.0, "feedback": "impact-rigid" },
				{ "id": second.0, "feedback": "selection" },
			])
		);
		assert!(
			system
				.answer_haptic(Some(999), Ok(HapticOutcome::Submitted))
				.is_err()
		);
		assert_eq!(
			system
				.answer_haptic(Some(second.0), Err(HostError::Unsupported))
				.unwrap(),
			SystemEvent::Haptic {
				id:       second,
				feedback: HapticFeedback::Selection,
				result:   Err(HostError::Unsupported),
			}
		);
		assert_eq!(
			system
				.answer_haptic(None, Err(HostError::Failed("device unavailable".into())))
				.unwrap(),
			SystemEvent::Haptic {
				id:       first,
				feedback: HapticFeedback::ImpactRigid,
				result:   Err(HostError::Failed("device unavailable".into())),
			}
		);
		assert!(
			system
				.answer_haptic(None, Ok(HapticOutcome::Submitted))
				.is_err()
		);
		let state = system.json();
		assert_eq!(state["haptics"]["pending"], json!([]));
		assert_eq!(state["log"][2]["result"]["status"], "unsupported");
		assert_eq!(state["log"][3]["simulated"], true);
	}

	#[test]
	fn app_haptic_preference_rejects_queued_requests_before_dispatch() {
		let mut system = System::default();
		let id = system.haptic(HapticFeedback::Error);
		system.set_haptics_enabled(false);
		system.settle();
		assert!(matches!(system.take_events().as_slice(), [
			SystemEvent::Haptic {
				id: rejected,
				feedback: HapticFeedback::Error,
				result: Err(HostError::Failed(_)),
			}
		] if *rejected == id));
		assert!(system.haptics.is_empty());
		system.set_haptics_enabled(true);
		let id = system.haptic(HapticFeedback::Error);
		system.settle();
		assert_eq!(
			system
				.answer_haptic(None, Ok(HapticOutcome::Submitted))
				.unwrap(),
			SystemEvent::Haptic {
				id,
				feedback: HapticFeedback::Error,
				result: Ok(HapticOutcome::Submitted),
			}
		);
	}
}
