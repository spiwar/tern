//! The Stencil account a desktop Tern may sign in with.
//!
//! OAuth 2.0 authorization code + PKCE against `auth.stencil.so` (or
//! [`AUTH_URL_ENV`]), the session kept in the system's secret store, and
//! the worker thread that talks to the network. No DOM: the window's
//! account (`view::account`) drives it and shows what it reports.
//!
//! Sign-in ([`Flow`]): a listener on `127.0.0.1:0` is the redirect URI; the
//! browser opens the authorize URL (a random PKCE verifier and `state`),
//! the account's owner approves, and the browser comes back to
//! `GET /callback?code=…&state=…`. The worker checks `state`, trades the
//! code for tokens, keeps the refresh token and the `id_token`'s claims
//! ([`Stored`]) and answers the browser with a small page. A refused
//! sign-in (`error=access_denied`: the owner said no) fails like any other
//! error, with the issuer's message. Anything else on the listener (a
//! favicon) gets a 404 and the wait goes on, for [`SIGN_IN_TIMEOUT`] or
//! until canceled.
//!
//! The session ([`Stored`]): one JSON blob under [`SECRET_ACCOUNT`] with
//! the refresh token, the account's claims and when it last checked out.
//! A window reads it on the worker ([`Worker::load`]), as the system may
//! first ask to unlock the keyring holding it, and a keyring left locked
//! is an error rather than no session.
//! Launch refreshes it in the background once it is [`CHECK_EVERY`] old
//! ([`Worker::check`]): refresh tokens rotate and are single-use, so the
//! new one is stored before another exchange. If saving fails, the worker
//! retains it and its exclusive session lock, retrying the save while idle
//! until saving succeeds;
//! unavailable or busy locks are transient failures, never unlocked
//! exchanges. `invalid_grant` or `access_denied` deletes the blob (as does
//! a blob without a refresh token, which an older Tern left), and network
//! or server errors keep the session (offline never locks anyone out) until
//! the next launch.
//!
//! Stencil services (Stencil Cloud, the relay) take an access token:
//! [`Access::token`] asks the worker for one, which it gets by the same
//! refresh (reporting its [`Check`] like a launch check). The build
//! service (`build.stencil.so`) needs none: the updater sends one only
//! when signed in, to attribute its check ([`crate::update`]). Windows in
//! one process share a worker. Processes share the stored session, and the
//! issuer revokes the whole grant when a refresh token is spent twice, so each
//! refresh (and each sign-in or sign-out) runs under an exclusive lock
//! file beside the settings and reloads the session under it.
//!
//! The session daemon serves the same session's access tokens to the
//! programs in its panes (omp, through its `stencil` op) with a guest
//! worker ([`Worker::guest`]): it refreshes under the same lock and saves
//! each rotation as a window does, but never deletes or downgrades the
//! session when the issuer refuses it (a background process may run with
//! another issuer or secret store than the window that signed in; that
//! window's own checks end the session), and it hands out the last token it
//! got again while that has [`REUSE_FOR`] left and the stored session is
//! still its account's. The refresh token never leaves Tern.

use std::{
	fmt::Write as _,
	fs::{self, File},
	io::{self, Read, Write as _},
	net::{Ipv4Addr, TcpListener, TcpStream},
	path::PathBuf,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use flume::{Receiver, Sender};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use stencil_encoding::base64::{Engine as _, URL_SAFE_NO_PAD};
use stencil_secrets::Secrets;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

mod tcp;

/// Environment variable naming another issuer origin (a local auth server
/// in development: `TERN_AUTH_URL=http://127.0.0.1:8080 just tern`).
pub const AUTH_URL_ENV: &str = "TERN_AUTH_URL";

/// The issuer origin when [`AUTH_URL_ENV`] is unset.
pub const DEFAULT_ORIGIN: &str = "https://auth.stencil.so";

/// Tern's OAuth client id (a public client: no secret, PKCE required).
pub const CLIENT_ID: &str = "tern";

/// The scopes Tern asks for, space-separated.
pub const SCOPE: &str = "openid profile email offline_access";

/// The secret store account holding the [`Stored`] blob.
pub const SECRET_ACCOUNT: &str = "stencil-account";

/// How long a sign-in waits for the browser (the authorize request lives
/// as long).
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_mins(10);

/// Past this age a launch refreshes the session in the background.
pub const CHECK_EVERY: Duration = Duration::from_hours(24);

/// How long an access token a guest worker hands out again
/// ([`Worker::guest`]) has left at least; one closer to expiry is replaced
/// by a refresh. Above the margin omp asks again at, so a token it gets is
/// never one it would replace at once.
const REUSE_FOR: Duration = Duration::from_mins(10);

/// How often an idle worker retries saving credentials it already rotated.
/// This never exchanges another token or performs a network request.
const PERSIST_RETRY: Duration = Duration::from_secs(5);

/// The `id_token` claims a stored [`Account`] carries; a session stored with
/// fewer is refreshed at the next launch. 1: `picture`.
pub const CLAIMS: u32 = 1;

/// Each HTTP request's budget (connecting within 10 s of it).
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a browser gets to send its request line and headers.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest request head the loopback reads.
const MAX_REQUEST: usize = 16 * 1024;

/// How often the waiting listener looks at the clock and the cancel flag.
const ACCEPT_POLL: Duration = Duration::from_millis(100);

/// The lock file beside the settings that serializes session changes
/// across Tern's processes.
const LOCK_FILE: &str = "account.lock";

/// The issuer origin: [`AUTH_URL_ENV`] when set, else [`DEFAULT_ORIGIN`];
/// without a trailing slash.
pub fn origin() -> String {
	std::env::var(AUTH_URL_ENV)
		.ok()
		.map(|v| v.trim().trim_end_matches('/').to_owned())
		.filter(|v| !v.is_empty())
		.unwrap_or_else(|| DEFAULT_ORIGIN.to_owned())
}

/// Who is signed in: the `id_token`'s claims.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
	/// The account's stable id (`sub`).
	pub sub:      String,
	/// `preferred_username`.
	#[serde(default)]
	pub username: String,
	/// Display name.
	#[serde(default)]
	pub name:     String,
	/// Email address.
	#[serde(default)]
	pub email:    String,
	/// The profile picture's absolute URL (`picture`), empty without one.
	#[serde(default)]
	pub picture:  String,
}

impl Account {
	/// What to call the account: `@username`, else the email, else the name.
	pub fn handle(&self) -> Option<String> {
		if !self.username.is_empty() {
			Some(format!("@{}", self.username))
		} else if !self.email.is_empty() {
			Some(self.email.clone())
		} else if !self.name.is_empty() {
			Some(self.name.clone())
		} else {
			None
		}
	}
}

/// The session in the secret store: the refresh token, the account and
/// when the issuer last vouched for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
	/// The current refresh token; a blob without one (an older Tern's)
	/// reads as signed out.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub refresh_token: Option<String>,
	/// Who.
	#[serde(flatten)]
	pub account:       Account,
	/// Unix seconds of the last successful sign-in or refresh.
	pub checked:       u64,
	/// The [`CLAIMS`] its account was read with (0: stored before them).
	#[serde(default)]
	pub claims:        u32,
}

impl Stored {
	/// The stored session, `None` when there is none.
	///
	/// # Errors
	/// The secret store is unavailable or locked, or the stored blob does not
	/// decode (it is left in place).
	pub fn load(secrets: &Secrets) -> Result<Option<Self>, String> {
		let Some(bytes) = secrets.get(SECRET_ACCOUNT).map_err(|e| e.to_string())? else {
			return Ok(None);
		};
		serde_json::from_slice(&bytes).map(Some).map_err(|error| {
			tracing::warn!(
				line = error.line(),
				column = error.column(),
				"cannot decode stored account session"
			);
			stencil_i18n::tr!(
				"core.account.cannot_read_the_account_session_error",
				error = stencil_i18n::Arg::display(&error)
			)
		})
	}

	/// Replaces the stored session with this one.
	///
	/// # Errors
	/// The secret store refused (locked, or the blob is too large: Windows
	/// keeps at most 2560 bytes).
	pub fn save(&self, secrets: &Secrets) -> Result<(), String> {
		let json = serde_json::to_vec(self).map_err(|e| e.to_string())?;
		secrets
			.set(SECRET_ACCOUNT, &json)
			.map_err(|e| e.to_string())
	}

	/// Deletes the stored session.
	///
	/// # Errors
	/// The secret store is unavailable or locked.
	pub fn delete(secrets: &Secrets) -> Result<(), String> {
		secrets
			.delete(SECRET_ACCOUNT)
			.map(drop)
			.map_err(|e| e.to_string())
	}

	/// Whether a launch at `now` (Unix seconds) should refresh it: its
	/// account lacks claims this Tern keeps ([`CLAIMS`]), or it was last
	/// checked more than [`CHECK_EVERY`] ago, or in the future (the clock
	/// moved back).
	pub const fn is_stale(&self, now: u64) -> bool {
		self.claims < CLAIMS || now < self.checked || now - self.checked > CHECK_EVERY.as_secs()
	}
}

/// The clock in Unix seconds.
pub fn now() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or_default(|d| d.as_secs())
}

// ------------------------------------------------------------------ tokens

/// What the token endpoint answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tokens {
	/// The access token Stencil services take as a bearer.
	pub access_token:  Option<String>,
	/// How many seconds the access token lasts (`expires_in`).
	pub expires_in:    Option<u64>,
	/// The new refresh token (rotated on every refresh).
	pub refresh_token: Option<String>,
	/// The claims of the `id_token`, when one came.
	pub account:       Option<Account>,
}

/// A failed token request, by what it means for the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenError {
	/// `invalid_grant` or `access_denied`: the token or code expired, was
	/// revoked or refused, or is unknown: signed out.
	Invalid(String),
	/// The network, the server or anything unexpected: try again later.
	Transient(String),
}

impl TokenError {
	/// The message to show.
	pub fn message(&self) -> &str {
		match self {
			Self::Invalid(m) | Self::Transient(m) => m,
		}
	}
}

/// Classifies a failed token response by its status and OAuth error body
/// (`{"error", "error_description"}`).
pub fn classify(status: u16, body: &[u8]) -> TokenError {
	let json: Option<Value> = serde_json::from_slice(body).ok();
	let field = |key: &str| {
		json
			.as_ref()
			.and_then(|j| j.get(key))
			.and_then(Value::as_str)
			.map(str::to_owned)
	};
	let error = field("error").unwrap_or_default();
	let message = field("error_description")
		.filter(|d| !d.is_empty())
		.unwrap_or_else(|| {
			if error.is_empty() {
				stencil_i18n::tr!(
					"core.account.the_sign_in_server_answered_status",
					status = stencil_i18n::Arg::display(&status)
				)
			} else {
				stencil_i18n::tr!(
					"core.account.the_sign_in_server_answered_status_error",
					status = stencil_i18n::Arg::display(&status),
					error = stencil_i18n::Arg::display(&error)
				)
			}
		});
	match error.as_str() {
		"access_denied" | "invalid_grant" => TokenError::Invalid(message),
		_ => TokenError::Transient(message),
	}
}

/// The claims of an `id_token` (a JWT), read from its payload without
/// checking the signature: it came straight from the token endpoint.
///
/// # Errors
/// Not a JWT, or its payload is not JSON with a `sub`.
pub fn claims(id_token: &str) -> Result<Account, String> {
	let payload = id_token
		.split('.')
		.nth(1)
		.ok_or_else(|| stencil_i18n::tr!("core.account.the_id_token_is_not_a_jwt").into_owned())?;
	let bytes = URL_SAFE_NO_PAD
		.decode(payload.trim_end_matches('='))
		.map_err(|e| {
			stencil_i18n::tr!(
				"core.account.the_id_token_s_payload_is_not_base64url_e",
				e = stencil_i18n::Arg::display(&e)
			)
		})?;
	let json: Value = serde_json::from_slice(&bytes).map_err(|e| {
		stencil_i18n::tr!(
			"core.account.the_id_token_s_payload_is_not_json_e",
			e = stencil_i18n::Arg::display(&e)
		)
	})?;
	let text = |key: &str| {
		json
			.get(key)
			.and_then(Value::as_str)
			.unwrap_or_default()
			.to_owned()
	};
	let sub = text("sub");
	if sub.is_empty() {
		return Err(stencil_i18n::tr!("core.account.the_id_token_names_no_account_sub").into_owned());
	}
	Ok(Account {
		sub,
		username: text("preferred_username"),
		name: text("name"),
		email: text("email"),
		picture: text("picture"),
	})
}

/// The HTTP agent for Stencil (the issuer, the updater): rustls with the
/// platform's trust store, connecting within 10 s, non-2xx statuses as
/// responses, redirects not followed, over TCP connections that read an
/// answer the server reset after rather than fail ([`tcp`]). `total`
/// bounds each request, headers and body (`None`: only the body, within an
/// hour: a download).
pub(crate) fn http_agent(total: Option<Duration>) -> ureq::Agent {
	let tls = TlsConfig::builder()
		.provider(TlsProvider::Rustls)
		.root_certs(RootCerts::PlatformVerifier)
		.build();
	let config = ureq::Agent::config_builder()
		.tls_config(tls)
		.timeout_global(total)
		.timeout_connect(Some(Duration::from_secs(10)))
		.timeout_recv_response(Some(HTTP_TIMEOUT))
		.timeout_recv_body(total.is_none().then_some(Duration::from_hours(1)))
		.http_status_as_error(false)
		.max_redirects(0)
		.user_agent(format!("Tern/{}", crate::VERSION))
		.build();
	ureq::Agent::with_parts(config, tcp::connector(), stencil_thread::ureq::Resolver)
}

/// Posts `form` to `{origin}{path}`: the status and body.
fn post(origin: &str, path: &str, form: &[(&str, &str)]) -> Result<(u16, Vec<u8>), String> {
	let _span = tracing::debug_span!("account_http").entered();
	let body = form
		.iter()
		.map(|(k, v)| format!("{}={}", encode(k), encode(v)))
		.collect::<Vec<_>>()
		.join("&");
	let mut response = http_agent(Some(HTTP_TIMEOUT))
		.post(format!("{origin}{path}"))
		.header("Content-Type", stencil_filetype::mime::APPLICATION_X_WWW_FORM_URLENCODED)
		.header("Accept", stencil_filetype::mime::APPLICATION_JSON)
		.send(body)
		.map_err(|e| {
			stencil_i18n::tr!(
				"core.account.could_not_reach_origin_e",
				origin = origin,
				e = stencil_i18n::Arg::display(&e)
			)
		})?;
	let status = response.status().as_u16();
	tracing::debug!(status, "account request answered");
	let bytes = response.body_mut().read_to_vec().map_err(|e| {
		stencil_i18n::tr!(
			"core.account.could_not_read_the_answer_from_origin_e",
			origin = origin,
			e = stencil_i18n::Arg::display(&e)
		)
	})?;
	Ok((status, bytes))
}

/// Posts a token request: the tokens, or what the failure means.
fn token_request(origin: &str, form: &[(&str, &str)]) -> Result<Tokens, TokenError> {
	let (status, body) = post(origin, "/oauth/token", form).map_err(TokenError::Transient)?;
	if !(200..300).contains(&status) {
		return Err(classify(status, &body));
	}
	tokens(&body)
}

/// The tokens of a successful token response.
fn tokens(body: &[u8]) -> Result<Tokens, TokenError> {
	let json: Value = serde_json::from_slice(body).map_err(|e| {
		TokenError::Transient(stencil_i18n::tr!(
			"core.account.the_token_answer_is_not_json_e",
			e = stencil_i18n::Arg::display(&e)
		))
	})?;
	let text = |key: &str| {
		json
			.get(key)
			.and_then(Value::as_str)
			.filter(|t| !t.is_empty())
			.map(str::to_owned)
	};
	let account = match text("id_token") {
		Some(token) => Some(claims(&token).map_err(TokenError::Transient)?),
		None => None,
	};
	Ok(Tokens {
		access_token: text("access_token"),
		expires_in: json.get("expires_in").and_then(Value::as_u64),
		refresh_token: text("refresh_token"),
		account,
	})
}

/// Trades an authorization `code` for tokens.
///
/// # Errors
/// See [`TokenError`].
pub fn exchange(
	origin: &str,
	code: &str,
	redirect: &str,
	verifier: &str,
) -> Result<Tokens, TokenError> {
	token_request(origin, &[
		("grant_type", "authorization_code"),
		("code", code),
		("redirect_uri", redirect),
		("code_verifier", verifier),
		("client_id", CLIENT_ID),
	])
}

/// Trades a refresh token for new tokens (the old one is spent).
///
/// # Errors
/// See [`TokenError`].
pub fn refresh(origin: &str, refresh_token: &str) -> Result<Tokens, TokenError> {
	token_request(origin, &[
		("grant_type", "refresh_token"),
		("refresh_token", refresh_token),
		("client_id", CLIENT_ID),
	])
}

/// Revokes a refresh token (best effort: the answer is ignored).
pub fn revoke(origin: &str, refresh_token: &str) {
	if post(origin, "/oauth/revoke", &[("token", refresh_token), ("client_id", CLIENT_ID)]).is_err()
	{
		tracing::warn!("account revocation unavailable");
	}
}

// ----------------------------------------------------------------- sign-in

/// `n` random bytes as base64url without padding.
fn random(n: usize) -> io::Result<String> {
	let mut bytes = vec![0; n];
	getrandom::fill(&mut bytes).map_err(io::Error::other)?;
	Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// The S256 PKCE challenge of `verifier`.
pub fn challenge(verifier: &str) -> String {
	URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// The authorize URL at `origin` for these parameters.
pub fn authorize_url(origin: &str, redirect: &str, state: &str, challenge: &str) -> String {
	format!(
		"{origin}/oauth/authorize?response_type=code&client_id={CLIENT_ID}&redirect_uri={}&scope={}&\
		 state={}&code_challenge={}&code_challenge_method=S256",
		encode(redirect),
		encode(SCOPE),
		encode(state),
		encode(challenge),
	)
}

/// One sign-in: the loopback listener and the secrets the callback must
/// match.
#[derive(Debug)]
pub struct Flow {
	/// Which sign-in this is (events name it).
	pub id:   u64,
	/// The issuer origin.
	origin:   String,
	/// The loopback listener (non-blocking).
	listener: TcpListener,
	/// `http://127.0.0.1:<port>/callback`.
	redirect: String,
	/// The PKCE verifier.
	verifier: String,
	/// The `state` the callback must carry.
	state:    String,
	/// The authorize URL the browser opens.
	url:      String,
	/// Set to give up waiting.
	cancel:   Arc<AtomicBool>,
}

impl Flow {
	/// Listens on `127.0.0.1:0` and makes the verifier, `state` and the
	/// authorize URL for sign-in `id` at `origin`.
	///
	/// # Errors
	/// No loopback port, or no randomness.
	pub fn start(id: u64, origin: &str) -> io::Result<Self> {
		tracing::info!(id, "sign-in started");
		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
		listener.set_nonblocking(true)?;
		let port = listener.local_addr()?.port();
		let redirect = format!("http://127.0.0.1:{port}/callback");
		let verifier = random(32)?;
		let state = random(16)?;
		let url = authorize_url(origin, &redirect, &state, &challenge(&verifier));
		Ok(Self {
			id,
			origin: origin.to_owned(),
			listener,
			redirect,
			verifier,
			state,
			url,
			cancel: Arc::default(),
		})
	}

	/// The authorize URL to open in the browser.
	pub fn url(&self) -> &str {
		&self.url
	}

	/// The flag that cancels the wait.
	pub fn canceller(&self) -> Arc<AtomicBool> {
		Arc::clone(&self.cancel)
	}

	/// Waits for the browser's callback and finishes the sign-in: stores the
	/// session in `secrets` and answers the browser.
	fn run(&self, secrets: &Secrets, session: &mut Session) -> SignIn {
		let _span = tracing::debug_span!("account_sign_in", id = self.id).entered();
		let deadline = Instant::now() + SIGN_IN_TIMEOUT;
		loop {
			if self.cancel.load(Ordering::Relaxed) {
				return SignIn::Canceled;
			}
			if Instant::now() >= deadline {
				return SignIn::TimedOut;
			}
			match self.listener.accept() {
				Ok((stream, _)) => {
					if let Some(done) = self.answer(stream, secrets, session) {
						return done;
					}
				},
				Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(ACCEPT_POLL),
				Err(e) if e.kind() == io::ErrorKind::Interrupted => {},
				Err(e) => {
					return SignIn::Failed(stencil_i18n::tr!(
						"core.account.the_sign_in_listener_failed_e",
						e = stencil_i18n::Arg::display(&e)
					));
				},
			}
		}
	}

	/// Answers one request on the listener; `Some` when it ended the
	/// sign-in.
	fn answer(
		&self,
		mut stream: TcpStream,
		secrets: &Secrets,
		session: &mut Session,
	) -> Option<SignIn> {
		if let Err(error) = stream.set_nonblocking(false) {
			tracing::warn!(error = %error, "cannot configure sign-in callback socket");
		}
		if let Err(error) = stream.set_read_timeout(Some(REQUEST_TIMEOUT)) {
			tracing::warn!(error = %error, "cannot set sign-in callback timeout");
		}
		let (method, target) = read_request(&mut stream)?;
		match parse_callback(&method, &target, &self.state) {
			Callback::Other => {
				respond(
					&mut stream,
					"404 Not Found",
					&[],
					&stencil_i18n::tr!("core.account_browser.not_found"),
				);
				None
			},
			Callback::StateMismatch => {
				respond_page(
					&mut stream,
					"400 Bad Request",
					&stencil_i18n::tr!("core.account_browser.this_sign_in_link_is_out_of_date"),
					&stencil_i18n::tr!("core.account_browser.it_doesn_t_belong_to_the_sign_in_tern"),
				);
				None
			},
			Callback::Error { code, description } => {
				let message = description.unwrap_or_else(|| {
					stencil_i18n::tr!(
						"core.account.the_sign_in_server_answered_code",
						code = code.as_str()
					)
				});
				respond_page(
					&mut stream,
					"400 Bad Request",
					&stencil_i18n::tr!("core.account_browser.couldn_t_sign_in_to_tern"),
					&message,
				);
				Some(SignIn::Failed(message))
			},
			Callback::Code(code) => Some(self.finish(&mut stream, &code, secrets, session)),
		}
	}

	/// Trades `code` for tokens, stores the session and answers the browser.
	fn finish(
		&self,
		stream: &mut TcpStream,
		code: &str,
		secrets: &Secrets,
		session: &mut Session,
	) -> SignIn {
		if let Err(message) = session.lock() {
			respond_page(
				stream,
				"503 Service Unavailable",
				&stencil_i18n::tr!("core.account_browser.couldn_t_sign_in_to_tern"),
				&message,
			);
			return SignIn::Failed(message);
		}
		let outcome = self.finish_locked(stream, code, secrets, session);
		session.release();
		outcome
	}

	/// Exchanges and stores the sign-in while this worker owns the session.
	fn finish_locked(
		&self,
		stream: &mut TcpStream,
		code: &str,
		secrets: &Secrets,
		session: &mut Session,
	) -> SignIn {
		let tokens = match exchange(&self.origin, code, &self.redirect, &self.verifier) {
			Ok(tokens) => tokens,
			Err(e) => {
				let message = e.message().to_owned();
				respond_page(
					stream,
					"502 Bad Gateway",
					&stencil_i18n::tr!("core.account_browser.couldn_t_sign_in_to_tern"),
					&message,
				);
				return SignIn::Failed(message);
			},
		};
		let (Some(refresh_token), Some(account)) = (tokens.refresh_token, tokens.account) else {
			let message =
				stencil_i18n::tr!("core.account.the_sign_in_server_sent_no_refresh_token_or")
					.into_owned();
			respond_page(
				stream,
				"502 Bad Gateway",
				&stencil_i18n::tr!("core.account_browser.couldn_t_sign_in_to_tern"),
				&message,
			);
			return SignIn::Failed(message);
		};
		session.pending = Some(Stored {
			refresh_token: Some(refresh_token),
			account,
			checked: now(),
			claims: CLAIMS,
		});
		let (account, saved) = match session.persist(|stored| stored.save(secrets)) {
			Ok(Some(stored)) => (stored.account, None),
			Ok(None) => unreachable!("the signed-in session is pending"),
			Err(error) => {
				tracing::warn!(%error, "cannot store signed-in account session");
				let account = session
					.pending
					.as_ref()
					.expect("unsaved session retained")
					.account
					.clone();
				(account, Some(error))
			},
		};
		respond_page(
			stream,
			"200 OK",
			&stencil_i18n::tr!("core.account_browser.signed_in_to_tern"),
			&stencil_i18n::tr!("core.account_browser.you_can_close_this_tab_and_go_back_to"),
		);
		SignIn::SignedIn { account, saved }
	}
}

/// What arrived on the loopback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Callback {
	/// Not `GET /callback` (a favicon): 404, keep waiting.
	Other,
	/// A callback whose `state` is not this sign-in's.
	StateMismatch,
	/// The authorization code.
	Code(String),
	/// An `error` (`access_denied`: the owner said no).
	Error {
		/// The `error` code.
		code:        String,
		/// `error_description`, when given.
		description: Option<String>,
	},
}

/// Reads the callback in request line `method target` for a sign-in whose
/// state is `state`.
pub fn parse_callback(method: &str, target: &str, state: &str) -> Callback {
	let (path, query) = target.split_once('?').unwrap_or((target, ""));
	if method != "GET" || path != "/callback" {
		return Callback::Other;
	}
	let mut got_state = None;
	let mut code = None;
	let mut error = None;
	let mut description = None;
	for pair in query.split('&').filter(|p| !p.is_empty()) {
		let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
		let value = decode(value);
		match decode(key).as_str() {
			"state" => got_state = Some(value),
			"code" => code = Some(value),
			"error" => error = Some(value),
			"error_description" => description = Some(value),
			_ => {},
		}
	}
	if got_state.as_deref() != Some(state) {
		return Callback::StateMismatch;
	}
	let description = description.filter(|d| !d.is_empty());
	match (error, code) {
		(Some(code), _) => Callback::Error { code, description },
		(None, Some(code)) if !code.is_empty() => Callback::Code(code),
		(None, _) => Callback::Error {
			code:        String::from("invalid_request"),
			description: Some(
				stencil_i18n::tr!("core.account.the_browser_came_back_without_a_code").into_owned(),
			),
		},
	}
}

/// The method and target of the HTTP request on `stream`; `None` when it
/// sent no complete request line in time.
fn read_request(stream: &mut TcpStream) -> Option<(String, String)> {
	let mut head = Vec::new();
	let mut buf = [0; 2048];
	while !head.array_windows().any(|w| w == b"\r\n\r\n") && head.len() < MAX_REQUEST {
		match stream.read(&mut buf) {
			Ok(0) | Err(_) => break,
			Ok(n) => head.extend_from_slice(&buf[..n]),
		}
	}
	let text = String::from_utf8_lossy(&head);
	let line = text.lines().next()?;
	let mut words = line.split(' ');
	let method = words.next()?.to_owned();
	let target = words.next()?.to_owned();
	words
		.next()?
		.starts_with("HTTP/")
		.then_some((method, target))
}

/// Writes a complete response and closes.
fn respond(stream: &mut TcpStream, status: &str, headers: &[(&str, &str)], body: &str) {
	let mut out = format!(
		"HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n",
		body.len()
	);
	for (name, value) in headers {
		let _ = write!(out, "{name}: {value}\r\n");
	}
	if !body.is_empty()
		&& !headers
			.iter()
			.any(|(n, _)| n.eq_ignore_ascii_case("Content-Type"))
	{
		out.push_str("Content-Type: ");
		out.push_str(stencil_filetype::mime::HTTP_TEXT_PLAIN);
		out.push_str("\r\n");
	}
	out.push_str("\r\n");
	out.push_str(body);
	let _ = stream.write_all(out.as_bytes());
	let _ = stream.flush();
}

/// Answers with the small self-contained page Tern shows in the browser.
fn respond_page(stream: &mut TcpStream, status: &str, title: &str, message: &str) {
	let body = page(title, message);
	respond(stream, status, &[("Content-Type", "text/html; charset=utf-8")], &body);
}

/// A self-contained HTML page: a title and one line, light or dark.
fn page(title: &str, message: &str) -> String {
	let (title, message) = (escape(title), escape(message));
	let lang = stencil_i18n::active_locale();
	format!(
		"<!doctype html><html lang={lang}><meta charset=utf-8><meta name=viewport \
		 content=\"width=device-width\"><title>{title}</title><style>:root{{color-scheme:light \
		 dark}}body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#efefec;\
		 color:#171717;font:14px/1.5 -apple-system,BlinkMacSystemFont,\"Segoe \
		 UI\",system-ui,sans-serif}}main{{max-width:380px;padding:28px \
		 30px;border-radius:16px;background:#fff;box-shadow:0 0 0 1px rgba(0,0,0,.06),0 24px 60px \
		 -24px rgba(0,0,0,.25);text-align:center}}h1{{margin:0 0 \
		 6px;font-size:17px;font-weight:600;letter-spacing:-.014em}}p{{margin:0;color:#666}}@media \
		 (prefers-color-scheme:dark){{body{{background:#000;color:#ededed}}main{{background:#0a0a0a;\
		 box-shadow:0 0 0 1px \
		 rgba(255,255,255,.1)}}p{{color:#a1a1a1}}}}</style><main><h1>{title}</h1><p>{message}</p></\
		 main></html>"
	)
}

/// `text` escaped for HTML.
fn escape(text: &str) -> String {
	text
		.replace('&', "&amp;")
		.replace('<', "&lt;")
		.replace('>', "&gt;")
		.replace('"', "&quot;")
}

/// Percent-encodes `text` for a URL query or form value (everything but
/// RFC 3986's unreserved characters).
fn encode(text: &str) -> String {
	let mut out = String::with_capacity(text.len());
	for b in text.bytes() {
		if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
			out.push(char::from(b));
		} else {
			let _ = write!(out, "%{b:02X}");
		}
	}
	out
}

/// Decodes a query value: `%XX` escapes and `+` as a space.
fn decode(text: &str) -> String {
	let bytes = text.as_bytes();
	let mut out = Vec::with_capacity(bytes.len());
	let mut i = 0;
	while i < bytes.len() {
		let hex = bytes
			.get(i + 1..i + 3)
			.filter(|h| h.iter().all(u8::is_ascii_hexdigit))
			.and_then(|h| std::str::from_utf8(h).ok())
			.and_then(|h| u8::from_str_radix(h, 16).ok());
		match (bytes[i], hex) {
			(b'%', Some(b)) => {
				out.push(b);
				i += 3;
				continue;
			},
			(b'+', _) => out.push(b' '),
			(b, _) => out.push(b),
		}
		i += 1;
	}
	String::from_utf8_lossy_owned(out)
}

// ------------------------------------------------------------------ worker

/// How a sign-in ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignIn {
	/// Signed in; `saved` is the secret store's refusal, if it refused.
	SignedIn {
		/// Who.
		account: Account,
		/// Why the session could not be stored (it lasts this run only).
		saved:   Option<String>,
	},
	/// Something failed: the message.
	Failed(String),
	/// Canceled from the sign-in card.
	Canceled,
	/// The browser never came back.
	TimedOut,
}

/// What the launch check found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
	/// Still signed in (the rotated session is stored).
	Refreshed(Account),
	/// The session is gone: signed out.
	SignedOut,
	/// Could not ask (offline, server trouble): the session stays.
	Unreachable(String),
}

/// What a check with nothing to show for it means, as an access token
/// request's error ([`Access::token`], the daemon's `stencil` op).
pub fn no_token(check: &Check) -> String {
	match check {
		Check::Refreshed(_) => {
			stencil_i18n::tr!("core.account.the_sign_in_server_sent_no_access_token").into_owned()
		},
		Check::SignedOut => {
			stencil_i18n::tr!("core.account.tern_is_signed_out_of_stencil").into_owned()
		},
		Check::Unreachable(message) => message.clone(),
	}
}

/// What the worker reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
	/// The stored session as [`Stored::load`] read it ([`Worker::load`]).
	Loaded(Result<Option<Stored>, String>),
	/// The account in another window of this process, without its credentials.
	Shared(Option<Account>),
	/// The launch check's result.
	Checked(Check),
	/// Whether explicit sign-out deleted the stored session. Revocation is
	/// best effort and happens after a successful result is delivered.
	SignedOut(Result<(), String>),
	/// Sign-in `flow` ended.
	SignIn {
		/// [`Flow::id`].
		flow:    u64,
		/// How.
		outcome: SignIn,
	},
}

/// Work for the worker, done in order.
enum Job {
	/// Follow the account from another window, in order with session changes.
	Subscribe(Sender<Event>, stencil_thread::Wake),
	/// Read the stored session.
	Load(Sender<Event>),
	/// Refresh the stored session if no process did for [`CHECK_EVERY`].
	Check,
	/// Answer with the last access token, else refresh the stored session
	/// and answer with the one that brings.
	Token(Answer),
	/// Wait for this sign-in.
	SignIn(Flow, Sender<Event>),
	/// Revoke and delete the stored session.
	SignOut(Sender<Event>),
}

/// Who gets a [`Job::Token`]'s access token, or the [`Check`] that brought
/// none, on the worker's thread.
type Answer = Box<dyn FnOnce(Result<AccessToken, Check>) + Send>;

/// An access token for Stencil services.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessToken {
	/// The bearer token.
	pub token:   String,
	/// When it expires, in Unix seconds.
	pub expires: u64,
}

/// The access token a worker got last and the account it came for: handed
/// out again while it lasts ([`Session::reusable`]).
struct Issued {
	access: AccessToken,
	/// The account's `sub`.
	sub:    String,
}

/// Asks the account worker for access tokens from another thread (the
/// updater's, the daemon's for its panes' programs); it lives as long as
/// the worker does.
#[derive(Clone, Debug)]
pub struct Access(Sender<Job>);

impl Access {
	/// Asks for an access token: the worker calls `answer` on its thread
	/// with the one a refresh brings (reporting the [`Check`] to the window
	/// as a launch check would), else with that check; a guest worker
	/// ([`Worker::guest`]) answers with the last one it got instead while
	/// that has [`REUSE_FOR`] left and the stored session is still its
	/// account's. A stopped worker's answer is [`Check::Unreachable`], at
	/// once.
	pub fn request(&self, answer: impl FnOnce(Result<AccessToken, Check>) + Send + 'static) {
		if let Err(flume::SendError(Job::Token(answer))) = self.0.send(Job::Token(Box::new(answer))) {
			answer(Err(Check::Unreachable(
				stencil_i18n::tr!("core.account.the_account_worker_stopped").into_owned(),
			)));
		}
	}

	/// An access token ([`Self::request`]), waited for.
	///
	/// # Errors
	/// Signed out, the issuer unreachable, the worker gone, or no answer
	/// within `timeout` (a sign-in holds the worker while the browser is
	/// out).
	pub fn token(&self, timeout: Duration) -> Result<String, String> {
		let (tx, rx) = flume::bounded(1);
		self.request(move |answer| {
			let _ = tx.send(answer);
		});
		rx.recv_timeout(timeout)
			.map_err(|_| stencil_i18n::tr!("core.account.the_account_worker_is_busy").into_owned())?
			.map(|access| access.token)
			.map_err(|check| no_token(&check))
	}

	/// An `Access` whose worker answers every request with `token`.
	#[cfg(all(test, unix))]
	pub(crate) fn fixed(token: &str) -> Self {
		let (jobs, rx) = flume::unbounded();
		let token = token.to_owned();
		stencil_thread::Builder::new("tern-account-fixed", stencil_thread::Qos::User)
			.spawn(move || {
				while let Ok(job) = rx.recv() {
					if let Job::Token(answer) = job {
						answer(Ok(AccessToken { token: token.clone(), expires: u64::MAX }));
					}
				}
			})
			.expect("spawn");
		Self(jobs)
	}

	/// An `Access` whose worker is signed out: it answers every request
	/// with [`Check::SignedOut`].
	#[cfg(all(test, unix))]
	pub(crate) fn signed_out() -> Self {
		let (jobs, rx) = flume::unbounded();
		stencil_thread::Builder::new("tern-account-signed-out", stencil_thread::Qos::User)
			.spawn(move || {
				while let Ok(job) = rx.recv() {
					if let Job::Token(answer) = job {
						answer(Err(Check::SignedOut));
					}
				}
			})
			.expect("spawn");
		Self(jobs)
	}
}

/// The account worker: one thread doing the secret store and network work
/// in order, reporting [`Event`]s and waking the window.
#[derive(Debug)]
pub struct Worker {
	/// Work to do.
	jobs:    Sender<Job>,
	/// This window's replies. Other windows see only the changed account.
	reply:   Sender<Event>,
	events:  Receiver<Event>,
	/// Cancels the sign-in last begun, whichever window did.
	waiting: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

impl Worker {
	/// Starts the worker on `secrets`; `wake` wakes the window when an
	/// event arrives.
	///
	/// # Errors
	/// The thread could not start.
	pub fn start(secrets: Secrets, wake: stencil_thread::Wake) -> io::Result<Self> {
		Self::spawn(secrets, wake, Role::Owner)
	}

	/// Starts a [`Role::Guest`] worker on `secrets`, for access tokens of
	/// the session the windows keep there (the session daemon's): it never
	/// ends or downgrades that session, and reuses its tokens while they
	/// last. Its events go unwatched: drain them with [`Self::poll`].
	///
	/// # Errors
	/// The thread could not start.
	pub fn guest(secrets: Secrets) -> io::Result<Self> {
		Self::spawn(secrets, stencil_thread::Wake::Noop, Role::Guest)
	}

	/// Starts the thread working as `role`.
	fn spawn(secrets: Secrets, wake: stencil_thread::Wake, role: Role) -> io::Result<Self> {
		let (jobs, rx) = flume::unbounded();
		let (reply, events) = flume::unbounded();
		let first = (reply.clone(), wake);
		stencil_thread::Builder::new("tern-account", stencil_thread::Qos::User)
			.spawn(move || work(&rx, first, &secrets, role))?;
		Ok(Self { jobs, reply, events, waiting: Arc::default() })
	}

	/// A separate inbox for a sibling window, sharing the same session and
	/// serialized requests even if the first window closes.
	pub(crate) fn subscribe(&self, wake: stencil_thread::Wake) -> Self {
		let (reply, events) = flume::unbounded();
		let _ = self.jobs.send(Job::Subscribe(reply.clone(), wake));
		Self { jobs: self.jobs.clone(), reply, events, waiting: Arc::clone(&self.waiting) }
	}

	/// Reads the stored session ([`Event::Loaded`]), waiting while the
	/// system asks to unlock the keyring holding it.
	pub fn load(&self) {
		let _ = self.jobs.send(Job::Load(self.reply.clone()));
	}

	/// Refreshes the stored session unless another window did within
	/// [`CHECK_EVERY`] (the launch check).
	pub fn check(&self) {
		let _ = self.jobs.send(Job::Check);
	}

	/// A handle other threads get access tokens through.
	pub fn access(&self) -> Access {
		Access(self.jobs.clone())
	}

	/// Waits for sign-in `flow` to finish. The worker waits for one at a time,
	/// so one another window left waiting ends ([`SignIn::Canceled`]).
	pub fn sign_in(&self, flow: Flow) {
		if let Some(left) = self.waiting.lock().replace(flow.canceller()) {
			left.store(true, Ordering::Relaxed);
		}
		let _ = self.jobs.send(Job::SignIn(flow, self.reply.clone()));
	}

	/// Asks to delete the session, reporting [`Event::SignedOut`] before
	/// revoking its token (best effort).
	///
	/// # Errors
	/// The account worker stopped.
	pub fn sign_out(&self) -> Result<(), String> {
		self
			.jobs
			.send(Job::SignOut(self.reply.clone()))
			.map_err(|_| stencil_i18n::tr!("core.account.the_account_worker_stopped").into_owned())
	}

	/// The events since the last poll.
	pub fn poll(&self) -> Vec<Event> {
		let mut events = Vec::new();
		while let Ok(event) = self.events.try_recv() {
			events.push(event);
		}
		events
	}
}

type Listener = (Sender<Event>, stencil_thread::Wake);

/// One ordered stream of session changes. Dialog results belong only to the
/// window that asked; siblings and later arrivals need just the identity.
struct Listeners {
	windows: Vec<Listener>,
	current: Option<Account>,
}

impl Listeners {
	fn subscribe(&mut self, listener: Listener) {
		self.windows.retain(|(tx, _)| !tx.is_disconnected());
		if self.current.is_some() {
			let _ = listener.0.send(Event::Shared(self.current.clone()));
			listener.1.wake();
		}
		self.windows.push(listener);
	}

	fn publish(&mut self, event: Event, requester: Option<&Sender<Event>>) {
		// The first word of a session (its keyring was locked before) signs
		// the windows in; a check alone only speaks to signed-in ones.
		let event = match event {
			Event::Checked(Check::Refreshed(account)) if self.current.is_none() => {
				Event::Shared(Some(account))
			},
			event => event,
		};
		let change = match &event {
			Event::Shared(account) => Some(account.as_ref()),
			Event::Loaded(Ok(stored)) => Some(
				stored
					.as_ref()
					.filter(|s| s.refresh_token.is_some())
					.map(|s| &s.account),
			),
			Event::SignIn { outcome: SignIn::SignedIn { account, .. }, .. }
			| Event::Checked(Check::Refreshed(account)) => Some(Some(account)),
			Event::SignedOut(Ok(())) | Event::Checked(Check::SignedOut) => Some(None),
			_ => None,
		};
		let changed = change.is_some();
		if let Some(account) = change {
			self.current = account.cloned();
		}
		self.windows.retain(|(tx, _)| !tx.is_disconnected());
		let mut recipient = None;
		for (tx, wake) in &self.windows {
			if let Some(sender) = requester {
				if sender.same_channel(tx) {
					recipient = Some((tx, wake));
				} else if changed && tx.send(Event::Shared(self.current.clone())).is_ok() {
					wake.wake();
				}
			} else if let Some((previous, wake)) = recipient.replace((tx, wake)) {
				let _ = previous.send(event.clone());
				wake.wake();
			}
		}
		if let Some((tx, wake)) = recipient
			&& tx.send(event).is_ok()
		{
			wake.wake();
		}
	}
}

/// The worker loop; ends when the last handle goes.
fn work(jobs: &Receiver<Job>, first: Listener, secrets: &Secrets, role: Role) {
	let mut listeners = Listeners { windows: vec![first], current: None };
	tracing::debug!(?role, "account worker started");
	let mut session = Session {
		directory: crate::settings::config_dir(),
		lock: None,
		pending: None,
		issued: None,
		role,
	};
	while let Some(job) = session.recv(jobs, secrets, PERSIST_RETRY) {
		let event = match job {
			Job::Subscribe(tx, wake) => {
				listeners.subscribe((tx, wake));
				continue;
			},
			Job::Load(reply) => {
				let stored = match &session.pending {
					Some(stored) => Ok(Some(stored.clone())),
					None => Stored::load(secrets),
				};
				listeners.publish(Event::Loaded(stored), Some(&reply));
				continue;
			},
			Job::Check => Event::Checked(check(&origin(), secrets, false, &mut session).0),
			Job::Token(answer) => {
				if session.role == Role::Guest
					&& let Some(access) = session.reusable(secrets)
				{
					answer(Ok(access));
					continue;
				}
				let (check, access) = check(&origin(), secrets, true, &mut session);
				match access {
					Some(access) => answer(Ok(access)),
					None => answer(Err(check.clone())),
				}
				Event::Checked(check)
			},
			Job::SignIn(flow, reply) => {
				let outcome = flow.run(secrets, &mut session);
				tracing::info!(
					kind = match &outcome {
						SignIn::SignedIn { .. } => "signed_in",
						SignIn::Canceled => "canceled",
						SignIn::TimedOut => "timed_out",
						SignIn::Failed(_) => "failed",
					},
					"sign-in ended"
				);
				listeners.publish(Event::SignIn { flow: flow.id, outcome }, Some(&reply));
				continue;
			},
			Job::SignOut(reply) => {
				let result = sign_out(secrets, &mut session);
				let (outcome, token) = match result {
					Ok(token) => (Ok(()), token),
					Err(error) => (Err(error), None),
				};
				listeners.publish(Event::SignedOut(outcome), Some(&reply));
				if let Some(token) = token {
					revoke(&origin(), &token);
				}
				continue;
			},
		};
		listeners.publish(event, None);
	}
}

/// What a worker may do to the stored session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
	/// A window's or a Tern command's: it signs in and out, and deletes the
	/// session when the issuer refuses it.
	Owner,
	/// The session daemon's ([`Worker::guest`]): it only refreshes the
	/// session and saves each rotation; a refusal leaves the session as it
	/// is. It hands out its last access token again while that lasts.
	Guest,
}

/// A rotation not yet persisted keeps both its credentials and the lock:
/// another worker must not spend the stale refresh token in the store.
struct Session {
	directory: Option<PathBuf>,
	lock:      Option<File>,
	pending:   Option<Stored>,
	/// The access token a guest got last.
	issued:    Option<Issued>,
	role:      Role,
}

impl Session {
	/// Waits for work, retrying only the pending save at `retry` intervals.
	/// An idle window must release ownership when the store recovers even
	/// when automatic updates are off and nobody asks for another token.
	fn recv(&mut self, jobs: &Receiver<Job>, secrets: &Secrets, retry: Duration) -> Option<Job> {
		loop {
			if self.pending.is_none() {
				return jobs.recv().ok();
			}
			match jobs.recv_timeout(retry) {
				Ok(job) => return Some(job),
				Err(flume::RecvTimeoutError::Disconnected) => return None,
				Err(flume::RecvTimeoutError::Timeout) => {
					if self.persist(|stored| stored.save(secrets)).is_ok() {
						self.release();
						tracing::debug!("pending account session stored");
					}
				},
			}
		}
	}

	/// Owns the session before reading or exchanging its single-use token.
	/// Contention is transient, including a different worker awaiting a
	/// secret-store recovery; it must not block this worker indefinitely.
	fn lock(&mut self) -> Result<(), String> {
		if self.lock.is_some() {
			return Ok(());
		}
		let dir = self.directory.as_ref().ok_or_else(|| {
			stencil_i18n::tr!("core.account.cannot_lock_the_account_session_no_settings_directory")
				.into_owned()
		})?;
		let acquire = || -> Result<File, String> {
			fs::create_dir_all(dir).map_err(|error| error.to_string())?;
			let file = File::options()
				.create(true)
				.truncate(false)
				.write(true)
				.open(dir.join(LOCK_FILE))
				.map_err(|error| error.to_string())?;
			file.try_lock().map_err(|error| error.to_string())?;
			Ok(file)
		};
		self.lock = Some(acquire().map_err(|error| {
			stencil_i18n::tr!(
				"core.account.cannot_lock_the_account_session_error",
				error = stencil_i18n::Arg::display(&error)
			)
		})?);
		Ok(())
	}

	/// Tries to persist the latest credentials, returning them only once
	/// saved. On failure both they and their exclusive lock stay here.
	fn persist(
		&mut self,
		save: impl FnOnce(&Stored) -> Result<(), String>,
	) -> Result<Option<Stored>, String> {
		if let Some(stored) = &self.pending {
			save(stored)?;
		}
		Ok(self.pending.take())
	}

	/// Releases ownership only once no newer credentials are at risk.
	fn release(&mut self) {
		if self.pending.is_none() {
			self.lock = None;
		}
	}

	/// The access token this worker got last, while it has [`REUSE_FOR`]
	/// left and the session (its own unsaved one, else the stored one) still
	/// holds a refresh token for the account it came for: not signed out or
	/// signed in to another account since, here or by another process.
	/// Reads the store, never the lock: a rotation elsewhere leaves
	/// the token good.
	fn reusable(&self, secrets: &Secrets) -> Option<AccessToken> {
		let issued = self.issued.as_ref()?;
		if issued.access.expires < now().saturating_add(REUSE_FOR.as_secs()) {
			return None;
		}
		let stored;
		let current = if let Some(pending) = &self.pending {
			pending
		} else {
			stored = Stored::load(secrets).ok().flatten()?;
			&stored
		};
		(current.refresh_token.is_some() && current.account.sub == issued.sub)
			.then(|| issued.access.clone())
	}
}

/// Refreshes the stored session at `origin` under the session lock.
/// A pending rotation must be saved before reading or spending another
/// token. With `token` false a recent session is taken as it is.
fn check(
	origin: &str,
	secrets: &Secrets,
	token: bool,
	session: &mut Session,
) -> (Check, Option<AccessToken>) {
	let _span = tracing::debug_span!("account_refresh").entered();
	if let Err(error) = session.lock() {
		return (Check::Unreachable(error), None);
	}
	let result = check_locked(origin, secrets, token, session);
	session.release();
	result
}

/// Checks while holding the lock, retaining a rotated session on failure.
fn check_locked(
	origin: &str,
	secrets: &Secrets,
	token: bool,
	session: &mut Session,
) -> (Check, Option<AccessToken>) {
	if let Err(error) = session.persist(|stored| stored.save(secrets)) {
		return (
			Check::Unreachable(stencil_i18n::tr!(
				"core.account.cannot_store_the_account_session_error",
				error = stencil_i18n::Arg::display(&error)
			)),
			None,
		);
	}
	// Another process may have rotated, dropped or replaced it meanwhile.
	let stored = match Stored::load(secrets) {
		Ok(Some(stored)) => stored,
		Ok(None) => return (Check::SignedOut, None),
		Err(e) => return (Check::Unreachable(e), None),
	};
	let Some(refresh_token) = stored.refresh_token.as_deref() else {
		if session.role == Role::Owner
			&& let Err(e) = Stored::delete(secrets)
		{
			tracing::warn!(error = %e, "cannot delete account session");
		}
		return (Check::SignedOut, None);
	};
	if !token && !stored.is_stale(now()) {
		return (Check::Refreshed(stored.account), None);
	}
	let check = match refresh(origin, refresh_token) {
		Ok(tokens) => {
			let expires = now().saturating_add(tokens.expires_in.unwrap_or(0));
			let access = tokens
				.access_token
				.map(|token| AccessToken { token, expires });
			// The old token is spent: keep the new one before anything else.
			let (account, claims) = match tokens.account {
				Some(account) => (account, CLAIMS),
				None => (stored.account, stored.claims),
			};
			let fresh = Stored {
				refresh_token: tokens.refresh_token.or(stored.refresh_token),
				account,
				checked: now(),
				claims,
			};
			if session.role == Role::Guest {
				session.issued = access
					.clone()
					.map(|access| Issued { access, sub: fresh.account.sub.clone() });
			}
			session.pending = Some(fresh);
			return match session.persist(|stored| stored.save(secrets)) {
				Ok(Some(fresh)) => {
					tracing::debug!("account session refreshed");
					(Check::Refreshed(fresh.account), access)
				},
				Ok(None) => unreachable!("the refreshed session is pending"),
				Err(error) => {
					tracing::warn!(%error, "cannot store refreshed account session; retained in memory");
					(
						Check::Unreachable(stencil_i18n::tr!(
							"core.account.cannot_store_the_account_session_error",
							error = stencil_i18n::Arg::display(&error)
						)),
						access,
					)
				},
			};
		},
		Err(TokenError::Invalid(_)) => {
			tracing::info!(role = ?session.role, "account session refused");
			if session.role == Role::Owner
				&& let Err(e) = Stored::delete(secrets)
			{
				tracing::warn!(error = %e, "cannot delete account session");
			}
			Check::SignedOut
		},
		Err(TokenError::Transient(message)) => {
			tracing::warn!("account refresh unavailable");
			Check::Unreachable(message)
		},
	};
	(check, None)
}

/// Deletes the stored session, returning its token for best-effort revocation.
/// A lock or deletion failure leaves the session intact and is reported.
fn sign_out(secrets: &Secrets, session: &mut Session) -> Result<Option<String>, String> {
	tracing::info!("sign-out started");
	session.lock()?;
	let stored = session
		.pending
		.take()
		.or_else(|| Stored::load(secrets).ok().flatten());
	if let Err(error) = Stored::delete(secrets) {
		tracing::warn!(%error, "cannot delete account session");
		session.pending = stored;
		session.release();
		return Err(stencil_i18n::tr!(
			"core.account.cannot_delete_the_account_session_error",
			error = stencil_i18n::Arg::display(&error)
		));
	}
	session.release();
	Ok(stored.and_then(|s| s.refresh_token))
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use super::*;

	const STATE: &str = "s1";

	#[test]
	fn sign_in_dialogs_are_private_but_the_session_follows_every_window() {
		use stencil_thread::Wake;

		let (first, a) = flume::unbounded();
		let (second, b) = flume::unbounded();
		let mut listeners = Listeners { windows: vec![(first, Wake::Noop)], current: None };
		listeners.subscribe((second.clone(), Wake::Noop));
		let failed = Event::SignIn { flow: 1, outcome: SignIn::Failed("denied".into()) };
		listeners.publish(failed.clone(), Some(&second));
		assert_eq!(b.try_recv(), Ok(failed));
		assert!(a.is_empty());

		let account = Account { username: "ada".into(), ..Account::default() };
		let signed_in = Event::SignIn {
			flow:    2,
			outcome: SignIn::SignedIn { account: account.clone(), saved: None },
		};
		listeners.publish(signed_in.clone(), Some(&second));
		assert_eq!(b.try_recv(), Ok(signed_in));
		assert_eq!(a.try_recv(), Ok(Event::Shared(Some(account.clone()))));
		drop(a);
		let (third, c) = flume::unbounded();
		listeners.subscribe((third, Wake::Noop));
		assert_eq!(c.try_recv(), Ok(Event::Shared(Some(account))));
		listeners.publish(Event::SignedOut(Err("locked".into())), Some(&second));
		assert!(c.is_empty());
		listeners.publish(Event::SignedOut(Ok(())), Some(&second));
		assert_eq!(c.try_recv(), Ok(Event::Shared(None)));

		// The keyring opened after every window read it as signed out.
		let _ = b.drain();
		let account = Account { username: "bo".into(), ..Account::default() };
		listeners.publish(Event::Checked(Check::Refreshed(account.clone())), None);
		for window in [&b, &c] {
			assert_eq!(window.try_recv(), Ok(Event::Shared(Some(account.clone()))));
		}
	}

	#[test]
	fn a_sign_in_ends_the_one_another_window_left_waiting() {
		use stencil_thread::Wake;

		stencil_secrets::boot(stencil_window::Mode::Headless);
		let first = Worker::start(stencil_secrets::secrets(), Wake::Noop).expect("a worker");
		let second = first.subscribe(Wake::Noop);
		first.sign_in(Flow::start(1, &origin()).expect("a listener"));
		let flow = Flow::start(2, &origin()).expect("a listener");
		let cancel = flow.canceller();
		second.sign_in(flow);
		assert_eq!(
			first.events.recv_timeout(Duration::from_secs(10)),
			Ok(Event::SignIn { flow: 1, outcome: SignIn::Canceled })
		);
		cancel.store(true, Ordering::Relaxed);
	}

	/// A separate headless secret store and a still-current signed-in session.
	fn signed_in() -> (Secrets, Stored) {
		stencil_secrets::boot(stencil_window::Mode::Headless);
		let secrets = stencil_secrets::secrets();
		let stored = Stored {
			refresh_token: Some(String::from("test-refresh-before")),
			account:       Account { sub: String::from("test-account"), ..Account::default() },
			checked:       now(),
			claims:        CLAIMS,
		};
		stored.save(&secrets).expect("store session");
		(secrets, stored)
	}

	#[test]
	fn corrupt_session_is_unreachable_and_absent_is_signed_out() {
		let tmp = tempfile::tempdir().expect("tempdir");
		let (secrets, _) = signed_in();
		secrets.set(SECRET_ACCOUNT, b"{").expect("corrupt session");
		let (result, token) =
			check("http://127.0.0.1:9", &secrets, true, &mut session(Some(tmp.path())));
		assert!(matches!(result, Check::Unreachable(_)));
		assert!(token.is_none());
		assert_eq!(secrets.get(SECRET_ACCOUNT).expect("get").as_deref(), Some(&b"{"[..]));
		Stored::delete(&secrets).expect("delete");
		let (result, _) = check("http://127.0.0.1:9", &secrets, true, &mut session(Some(tmp.path())));
		assert!(matches!(result, Check::SignedOut));
	}

	/// A window's session state with a private lock directory.
	fn session(directory: Option<&Path>) -> Session {
		Session {
			directory: directory.map(Path::to_path_buf),
			lock:      None,
			pending:   None,
			issued:    None,
			role:      Role::Owner,
		}
	}

	#[test]
	fn unavailable_session_lock_never_exchanges_or_deletes_credentials() {
		let tmp = tempfile::tempdir().expect("tempdir");
		let not_dir = tmp.path().join("not-a-directory");
		fs::write(&not_dir, b"").expect("block directory");
		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("listen");
		listener.set_nonblocking(true).expect("nonblocking");
		let origin = format!("http://{}", listener.local_addr().expect("address"));
		let (secrets, stored) = signed_in();
		for directory in [None, Some(not_dir.as_path())] {
			let (result, token) = check(&origin, &secrets, true, &mut session(directory));
			assert!(matches!(result, Check::Unreachable(_)));
			assert!(token.is_none());
			assert!(
				Stored::load(&secrets)
					.expect("load")
					.is_some_and(|kept| kept == stored)
			);
			assert_eq!(
				listener.accept().expect_err("no token exchange").kind(),
				io::ErrorKind::WouldBlock
			);
		}
	}

	#[test]
	fn unsaved_rotation_keeps_ownership_until_persistence_recovers() {
		let tmp = tempfile::tempdir().expect("tempdir");
		let (secrets, old) = signed_in();
		let mut owner = session(Some(tmp.path()));
		owner.lock().expect("own session");
		let fresh = Stored { refresh_token: Some(String::from("test-refresh-after")), ..old };
		owner.pending = Some(fresh.clone());

		// A real filesystem refusal, without touching the system keyring.
		let failed = owner.persist(|stored| {
			let bytes = serde_json::to_vec(stored).map_err(|error| error.to_string())?;
			fs::write(tmp.path(), bytes).map_err(|error| error.to_string())
		});
		assert!(failed.is_err());
		owner.release();
		assert!(owner.pending.as_ref().is_some_and(|kept| kept == &fresh));

		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("listen");
		listener.set_nonblocking(true).expect("nonblocking");
		let origin = format!("http://{}", listener.local_addr().expect("address"));
		let mut other = session(Some(tmp.path()));
		assert!(sign_out(&secrets, &mut other).is_err(), "a contending sign-out reports failure");
		let (result, token) = check(&origin, &secrets, true, &mut other);
		assert!(matches!(result, Check::Unreachable(_)));
		assert!(token.is_none());
		assert_eq!(
			listener
				.accept()
				.expect_err("no stale-token exchange")
				.kind(),
			io::ErrorKind::WouldBlock
		);

		// The owner's next check saves the retained successor before reading;
		// this current session needs no exchange. Ownership then transfers.
		assert!(matches!(check(&origin, &secrets, false, &mut owner).0, Check::Refreshed(_)));
		assert!(owner.pending.is_none());
		assert!(
			Stored::load(&secrets)
				.expect("load")
				.is_some_and(|kept| kept == fresh)
		);
		assert!(matches!(check(&origin, &secrets, false, &mut other).0, Check::Refreshed(_)));
		assert_eq!(
			listener
				.accept()
				.expect_err("no unnecessary exchange")
				.kind(),
			io::ErrorKind::WouldBlock
		);
	}

	/// Answers one token request on `listener` with `status` and `body`.
	fn answer_token(listener: &TcpListener, status: u16, body: &str) {
		let (mut stream, _) = listener.accept().expect("token request");
		let complete = |request: &[u8]| {
			let text = String::from_utf8_lossy(request);
			let Some((head, body)) = text.split_once("\r\n\r\n") else {
				return false;
			};
			let length = head
				.lines()
				.filter_map(|line| line.split_once(':'))
				.find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
				.and_then(|(_, value)| value.trim().parse::<usize>().ok());
			body.len() >= length.unwrap_or(0)
		};
		let (mut request, mut chunk) = (Vec::new(), [0; 1024]);
		while !complete(&request) {
			let read = stream.read(&mut chunk).expect("read token request");
			assert!(read > 0, "token request cut short");
			request.extend_from_slice(&chunk[..read]);
		}
		let reason = if status == 200 { "OK" } else { "Bad Request" };
		write!(
			stream,
			"HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: \
			 {}\r\nConnection: close\r\n\r\n{body}",
			body.len()
		)
		.expect("answer token request");
	}

	#[test]
	fn a_guest_never_ends_or_downgrades_the_session_the_issuer_refuses() {
		let tmp = tempfile::tempdir().expect("tempdir");
		let (secrets, stored) = signed_in();
		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("listen");
		let origin = format!("http://{}", listener.local_addr().expect("address"));
		let mut guest = Session { role: Role::Guest, ..session(Some(tmp.path())) };
		std::thread::scope(|scope| {
			let issuer = stencil_thread::Builder::new("test-issuer", stencil_thread::Qos::User)
				.spawn_scoped(scope, || {
					answer_token(&listener, 400, r#"{"error":"invalid_grant"}"#);
					answer_token(&listener, 400, r#"{"error":"access_denied"}"#);
					answer_token(&listener, 400, r#"{"error":"invalid_grant"}"#);
				})
				.expect("spawn issuer");
			assert!(matches!(check(&origin, &secrets, true, &mut guest), (Check::SignedOut, None)));
			assert!(matches!(check(&origin, &secrets, true, &mut guest), (Check::SignedOut, None)));
			assert_eq!(Stored::load(&secrets).expect("load"), Some(stored.clone()));
			// A window's worker ends it.
			let mut owner = session(Some(tmp.path()));
			assert!(matches!(check(&origin, &secrets, true, &mut owner), (Check::SignedOut, None)));
			assert_eq!(Stored::load(&secrets).expect("load"), None);
			issuer.join().expect("issuer");
		});
	}

	#[test]
	fn access_tokens_are_reused_while_they_last_and_the_account_holds() {
		let tmp = tempfile::tempdir().expect("tempdir");
		let (secrets, stored) = signed_in();
		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("listen");
		let origin = format!("http://{}", listener.local_addr().expect("address"));
		let mut guest = Session { role: Role::Guest, ..session(Some(tmp.path())) };
		std::thread::scope(|scope| {
			let issuer = stencil_thread::Builder::new("test-issuer", stencil_thread::Qos::User)
				.spawn_scoped(scope, || {
					answer_token(&listener, 200, r#"{"access_token":"a1","expires_in":3600}"#);
					answer_token(&listener, 200, r#"{"access_token":"a2","expires_in":60}"#);
				})
				.expect("spawn issuer");
			let first = check(&origin, &secrets, true, &mut guest)
				.1
				.expect("a token");
			assert_eq!(first.token, "a1");
			assert_eq!(guest.reusable(&secrets), Some(first.clone()));
			// Another process rotating the session leaves the token good.
			Stored { refresh_token: Some(String::from("test-refresh-elsewhere")), ..stored.clone() }
				.save(&secrets)
				.expect("rotate elsewhere");
			assert_eq!(guest.reusable(&secrets), Some(first));
			// Another account, a session without a refresh token, none: never
			// the old token.
			let other = Account { sub: String::from("test-other"), ..Account::default() };
			for changed in [
				Some(Stored { account: other, ..stored.clone() }),
				Some(Stored { refresh_token: None, ..stored.clone() }),
				None,
			] {
				match changed {
					Some(changed) => changed.save(&secrets).expect("change session"),
					None => Stored::delete(&secrets).expect("sign out"),
				}
				assert_eq!(guest.reusable(&secrets), None);
			}
			// A token about to expire is never handed out again.
			stored.save(&secrets).expect("sign in again");
			let second = check(&origin, &secrets, true, &mut guest).1;
			assert_eq!(second.map(|access| access.token).as_deref(), Some("a2"));
			assert_eq!(guest.reusable(&secrets), None);
			issuer.join().expect("issuer");
		});
	}

	#[test]
	fn unavailable_issuer_keeps_the_saved_session_and_releases_ownership() {
		let tmp = tempfile::tempdir().expect("tempdir");
		let (secrets, stored) = signed_in();
		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("listen");
		let origin = format!("http://{}", listener.local_addr().expect("address"));
		drop(listener);
		let mut owner = session(Some(tmp.path()));
		let (result, token) = check(&origin, &secrets, true, &mut owner);
		assert!(matches!(result, Check::Unreachable(_)));
		assert!(token.is_none());
		assert!(
			Stored::load(&secrets)
				.expect("load")
				.is_some_and(|kept| kept == stored)
		);
		session(Some(tmp.path()))
			.lock()
			.expect("released after network failure");
	}

	#[test]
	fn sign_out_reuses_the_lock_of_an_unsaved_session() {
		let tmp = tempfile::tempdir().expect("tempdir");
		let (secrets, stored) = signed_in();
		let mut owner = session(Some(tmp.path()));
		owner.lock().expect("own session");
		owner.pending =
			Some(Stored { refresh_token: Some(String::from("test-unsaved-successor")), ..stored });
		let revoke = sign_out(&secrets, &mut owner).expect("sign out");
		assert_eq!(revoke.as_deref(), Some("test-unsaved-successor"));
		assert!(owner.pending.is_none());
		assert!(Stored::load(&secrets).expect("load").is_none());
		session(Some(tmp.path()))
			.lock()
			.expect("released after sign-out");
	}

	#[test]
	fn callback_reads_code_and_errors() {
		assert_eq!(
			parse_callback("GET", "/callback?code=a%2Bb&state=s1", STATE),
			Callback::Code(String::from("a+b"))
		);
		assert_eq!(
			parse_callback(
				"GET",
				"/callback?error=access_denied&error_description=Not+yet%21&state=s1",
				STATE
			),
			Callback::Error {
				code:        String::from("access_denied"),
				description: Some(String::from("Not yet!")),
			}
		);
		assert_eq!(
			parse_callback("GET", "/callback?error=server_error&state=s1", STATE),
			Callback::Error { code: String::from("server_error"), description: None }
		);
		assert!(matches!(parse_callback("GET", "/callback?state=s1", STATE), Callback::Error { .. }));
	}

	#[test]
	fn callback_rejects_other_requests_and_foreign_state() {
		assert_eq!(parse_callback("GET", "/favicon.ico", STATE), Callback::Other);
		assert_eq!(parse_callback("POST", "/callback?code=x&state=s1", STATE), Callback::Other);
		assert_eq!(parse_callback("GET", "/callbackx?code=x&state=s1", STATE), Callback::Other);
		assert_eq!(
			parse_callback("GET", "/callback?code=x&state=s2", STATE),
			Callback::StateMismatch
		);
		assert_eq!(parse_callback("GET", "/callback?code=x", STATE), Callback::StateMismatch);
		// An error with a foreign state must not end this sign-in either.
		assert_eq!(
			parse_callback("GET", "/callback?error=access_denied&state=nope", STATE),
			Callback::StateMismatch
		);
	}

	#[test]
	fn token_errors_classify_by_code() {
		let body = br#"{"error":"access_denied","error_description":"Not now"}"#;
		assert_eq!(classify(400, body), TokenError::Invalid(String::from("Not now")));
		assert!(matches!(classify(400, br#"{"error":"invalid_grant"}"#), TokenError::Invalid(_)));
		assert!(matches!(classify(400, br#"{"error":"invalid_request"}"#), TokenError::Transient(_)));
		assert!(matches!(classify(503, b"<html>down</html>"), TokenError::Transient(_)));
		assert!(matches!(classify(500, br#"{"error":"server_error"}"#), TokenError::Transient(_)));
	}

	#[test]
	fn id_token_claims_decode_without_padding() {
		let payload = URL_SAFE_NO_PAD.encode(
			br#"{"sub":"u_1","preferred_username":"ada","name":"Ada L\u00f6ve","email":"ada@x.io","email_verified":true,"picture":"https://auth.stencil.so/avatars/u_1/9f86.png"}"#,
		);
		let account = claims(&format!("eyJhbGciOiJSUzI1NiJ9.{payload}.sig")).expect("claims");
		assert_eq!(account, Account {
			sub:      String::from("u_1"),
			username: String::from("ada"),
			name:     String::from("Ada Löve"),
			email:    String::from("ada@x.io"),
			picture:  String::from("https://auth.stencil.so/avatars/u_1/9f86.png"),
		});
		assert!(claims("not-a-jwt").is_err());
		let no_sub = URL_SAFE_NO_PAD.encode(br#"{"name":"x"}"#);
		assert!(claims(&format!("h.{no_sub}.s")).is_err());
	}

	#[test]
	fn stored_round_trips_and_goes_stale_after_a_day() {
		let secrets = stencil_secrets::secrets();
		let stored = Stored {
			refresh_token: Some(String::from("rt")),
			account:       Account {
				sub: String::from("u"),
				username: String::from("ada"),
				..Account::default()
			},
			checked:       1_000_000,
			claims:        CLAIMS,
		};
		stored.save(&secrets).expect("save");
		assert_eq!(Stored::load(&secrets).expect("load"), Some(stored.clone()));
		let day = CHECK_EVERY.as_secs();
		assert!(!stored.is_stale(1_000_000 + day));
		assert!(stored.is_stale(1_000_000 + day + 1));
		assert!(stored.is_stale(999_999));
		Stored::delete(&secrets).expect("delete");
		assert_eq!(Stored::load(&secrets).expect("load"), None);
	}

	#[test]
	fn sessions_stored_before_pictures_load_stale() {
		let stored: Stored =
			serde_json::from_str(r#"{"refresh_token":"rt","sub":"u","username":"ada","checked":7}"#)
				.expect("an old blob loads");
		assert_eq!(stored.account.username, "ada");
		assert_eq!(stored.account.picture, "");
		assert!(stored.is_stale(8), "a session without the picture claim refreshes at launch");
	}
}
