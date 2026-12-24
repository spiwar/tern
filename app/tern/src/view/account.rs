//! The window's Stencil account ([`crate::account`]): who is signed in, and
//! the sign-in card.
//!
//! Signing in is optional: Tern works and updates itself signed out, while
//! Stencil Cloud needs an account. Only
//! desktop windows sign in ([`launch`] runs from their boot): headless
//! sessions, the web client and iOS never do, except when a scenario puts
//! the card in a state (`account …`, [`Script`]). Launch reads the saved
//! sign-in in the background ([`attach`], [`loaded`]); the first start
//! with none saved ([`first_start`]) offers signing in once, and the
//! palette's "Sign in to Stencil" ([`sign_in`]) any time after.
//!
//! While the card shows, it holds keyboard focus (Tab cycles its buttons,
//! the document's shortcuts stand down, the panes never take focus back)
//! and covers the panes against the pointer; its backdrop still moves the
//! window. Esc and the × on its corner close it ([`dismiss`]); waiting for
//! the browser, Esc cancels the sign-in ([`cancel`]).
//!
//! States ([`Phase`]): the welcome ("Sign in with Stencil"), waiting for
//! the browser (Cancel, open the page again) and failed (the message, "Try
//! again"). The account worker reads the saved sign-in and talks to the
//! network on its own thread; [`poll`] applies what it found, and a session
//! the issuer dropped signs the window out with a toast. The palette's
//! "Sign out of Stencil" and the tab bar's account avatar (`view::hosts`,
//! [`signed_in_as`]; its picture: [`picture`]) sign out ([`sign_out`]).

#[cfg(desktop)]
use std::{
	fs::{self, File},
	io,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
};

use serde_json::{Value, json};
#[cfg(native)]
use stencil_harness::{CommandError, Settle};
use stencil_kit::{Button, Chip, Dialog, DialogHandle, DotState, Kbd, StatusDot, ToastLevel};
use stencil_ui::{Document, NodeId, Sheet, sheet, ui};
use stencil_window::grammar::Grammar;
use tern_icons::Icon;

#[cfg(desktop)]
use super::services::Capability;
use super::{
	Tern,
	fixture::Fixture,
	menus, palette,
	picture::Source,
	reactive::{self, Change, Reaction},
};
#[cfg(desktop)]
use crate::account::{self, Check, Flow, SignIn, Stored, Worker};

/// The file in the state directory recording that the first start is past
/// ([`first_start`]).
#[cfg(desktop)]
const WELCOMED: &str = "welcomed";

/// What the sign-in card shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
	/// Nothing: the card is closed, signed in or not.
	#[default]
	Off,
	/// Offering to sign in (the first start, or a canceled sign-in begun
	/// from it).
	Welcome,
	/// Waiting for the browser to come back.
	Waiting,
	/// Signing in failed: the message.
	Failed(String),
}

impl Phase {
	/// Its name in `state` and scenarios.
	const fn name(&self) -> &'static str {
		match self {
			Self::Off => "off",
			Self::Welcome => "welcome",
			Self::Waiting => "waiting",
			Self::Failed(_) => "failed",
		}
	}
}

const SIGNIN: Sheet = sheet!("../../styles/signin.css");

/// The account's state and the active sign-in flow.
#[derive(Default)]
pub struct View {
	/// The open sign-in dialog.
	dialog:    Option<DialogHandle>,
	/// The window signs in (a desktop window, or a scenario said so).
	applies:   bool,
	/// A scenario put the account in its state: nothing is stored, so
	/// signing out needs no worker.
	scripted:  bool,
	/// What shows.
	phase:     Phase,
	/// Where Cancel goes back to from [`Phase::Waiting`].
	before:    Phase,
	/// Someone is signed in.
	signed_in: bool,
	/// Who (`@username`), when known: the signed-in account.
	handle:    Option<String>,
	/// That account's profile picture, when it has one.
	picture:   Option<Source>,
	/// The authorize URL of the sign-in being waited for.
	url:       Option<String>,
	/// The current sign-in's id (older sign-ins' results are ignored).
	#[cfg(desktop)]
	flow:      u64,
	/// Cancels the sign-in being waited for.
	#[cfg(desktop)]
	cancel:    Option<Arc<AtomicBool>>,
	/// The account worker, once the window can be woken.
	#[cfg(desktop)]
	worker:    Option<Worker>,
	/// The secret store, taken on the UI thread at launch.
	#[cfg(desktop)]
	secrets:   Option<stencil_secrets::Secrets>,
}

#[cfg(desktop)]
impl Drop for View {
	fn drop(&mut self) {
		// A closed window must not leave the shared worker waiting for its
		// browser.
		if let Some(cancel) = &self.cancel {
			cancel.store(true, Ordering::Relaxed);
		}
	}
}

/// Whether the sign-in card shows (the rest of the window is out of reach).
pub fn is_shown(app: &Tern) -> bool {
	app.account.phase != Phase::Off
}

/// Whether a window that signs in is signed in (the palette offers signing
/// out).
pub const fn signed_in(app: &Tern) -> bool {
	app.account.applies && app.account.signed_in
}

/// Whether a window that signs in is signed out (the palette offers
/// signing in).
pub const fn signed_out(app: &Tern) -> bool {
	app.account.applies && !app.account.signed_in
}

/// Only the launch window (or its heir) starts process-wide services.
#[cfg(desktop)]
pub(super) const fn carries_services(app: &Tern) -> bool {
	app.account.secrets.is_some()
}

/// Follow the desktop window that opened this one. A headless window
/// never has a worker, even if a scenario put its card in a signed-in state.
#[cfg(desktop)]
pub(super) fn share(owner: &Tern, app: &mut Tern) {
	if let Some(worker) = &owner.account.worker {
		app.account.worker = Some(worker.subscribe(app.wakes.bus.waker(Capability::Account)));
		app.account.applies = true;
	}
}

/// Whether a scenario signed the window in (`account signed-in`): no
/// account worker holds a session, so a recording's upload sends a stand-in
/// token (to a local clip service, `TERN_LIVE_URL`).
pub const fn scripted_in(app: &Tern) -> bool {
	app.account.scripted && signed_in(app)
}

/// Who a signed-in window is signed in as (`@username`, else the email or
/// name, else "Stencil account"): the tab bar's own avatar.
pub fn signed_in_as(app: &Tern) -> Option<&str> {
	signed_in(app).then(|| app.account.handle.as_deref().unwrap_or("Stencil account"))
}

/// The profile picture of the account a signed-in window is signed in as,
/// when it has one: the tab bar's own avatar shows it.
pub fn picture(app: &Tern) -> Option<&Source> {
	app.account.picture.as_ref().filter(|_| signed_in(app))
}

/// The picture of `account`, when it has one.
#[cfg(desktop)]
fn picture_of(account: &account::Account) -> Option<Source> {
	(!account.picture.is_empty()).then(|| Source::Url(account.picture.clone()))
}

/// The issuer host (`auth.stencil.so`) and the account's page there, which
/// "Go to Stencil" opens.
pub fn profile() -> (String, String) {
	let origin = origin();
	let host = origin
		.split_once("://")
		.map_or(origin.as_str(), |(_, rest)| rest)
		.to_owned();
	(host, format!("{origin}/settings"))
}

pub(in crate::view) fn install(app: &mut Tern) {
	let owner = app.stage.root();
	reactive::install::<View>(&mut app.ui, owner, ());
	#[cfg(desktop)]
	app.subscribe(owner, &[Capability::Account], poll);
}

#[derive(Clone, Copy)]
enum Action {
	SignIn,
	Cancel,
	Reopen,
}

impl Reaction for View {
	type Props = ();

	const PHASE: reactive::Phase = reactive::Phase::Effects;

	fn react(app: &mut Tern, _: NodeId, (): &(), _: Change) {
		let _span = tracing::trace_span!("signin_sync").entered();
		if !is_shown(app) {
			if let Some(dialog) = app.account.dialog.take() {
				dialog.close(&mut app.ui);
			}
			return;
		}
		let current = app.account.dialog.filter(|dialog| dialog.is_open(&app.ui));
		let dialog = current.unwrap_or_else(|| {
			palette::close(app);
			menus::close(app);
			let scope = app.ui.body();
			let dialog = Dialog::new(stencil_i18n::tr!("core.account_view.stencil_account"))
				.no_cancel()
				.on_close(|doc| {
					crate::view::defer(doc, |app| {
						app.account.dialog = None;
						if app.account.phase == Phase::Waiting {
							cancel(app);
						} else {
							dismiss(app);
						}
					});
				})
				.open(&mut app.ui, scope);
			app.ui
				.attach_component_sheets(dialog.layer, stencil_kit::DIALOG_HOST, &[SIGNIN]);
			app.ui.add_class(dialog.layer, "tn-signin-layer");
			app.ui.add_class(dialog.card, "tn-signin-card");
			app.ui.on_action::<Action>(dialog.body, |doc, &action| {
				crate::view::defer(doc, move |app| match action {
					Action::SignIn => sign_in(app),
					Action::Cancel => cancel(app),
					Action::Reopen => reopen(app),
				});
				true
			});
			app.account.dialog = Some(dialog);
			dialog
		});
		let issuer = issuer(app);
		let ui = &mut app.ui;
		let focus = ui.focused();
		ui.toggle_class(dialog.card, "tn-signin-waiting", app.account.phase == Phase::Waiting);
		build(ui, dialog.body, &app.account.phase, &issuer);
		// Changing phase can retire the focused action. A background render must
		// not move focus off the secondary action the user tabbed to.
		if current.is_none() || focus.is_none_or(|node| !ui.contains(node)) {
			dialog.focus_first(ui);
		}
	}
}

/// The issuer host the sign-in goes through (`auth.stencil.so`).
fn issuer(app: &Tern) -> String {
	let url = app.account.url.clone().unwrap_or_else(origin);
	let rest = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
	rest.split(['/', '?']).next().unwrap_or(rest).to_owned()
}

/// The issuer origin sign-ins go to.
fn origin() -> String {
	#[cfg(desktop)]
	{
		account::origin()
	}
	#[cfg(not(desktop))]
	{
		String::from("https://auth.stencil.so")
	}
}

/// Patches the card in place, keeping the actions of each phase together.
fn build(ui: &mut Document, body: NodeId, phase: &Phase, issuer: &str) {
	use stencil_i18n::tr;

	let (tone, icon, pill, title) = match phase {
		Phase::Off => return,
		Phase::Welcome => (
			"brand",
			Icon::Tern,
			tr!("core.account_view.welcome"),
			tr!("core.account_view.sign_in_to_stencil"),
		),
		Phase::Waiting => (
			"brand live",
			Icon::Tern,
			tr!("core.account_view.signing_in"),
			tr!("core.account_view.finish_signing_in_in_your_browser"),
		),
		Phase::Failed(_) => (
			"bad",
			Icon::Warn,
			tr!("core.account_view.not_signed_in"),
			tr!("core.account_view.couldn_t_sign_in"),
		),
	};
	ui!(patch ui, body =>
		<div class="mdl-body">
			<div class="tn-signin-head">
				<span class={format!("tn-signin-mark {tone}")} aria-hidden="true"><Icon props={icon}/></span>
				<Chip props={Chip::default().class("tn-signin-pill").label(pill)}/>
			</div>
			<h1 id="signin-title" class="tn-signin-t">{title}</h1>
			<p class="tn-signin-s">
				match phase {
					Phase::Welcome => {
						{tr!("core.account_view.tern_works_and_keeps_itself_up_to_date_without")}
					},
					Phase::Waiting => {
						{tr!("core.account_view.tern_opened_issuer_in_your_browser_approve_tern_there", issuer = issuer)}
					},
					Phase::Failed(_) => {
						{tr!("core.account_view.tern_couldn_t_finish_signing_you_in_to_stencil")}
					},
					Phase::Off => {},
				}
			</p>
			match phase {
				Phase::Welcome => {
					<div class="tn-signin-acts">
						<Button accent icon={Some(Icon::LogIn)} label={tr!("core.account_view.sign_in_with_stencil")}
							on:click={Action::SignIn}/>
					</div>
				},
				Phase::Waiting => {
					<div class="tn-signin-wait" role="status">
						<StatusDot props={StatusDot::new(DotState::Live)}/>
						{tr!("core.account_view.waiting_for_your_browser")}
					</div>
					<div class="tn-signin-acts">
						<button class="btn" on:click={Action::Cancel}>{tr!("core.account_view.cancel")}<Kbd key="esc"/></button>
					</div>
					<div class="tn-signin-alt">
						{tr!("core.account_view.browser_didn_t_open")}
						<button class="tn-signin-link" title={tr!("core.account_view.open_the_sign_in_page_again")}
							on:click={Action::Reopen}>{tr!("core.account_view.open_the_page_again")}<i:open/></button>
					</div>
				},
				Phase::Failed(message) => {
					<div class="tn-signin-err">{message.as_str()}</div>
					<div class="tn-signin-acts">
						<Button accent icon={Some(Icon::LogIn)} label={tr!("core.account_view.try_again")}
							on:click={Action::SignIn}/>
					</div>
				},
				Phase::Off => {},
			}
			<div class="tn-signin-by">
				{tr!("core.account_view.stencil_account")}<span class="sep" aria-hidden="true">"·"</span><span class="host">{issuer}</span>
			</div>
		</div>
	);
}

/// Starts a sign-in: listens on the loopback, opens the authorize page in
/// the browser and waits there.
pub fn sign_in(app: &mut Tern) {
	#[cfg(desktop)]
	start(app);
	#[cfg(not(desktop))]
	{
		app.account.phase = Phase::Failed(
			stencil_i18n::tr!("core.account_view.signing_in_needs_tern_for_the_desktop").into_owned(),
		);
	}
	app.render();
}

/// [`sign_in`] on the desktop.
#[cfg(desktop)]
fn start(app: &mut Tern) {
	let _span = tracing::debug_span!("sign_in").entered();
	tracing::debug!("account sign in starting");
	stop_waiting(app);
	let Some(worker) = &app.account.worker else {
		app.account.phase = Phase::Failed(
			stencil_i18n::tr!("core.account_view.tern_isn_t_ready_to_sign_in_yet_try").into_owned(),
		);
		return;
	};
	app.account.flow += 1;
	match Flow::start(app.account.flow, &account::origin()) {
		Ok(flow) => {
			let url = flow.url().to_owned();
			app.account.cancel = Some(flow.canceller());
			worker.sign_in(flow);
			app.system.open_url(url.clone());
			app.account.url = Some(url);
			// Trying again after a failure goes back where that sign-in began.
			if !matches!(app.account.phase, Phase::Failed(_) | Phase::Waiting) {
				app.account.before = app.account.phase.clone();
			}
			app.account.phase = Phase::Waiting;
		},
		Err(e) => {
			tracing::warn!(error = %e, "cannot listen for account sign in");
			app.account.phase = Phase::Failed(stencil_i18n::tr!(
				"core.account_view.tern_couldn_t_listen_for_the_browser_on_127",
				e = stencil_i18n::Arg::display(&e)
			));
		},
	}
}

/// Gives up the sign-in being waited for, if any.
fn stop_waiting(app: &mut Tern) {
	#[cfg(desktop)]
	if let Some(cancel) = app.account.cancel.take() {
		cancel.store(true, Ordering::Relaxed);
	}
	app.account.url = None;
}

/// Cancels the sign-in being waited for: back to where it started (the
/// card closes when that was the palette).
pub fn cancel(app: &mut Tern) {
	stop_waiting(app);
	app.account.phase = std::mem::take(&mut app.account.before);
	app.render();
}

/// Closes the card (its ×, Esc), signed out.
fn dismiss(app: &mut Tern) {
	app.account.before = Phase::Off;
	app.account.phase = Phase::Off;
	app.render();
}

/// Opens the authorize page of the sign-in being waited for again.
fn reopen(app: &mut Tern) {
	if let Some(url) = app.account.url.clone() {
		app.system.open_url(url);
	}
}

/// Asks the worker to sign out. The account remains visible until its
/// stored session was deleted; revocation afterward is best effort. An
/// account a scenario signed in signs out at once.
pub fn sign_out(app: &mut Tern) {
	tracing::debug!("account sign out requested");
	if !signed_in(app) {
		return;
	}
	#[cfg(desktop)]
	if let Some(worker) = &app.account.worker {
		if let Err(error) = worker.sign_out() {
			sign_out_finished(app, Err(error));
			app.render();
		}
		return;
	}
	let outcome = if app.account.scripted {
		Ok(())
	} else {
		Err(stencil_i18n::tr!("core.account_view.the_account_worker_is_not_running").into_owned())
	};
	sign_out_finished(app, outcome);
	app.render();
}

/// Applies an explicit sign-out's deletion result, not a network check.
fn sign_out_finished(app: &mut Tern, outcome: Result<(), String>) {
	match outcome {
		Ok(()) => {
			app.account.signed_in = false;
			app.account.handle = None;
			app.account.picture = None;
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Info,
				&stencil_i18n::tr!("core.account_view.signed_out_of_stencil"),
				"",
			);
		},
		Err(error) => {
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Error,
				&stencil_i18n::tr!("core.account_view.couldn_t_sign_out_of_stencil"),
				&error,
			);
		},
	}
}

/// A desktop window's launch: it signs in, once the account worker read
/// the stored session ([`attach`], [`loaded`]); the store may first ask to
/// unlock its keyring, which must not hold up the window.
#[cfg(desktop)]
pub fn launch(app: &mut Tern) {
	app.account.applies = true;
	app.account.secrets = Some(stencil_secrets::secrets());
}

/// Starts the account worker once the window can be woken, reading the
/// stored session first.
#[cfg(desktop)]
pub fn attach(app: &mut Tern, wake: stencil_thread::Wake) {
	let acct = &mut app.account;
	if !acct.applies || acct.worker.is_some() {
		return;
	}
	let Some(secrets) = acct.secrets.clone() else {
		return;
	};
	match Worker::start(secrets, wake) {
		Ok(worker) => {
			worker.load();
			acct.worker = Some(worker);
		},
		Err(e) => tracing::error!(error = %e, "cannot start account worker"),
	}
}

/// Applies the stored session the worker read: one with a token signs the
/// window in (refreshed in the background once a day old). None (or one
/// without a token, an older Tern's) on the first start offers signing in,
/// unless a sign-in already began. A store that
/// would not hand it over (a keyring left locked) leaves the window signed
/// out, and the first start for a later launch.
#[cfg(desktop)]
fn loaded(app: &mut Tern, read: Result<Option<Stored>, String>) {
	// A saved sign-in, or none, puts the first start behind. The welcome
	// card must not cover the session recovery controls.
	let first = read.is_ok() && !super::update::recovering(app) && first_start();
	let acct = &mut app.account;
	match read {
		Ok(Some(stored)) if stored.refresh_token.is_some() => {
			acct.handle = stored.account.handle();
			acct.picture = picture_of(&stored.account);
			acct.signed_in = true;
			if stored.is_stale(account::now())
				&& let Some(worker) = &acct.worker
			{
				worker.check();
			}
		},
		Ok(_) => {
			if first && acct.phase == Phase::Off {
				acct.phase = Phase::Welcome;
			}
		},
		Err(e) => tracing::warn!(error = %e, "cannot read saved sign in"),
	}
}

/// Records Tern's first start (`welcomed` in the state directory): whether
/// this is it. Concurrent launches agree on one; a state directory Tern
/// can't write counts as past it, so the card never offers itself at every
/// launch.
#[cfg(desktop)]
fn first_start() -> bool {
	let Some(dir) = crate::daemon::state_dir() else {
		return false;
	};
	let path = dir.join(WELCOMED);
	match fs::create_dir_all(&dir).and_then(|()| File::create_new(&path)) {
		Ok(_) => true,
		Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
		Err(e) => {
			tracing::warn!(path = %path.display(), error = %e, "cannot record first start");
			false
		},
	}
}

/// How other threads (the updater) get access tokens for Stencil services:
/// `None` until the account worker runs, and in windows that never sign in.
#[cfg(desktop)]
pub fn access(app: &Tern) -> Option<account::Access> {
	app.account.worker.as_ref().map(Worker::access)
}

/// Applies what the account worker found.
#[cfg(desktop)]
pub fn poll(app: &mut Tern) {
	let events = app.account.worker.as_ref().map_or_default(Worker::poll);
	if events.is_empty() {
		return;
	}
	for event in events {
		match event {
			// A check only speaks for the session it checked: one signed
			// out meanwhile stays so.
			account::Event::Checked(check) if app.account.signed_in => match check {
				Check::Refreshed(account) => {
					app.account.handle = account.handle();
					app.account.picture = picture_of(&account);
				},
				Check::SignedOut => {
					app.account.signed_in = false;
					app.account.handle = None;
					app.account.picture = None;
					stencil_kit::toast_level(
						&mut app.ui,
						ToastLevel::Info,
						&stencil_i18n::tr!("core.account_view.signed_out_of_stencil"),
						&stencil_i18n::tr!("core.account_view.sign_in_again_from_the_palette"),
					);
				},
				Check::Unreachable(_) => {
					tracing::warn!("cannot check account session; kept");
				},
			},
			account::Event::Loaded(read) => loaded(app, read),
			account::Event::Shared(account) => {
				stop_waiting(app);
				app.account.phase = Phase::Off;
				app.account.signed_in = account.is_some();
				app.account.handle = account.as_ref().and_then(account::Account::handle);
				app.account.picture = account.as_ref().and_then(picture_of);
			},
			account::Event::SignedOut(outcome) => sign_out_finished(app, outcome),
			account::Event::SignIn { flow, outcome } if flow == app.account.flow => {
				finished(app, outcome);
			},
			account::Event::Checked(_) | account::Event::SignIn { .. } => {},
		}
	}
	app.render();
}

/// Applies how the current sign-in ended.
#[cfg(desktop)]
fn finished(app: &mut Tern, outcome: SignIn) {
	tracing::debug!(
		kind = match &outcome {
			SignIn::Canceled => "canceled",
			SignIn::SignedIn { .. } => "signed_in",
			SignIn::Failed(_) => "failed",
			SignIn::TimedOut => "timed_out",
		},
		"account sign in finished"
	);
	let phase = match outcome {
		// Another window's sign-in took over; canceling here already went back.
		SignIn::Canceled if app.account.cancel.is_some() => std::mem::take(&mut app.account.before),
		SignIn::Canceled => return,
		SignIn::SignedIn { account, saved } => {
			app.account.signed_in = true;
			app.account.handle = account.handle();
			app.account.picture = picture_of(&account);
			let who = app.account.handle.clone().unwrap_or_default();
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Info,
				&stencil_i18n::tr!("core.account_view.signed_in_to_stencil"),
				&who,
			);
			if let Some(error) = saved {
				tracing::warn!(error = %error, "cannot store account sign in");
				stencil_kit::toast_level(
					&mut app.ui,
					ToastLevel::Error,
					&stencil_i18n::tr!("core.account_view.tern_couldn_t_keep_you_signed_in"),
					&error,
				);
			}
			Phase::Off
		},
		SignIn::Failed(message) => Phase::Failed(message),
		SignIn::TimedOut => Phase::Failed(
			stencil_i18n::tr!("core.account_view.the_browser_didn_t_come_back_within_10_minutes")
				.into_owned(),
		),
	};
	app.account.cancel = None;
	app.account.url = None;
	app.account.phase = phase;
}

/// The account and its card for `state`.
pub fn state(app: &Tern) -> Value {
	let error = match &app.account.phase {
		Phase::Failed(message) => Some(message.clone()),
		_ => None,
	};
	json!({
		"applies": app.account.applies,
		"phase": app.account.phase.name(),
		"signed_in": app.account.signed_in,
		"handle": app.account.handle,
		"error": error,
	})
}

#[cfg(all(test, desktop))]
#[test]
fn a_second_window_can_use_the_saved_account_after_the_first_closes() {
	use std::time::Duration;

	use stencil_thread::Wake;

	let window = || {
		Tern::new(crate::session::Session::new(
			crate::settings::Settings::default(),
			std::env::temp_dir(),
			true,
		))
	};
	stencil_secrets::boot(stencil_window::Mode::Headless);
	let mut first = window();
	let mut second = window();
	let mut third = window();
	let stored = Stored {
		refresh_token: Some("test-refresh".into()),
		account:       account::Account { username: "ada".into(), ..Default::default() },
		checked:       account::now(),
		claims:        account::CLAIMS,
	};
	stored.save(&stencil_secrets::secrets()).expect("save");
	launch(&mut first);
	attach(&mut first, Wake::Noop);
	let follow = |owner: &Tern, other: &mut Tern| {
		let ready = other.wakes.bus.listen(&[Capability::Account]);
		// A newly mounted consumer can have an initial notification.
		let _ = ready.try_recv();
		share(owner, other);
		ready.recv_timeout(Duration::from_secs(5)).expect("account");
		poll(other);
		assert_eq!(signed_in_as(other), Some("@ada"));
		assert!(access(other).is_some());
		assert!(!carries_services(other));
	};
	follow(&first, &mut second);
	drop(first);
	follow(&second, &mut third);
}

/// The `account` world command: puts the account and its sign-in card in
/// a state (as if this were a desktop window), without the network.
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Script {
	/// Shows the first start's sign-in card, signed out.
	#[op("account welcome")]
	Welcome,
	/// Signs out with the card closed: the palette offers signing in.
	#[op("account signed-out")]
	SignedOut,
	/// Shows the sign-in card waiting for the browser's sign-in.
	#[op("account waiting")]
	Waiting,
	/// Shows the sign-in card failed with the message.
	#[op("account failed {message}")]
	Failed(String),
	/// Signs in as the username (`ada` when not given), with the picture
	/// file as its avatar.
	///
	/// The card closes; the palette offers signing out and the tab bar's
	/// avatar shows the picture (it settles once the picture loaded).
	#[op("account signed-in [{name}] [picture {picture}]")]
	SignedIn {
		/// Who (`ada` when not given).
		name:    Option<String>,
		/// The account's picture: a local image.
		picture: Option<Fixture>,
	},
}

impl Script {
	/// Puts the account in the state and settles.
	///
	/// # Errors
	/// None: every state applies.
	#[cfg(native)]
	pub fn run(&self, app: &mut Tern) -> Result<Settle<Tern>, CommandError> {
		stop_waiting(app);
		let acct = &mut app.account;
		acct.applies = true;
		acct.scripted = true;
		let handle = |name: &Option<String>| {
			name
				.as_ref()
				.map(|n| format!("@{}", n.trim_start_matches('@')))
		};
		match self {
			Self::Welcome | Self::SignedOut => {
				acct.signed_in = false;
				acct.handle = None;
				acct.picture = None;
				acct.before = Phase::Off;
				acct.phase = if *self == Self::Welcome {
					Phase::Welcome
				} else {
					Phase::Off
				};
			},
			Self::Waiting => {
				acct.signed_in = false;
				acct.url = Some(format!("{}/oauth/authorize?client_id=tern", origin()));
				acct.before = Phase::Welcome;
				acct.phase = Phase::Waiting;
			},
			Self::Failed(message) => {
				acct.signed_in = false;
				acct.phase = Phase::Failed(message.clone());
			},
			Self::SignedIn { name, picture } => {
				acct.signed_in = true;
				acct.handle = handle(name).or_else(|| Some(String::from("@ada")));
				acct.picture = picture
					.as_ref()
					.map(|file| Source::File(file.path().to_owned()));
				acct.phase = Phase::Off;
			},
		}
		app.render();
		Ok(Settle::Until { done: super::picture::settled, then: 450.0 })
	}
}
