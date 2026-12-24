//! `tern remote doctor`: tests each layer between a client and a host on its
//! own and prints one line per check — `ok`, `warn`, `FAIL` with the fix, or
//! `skip` — so "it does not connect" becomes the one layer that fails.
//!
//! - `tern remote doctor [user@]HOST` (the client): the host spec and its
//!   address; the keys this machine would offer (the agent, each key's
//!   algorithm and fingerprint, unsupported and skipped ones flagged); UDP to
//!   the host's port; the relay (through the proxy the environment names) and
//!   whether the host is linked to it; the host key against `known_hosts`; then
//!   a real authentication ([`client::probe`](super::client::probe)), which
//!   names the stage the host refused at and the keys offered. A host whose key
//!   is not pinned yet gets no hello (it would learn the offered keys): pin it
//!   first, as on first contact.
//! - `tern remote doctor --host` (on the host; as root for the system service's
//!   files): the policy the service reads, one key's way through it and
//!   `authorized_keys` (`--key SHA256:… --user NAME`), the host key and
//!   endpoint id, the service unit, who holds the UDP port (a stale process by
//!   pid), the PAM profile, and the relay. A Windows host has the user service
//!   alone: its sign-in entry and control pipe stand for the unit, and the port
//!   check says whether the port is taken, not by whom.
//!
//! The checks run one after another with short timeouts; the exit status is
//! nonzero when any fails.

use std::{
	fmt::{self, Write as _},
	net::{SocketAddr, ToSocketAddrs as _},
	process::ExitCode,
	sync::Arc,
	time::Duration,
};

use parking_lot::Mutex;
use stencil_net::{
	Interfaces, Network, NodeId, PathKind,
	infra::Infra,
	pins::KnownHosts,
	proof::{self, agent, ssh::KeySource, ssh_config},
	punch::{Method, MethodOutcome, Nat},
	relay::{RelayError, diag},
	tls::{self, Presented},
};

use super::{ConnectError, DenialStage, HostSpec, Options, client, profile, spec};

/// How long UDP gets to answer.
const UDP_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the relay gets to answer, and to route to the host.
const RELAY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the authentication probe gets.
const AUTH_TIMEOUT: Duration = Duration::from_secs(8);
/// How long a connection made through the relay gets, after the login, to
/// move to a direct path: the client probes the host's addresses at once
/// and again every 5 s.
const DIRECT_WAIT: Duration = Duration::from_secs(7);
/// What to tell someone whose relayed connection stayed relayed.
const DIRECT_HINT: &str = "UDP between this machine and the host does not get through (Wi-Fi \
                           client isolation, a guest network, a firewall), or Local Network \
                           access is off for Tern (iOS/macOS: Settings › Privacy & Security › \
                           Local Network); the relay carries the session meanwhile";

/// How a check came out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
	/// Fine.
	Ok,
	/// Worth knowing, not in the way.
	Warn,
	/// In the way: the exit status says so.
	Fail,
	/// Not run (nothing to check, or an earlier failure decides it).
	Skip,
}

/// One check's outcome: one line.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Check {
	/// How it came out.
	status: Status,
	/// What was checked.
	name:   &'static str,
	/// What was found.
	detail: String,
	/// What to do about it.
	fix:    Option<String>,
}

impl Check {
	/// A check that passed.
	fn ok(name: &'static str, detail: impl Into<String>) -> Self {
		Self { status: Status::Ok, name, detail: detail.into(), fix: None }
	}

	/// A finding that does not fail the run.
	fn warn(name: &'static str, detail: impl Into<String>) -> Self {
		Self { status: Status::Warn, name, detail: detail.into(), fix: None }
	}

	/// A check that failed.
	fn fail(name: &'static str, detail: impl Into<String>) -> Self {
		Self { status: Status::Fail, name, detail: detail.into(), fix: None }
	}

	/// A check not run.
	fn skip(name: &'static str, detail: impl Into<String>) -> Self {
		Self { status: Status::Skip, name, detail: detail.into(), fix: None }
	}

	/// With what to do about it.
	fn fix(mut self, fix: impl Into<String>) -> Self {
		self.fix = Some(fix.into());
		self
	}
}

impl fmt::Display for Check {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let status = match self.status {
			Status::Ok => stencil_i18n::tr!("daemon.remote_doctor.status_ok"),
			Status::Warn => stencil_i18n::tr!("daemon.remote_doctor.status_warn"),
			Status::Fail => stencil_i18n::tr!("daemon.remote_doctor.status_fail"),
			Status::Skip => stencil_i18n::tr!("daemon.remote_doctor.status_skip"),
		};
		write!(f, "{status} {:<12} {}", self.name, self.detail)?;
		match &self.fix {
			Some(fix) => write!(
				f,
				"{}",
				stencil_i18n::tr!("daemon.remote_doctor.fix", fix = stencil_i18n::Arg::display(&fix),)
			),
			None => Ok(()),
		}
	}
}

/// The checks so far, each printed as it comes (some wait on timeouts).
#[derive(Default)]
struct Report {
	/// Every check, in order.
	checks: Vec<Check>,
	/// Whether to print each one.
	echo:   bool,
}

impl Report {
	/// A report printing to standard output.
	const fn printing() -> Self {
		Self { checks: Vec::new(), echo: true }
	}

	/// Records (and prints) `check`; its status.
	fn add(&mut self, check: Check) -> Status {
		if self.echo {
			stencil_trace::outln!("{check}");
		}
		let status = check.status;
		self.checks.push(check);
		status
	}

	/// Whether no check failed.
	fn passed(&self) -> bool {
		self.checks.iter().all(|c| c.status != Status::Fail)
	}

	/// The exit status: failure when any check failed.
	fn exit(&self) -> ExitCode {
		if self.passed() {
			ExitCode::SUCCESS
		} else {
			ExitCode::FAILURE
		}
	}
}

/// The usage line.
#[cfg(unix)]
fn usage() -> std::borrow::Cow<'static, str> {
	stencil_i18n::tr!("daemon.remote_doctor.usage_1_1")
}

/// The usage line: a Windows host has the user service alone.
#[cfg(windows)]
fn usage() -> std::borrow::Cow<'static, str> {
	stencil_i18n::tr!("daemon.remote_doctor.usage_2_1")
}

/// `tern remote doctor …`.
pub(super) fn main(args: &[String]) -> ExitCode {
	let _span = tracing::debug_span!("remote_doctor").entered();
	match args {
		[flag, rest @ ..] if flag == "--host" => host::main(rest),
		[target] if !target.starts_with('-') => client_main(target, false),
		[flag, target] if flag == "--punch" && !target.starts_with('-') => client_main(target, true),
		[target, flag] if flag == "--punch" && !target.starts_with('-') => client_main(target, true),
		_ => {
			stencil_trace::errln!("{}", usage());
			ExitCode::from(2)
		},
	}
}

/// `tern remote doctor [--punch] [user@]HOST`: with `punch`, also probes
/// each way of punching a direct path to the host.
fn client_main(target: &str, punch: bool) -> ExitCode {
	let mut report = Report::printing();
	let Some((spec, addr, network)) = resolve(target, &mut report) else {
		return report.exit();
	};
	let runtime = match tokio::runtime::Builder::new_current_thread()
		.enable_all()
		.build()
	{
		Ok(runtime) => runtime,
		Err(error) => {
			stencil_trace::errln!(
				"{}",
				stencil_i18n::tr!(
					"daemon.remote_doctor.doctor",
					error = stencil_i18n::Arg::display(&error),
				)
			);
			return ExitCode::FAILURE;
		},
	};
	identities(&spec, network, &mut report);
	let known = KnownHosts::at(Options::default().known_hosts);
	let by_id = spec.endpoint_id();
	// What the host presents: reached by endpoint id, the id is the key.
	let seen = match (by_id, addr) {
		(Some(id), _) => {
			report.add(Check::skip(
				"udp",
				stencil_i18n::tr!("daemon.remote_doctor.reached_endpoint_id_through_relay_udp",),
			));
			Some(id.fingerprint())
		},
		(None, Some(addr)) => {
			let trusted = known
				.pinned(&spec.authority())
				.into_iter()
				.chain(
					known
						.entries()
						.iter()
						.filter_map(|(authority, _)| spec::endpoint_id(authority))
						.map(|id| id.fingerprint()),
				)
				.collect();
			let answer = runtime.block_on(udp(addr, trusted));
			let id = known_id(&known, &spec, answer.as_ref().ok().map(String::as_str));
			report.add(udp_check(&spec, addr, network, &answer, id.as_deref()));
			answer.ok()
		},
		(None, None) => {
			report.add(Check::skip("udp", stencil_i18n::tr!("daemon.remote_doctor.no_address_try")));
			None
		},
	};
	let id = match by_id {
		Some(_) => Some(spec.host.clone()),
		None => known_id(&known, &spec, seen.as_deref()),
	};
	relay_checks(&runtime, id.as_deref(), by_id.is_some(), punch, &mut report);
	let trusted = report.add(host_key_check(&spec, &known, seen.as_deref())) == Status::Ok;
	if trusted {
		let (auth, direct) = auth_check(&spec, by_id.is_some());
		report.add(auth);
		if let Some(direct) = direct {
			report.add(direct);
		}
	} else {
		report.add(Check::skip(
			"auth",
			stencil_i18n::tr!("daemon.remote_doctor.tried_host_key_must_pinned_vouched",),
		));
	}
	report.exit()
}

/// The host spec `target` names — a saved host's display name, else
/// `[user@]host[:port]` or `[user@]<endpoint id>` — and, reached directly,
/// its first address and the private network that is on, if any.
fn resolve(
	target: &str,
	report: &mut Report,
) -> Option<(HostSpec, Option<SocketAddr>, Option<Network>)> {
	let saved = spec::hosts().into_iter().find(|h| {
		h.name
			.as_deref()
			.is_some_and(|n| n.eq_ignore_ascii_case(target))
	});
	let (spec, via) = match saved {
		Some(saved) => (
			saved.spec,
			stencil_i18n::tr!("daemon.remote_doctor.saved_host", target = format!("{:?}", target),),
		),
		None => match target.parse::<HostSpec>() {
			Ok(spec) => (spec, String::new()),
			Err(error) => {
				report
					.add(Check::fail("spec", format!("{target:?}: {error}")).fix(stencil_i18n::tr!(
						"daemon.remote_doctor.name_user_host_port_user_endpoint"
					)));
				return None;
			},
		},
	};
	if spec.endpoint_id().is_some() {
		report.add(Check::ok(
			"spec",
			stencil_i18n::tr!(
				"daemon.remote_doctor.endpoint_id_reached_through_relay",
				spec = stencil_i18n::Arg::display(&spec),
				via = stencil_i18n::Arg::display(&via),
			),
		));
		return Some((spec, None, None));
	}
	let first = (spec.host.as_str(), spec.port)
		.to_socket_addrs()
		.map_err(|e| e.to_string())
		.and_then(|mut addrs| {
			addrs
				.next()
				.ok_or_else(|| stencil_i18n::tr!("daemon.remote_doctor.no_address",).into_owned())
		});
	match first {
		Ok(addr) => {
			let network = Interfaces::current().toward(addr);
			let over = network.map_or_default(|network| {
				stencil_i18n::tr!(
					"daemon.remote_doctor.message",
					network = stencil_i18n::Arg::display(&network),
				)
			});
			report.add(Check::ok(
				"spec",
				stencil_i18n::tr!(
					"daemon.remote_doctor.reached_udp",
					spec = stencil_i18n::Arg::display(&spec),
					via = stencil_i18n::Arg::display(&via),
					addr = stencil_i18n::Arg::display(&addr),
					over = stencil_i18n::Arg::display(&over),
				),
			));
			Some((spec, Some(addr), network))
		},
		Err(why) => {
			report.add(unresolved(&spec, &why));
			Some((spec, None, None))
		},
	}
}

/// A host name that resolves to nothing.
fn unresolved(spec: &HostSpec, why: &str) -> Check {
	Check::fail(
		"spec",
		stencil_i18n::tr!(
			"daemon.remote_doctor.resolve",
			host = stencil_i18n::Arg::display(&spec.host),
			why = stencil_i18n::Arg::display(&why),
		),
	)
	.fix(stencil_i18n::tr!("daemon.remote_doctor.looks_names_up_dns_ssh_config"))
}

/// The keys this machine offers `spec`'s host (over `network` when reached
/// on one), as connecting gathers them.
fn identities(spec: &HostSpec, network: Option<Network>, report: &mut Report) {
	let home = crate::session::home_dir();
	let ssh = ssh_config::lookup(&home, &spec.host, spec.user.as_deref());
	let socket = client::agent_socket(&ssh);
	report.add(match &socket {
		None => {
			Check::warn("agent", stencil_i18n::tr!("daemon.remote_doctor.no_ssh_agent_ssh_auth_sock",))
		},
		Some(path) => match agent::connect(path).and_then(|mut a| a.identities()) {
			Ok(keys) => Check::ok(
				"agent",
				stencil_i18n::tr!(
					"daemon.remote_doctor.answers_keys",
					path = stencil_i18n::Arg::display(&path.display()),
					keys = stencil_i18n::Arg::display(&keys.len()),
				),
			),
			Err(error) => Check::warn("agent", format!("{}: {error}", path.display())).fix(
				stencil_i18n::tr!("daemon.remote_doctor.socket_stale_tmux_after_reattaching_eval"),
			),
		},
	});
	let (credentials, skipped) = match proof::ssh::inventory(
		&KeySource::Auto,
		socket.as_deref(),
		&ssh,
		&home,
		client::preferred_keys(&KeySource::Auto),
	) {
		Ok(found) => found,
		Err(error) => {
			report.add(Check::fail("keys", error.to_string()));
			return;
		},
	};
	for credential in &credentials {
		let key = credential.public();
		let comment = match key.comment() {
			"" => String::new(),
			comment => format!(" {comment}"),
		};
		let fingerprint = proof::ssh::fingerprint(key);
		report.add(Check::ok("key", format!("{} {fingerprint}{comment}", key.algorithm())));
	}
	// The agent itself, unreachable, has its line above.
	for skipped in skipped.iter().filter(|s| s.key != "ssh-agent") {
		report.add(
			Check::warn(
				"key",
				stencil_i18n::tr!(
					"daemon.remote_doctor.offered",
					key = stencil_i18n::Arg::display(&skipped.key),
					reason = stencil_i18n::Arg::display(&skipped.reason),
				),
			)
			.fix(stencil_i18n::tr!("daemon.remote_doctor.use_ed25519_ecdsa_rsa_2048_bits")),
		);
	}
	if credentials.is_empty() {
		report.add(no_keys(network));
	}
}

/// The line for having no SSH key to offer a host reached over `network`
/// (`None`: on none, by endpoint id, or unresolved): in the way unless it
/// is the tailnet, where connecting offers this machine's Tailscale
/// identity instead (the authentication check says whether the host takes
/// it). Cloudflare Mesh says nothing of who connects.
fn no_keys(network: Option<Network>) -> Check {
	let fix = "`ssh-add` your key, or name it with IdentityFile in ~/.ssh/config (Tern reads \
	           unencrypted key files only; encrypted ones go in the agent)";
	match network {
		Some(Network::Tailscale) => Check::warn(
			"keys",
			"no SSH keys: the host is on the tailnet, so this machine's Tailscale identity is \
			 offered instead",
		)
		.fix(stencil_i18n::tr!(
			"daemon.remote_doctor.if_host_s_policy_takes_ssh",
			fix = stencil_i18n::Arg::display(&fix),
		)),
		Some(Network::Mesh) => Check::fail(
			"keys",
			"nothing to log in with: Cloudflare Mesh does not say who connects, so the host takes \
			 SSH keys only",
		)
		.fix(fix),
		None => Check::fail("keys", stencil_i18n::tr!("daemon.remote_doctor.nothing_log")).fix(fix),
	}
}

/// Asks `addr` for a QUIC handshake: the key it presents (its fingerprint)
/// proves UDP gets there and back. Nothing past the TLS handshake is sent;
/// a key in `trusted` (pinned, or vouched for) completes it, so the
/// connection closes as any other does, and any other key aborts it.
async fn udp(addr: SocketAddr, trusted: Vec<String>) -> Result<String, String> {
	let local = if addr.is_ipv6() {
		SocketAddr::from(([0u16; 8], 0))
	} else {
		SocketAddr::from(([0u8; 4], 0))
	};
	let endpoint = noq::Endpoint::client(local).map_err(|e| e.to_string())?;
	let seen = Arc::new(Mutex::new(None));
	let config =
		tls::client_config(trusted.clone(), Arc::clone(&seen), &profile::tls(UDP_TIMEOUT, true))
			.map_err(|e| e.to_string())?;
	let connecting = endpoint
		.connect_with(config, addr, "tern")
		.map_err(|e| e.to_string())?;
	let outcome = tokio::time::timeout(UDP_TIMEOUT, connecting).await;
	if let Ok(Ok(conn)) = &outcome {
		conn.close(0u32.into(), b"doctor");
	}
	let _ = tokio::time::timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
	let presented = seen.lock().take();
	match (presented, outcome) {
		// A new key its pinned old one vouched for answers as the pinned
		// one: the next connection moves the pin to it.
		(Some(Presented { alias: Some(alias), .. }), _) if trusted.contains(&alias.fingerprint()) => {
			Ok(alias.fingerprint())
		},
		(Some(presented), _) => Ok(presented.fingerprint),
		(None, Err(_)) => Err(String::from("timeout")),
		(None, Ok(Err(error))) => Err(error.to_string()),
		(None, Ok(Ok(_))) => {
			Err(stencil_i18n::tr!("daemon.remote_doctor.host_presented_no_key",).into_owned())
		},
	}
}

/// The UDP check's line: `answer` is [`udp`]'s from `addr`, reached over
/// `network`; `id` the host's endpoint id if known.
fn udp_check(
	spec: &HostSpec,
	addr: SocketAddr,
	network: Option<Network>,
	answer: &Result<String, String>,
	id: Option<&str>,
) -> Check {
	let port = addr.port();
	let instead = match id {
		Some(id) => stencil_i18n::tr!(
			"daemon.remote_doctor.reach_endpoint_id_through_relay_instead",
			value_1 =
				stencil_i18n::Arg::display(&(spec.user.as_deref().map_or_default(|u| format!("{u}@")))),
			id = stencil_i18n::Arg::display(&id),
		),
		None => stencil_i18n::tr!("daemon.remote_doctor.reach_endpoint_id_through_relay_instead_2",)
			.into_owned(),
	};
	match answer {
		Ok(_) => Check::ok(
			"udp",
			stencil_i18n::tr!(
				"daemon.remote_doctor.answers_udp_quic",
				addr = stencil_i18n::Arg::display(&addr),
				port = stencil_i18n::Arg::display(&port),
			),
		),
		Err(why) if why == "timeout" && network == Some(Network::Mesh) => Check::fail(
			"udp",
			stencil_i18n::tr!(
				"daemon.remote_doctor.no_answer_udp_cloudflare_mesh_s",
				port = stencil_i18n::Arg::display(&port),
				addr = stencil_i18n::Arg::display(&addr),
				as_secs = stencil_i18n::Arg::display(&UDP_TIMEOUT.as_secs()),
			),
		)
		.fix(stencil_i18n::tr!(
			"daemon.remote_doctor.let_udp_through_turn_gateway_s",
			instead = stencil_i18n::Arg::display(&instead),
			port = stencil_i18n::Arg::display(&port),
		)),
		Err(why) if why == "timeout" => Check::fail(
			"udp",
			stencil_i18n::tr!(
				"daemon.remote_doctor.no_answer_udp_s_firewall_nat",
				port = stencil_i18n::Arg::display(&port),
				addr = stencil_i18n::Arg::display(&addr),
				as_secs = stencil_i18n::Arg::display(&UDP_TIMEOUT.as_secs()),
			),
		)
		.fix(stencil_i18n::tr!(
			"daemon.remote_doctor.let_udp_through",
			instead = stencil_i18n::Arg::display(&instead),
			port = stencil_i18n::Arg::display(&port),
		)),
		Err(why) => Check::fail(
			"udp",
			stencil_i18n::tr!(
				"daemon.remote_doctor.udp",
				port = stencil_i18n::Arg::display(&port),
				addr = stencil_i18n::Arg::display(&addr),
				why = stencil_i18n::Arg::display(&why),
			),
		)
		.fix(instead),
	}
}

/// The endpoint id `known_hosts` vouches for `spec`'s host with: the
/// pinned endpoint id whose key is the one pinned for (or, unpinned,
/// presented by) the host.
fn known_id(known: &KnownHosts, spec: &HostSpec, seen: Option<&str>) -> Option<String> {
	let key = known
		.pinned(&spec.authority())
		.or_else(|| seen.map(str::to_owned))?;
	known.entries().into_iter().find_map(|(authority, _)| {
		let id = spec::endpoint_id(&authority)?;
		(id.fingerprint() == key).then_some(authority)
	})
}

/// The relay, and whether the host with endpoint id `id` (when known) is
/// linked to it. Either failing fails the run when the host is reached by
/// endpoint id (`needed`), through the relay; else they warn. With
/// `punch`, also probes every way of punching a direct path to the host.
fn relay_checks(
	runtime: &tokio::runtime::Runtime,
	id: Option<&str>,
	needed: bool,
	punch: bool,
	report: &mut Report,
) {
	let infra = super::relay::infra();
	let probed = runtime.block_on(diag::probe_relay(&infra, RELAY_TIMEOUT));
	report.add(relay_check(&infra, &probed, needed));
	let Some((id, peer)) = id.and_then(|id| Some((id, spec::endpoint_id(id)?))) else {
		report.add(Check::skip(
			"linked",
			"no endpoint id known for this host (connect once by endpoint id to pin it)",
		));
		return;
	};
	let client = match super::relay::client() {
		Ok(client) => client,
		Err(error) => {
			report.add(Check::warn(
				"linked",
				stencil_i18n::tr!(
					"daemon.remote_doctor.no_relay_client",
					error = stencil_i18n::Arg::display(&error),
				),
			));
			return;
		},
	};
	let url = client
		.url()
		.map_or_else(|| relay_name(&infra), ToString::to_string);
	let link = client.link.clone();
	let reach = client
		.runtime
		.spawn(async move { link.reach(peer, RELAY_TIMEOUT).await });
	report.add(match runtime.block_on(reach) {
		Ok(reached) => linked_check(id, &url, &reached, needed),
		Err(error) => Check::warn("linked", format!("{url}: {error}")),
	});
	if client.link.is_v3() {
		let info = client.punch.host_info();
		if info.nat != Nat::Unknown {
			let public = info
				.public_v4
				.map_or_else(|| String::from("no public IPv4"), |ip| ip.to_string());
			report.add(Check::ok("nat", format!("{} ({public})", info.nat)));
		}
	}
	if punch {
		report.add(punch_check(runtime, &client, peer));
	}
}

/// How long `--punch` gives each method.
const PUNCH_PER_METHOD: Duration = Duration::from_secs(4);

/// Probes every way of punching a direct path from `client` to `peer`,
/// prints the table, and sums it up in one line.
fn punch_check(
	runtime: &tokio::runtime::Runtime,
	client: &super::relay::Client,
	peer: NodeId,
) -> Check {
	let seen = Arc::new(Mutex::new(None));
	let config = match tls::client_config(
		vec![peer.fingerprint()],
		seen,
		&profile::tls(PUNCH_PER_METHOD, true),
	) {
		Ok(config) => config,
		Err(error) => return Check::warn("punch", error.to_string()),
	};
	let puncher = client.punch.clone();
	let probe = client
		.runtime
		.spawn(async move { puncher.probe(peer, config, "tern", PUNCH_PER_METHOD).await });
	match runtime.block_on(probe) {
		Ok(Ok(report)) => {
			stencil_trace::outln!("{report}");
			let tried = report
				.results
				.iter()
				.filter(|(method, outcome)| {
					*method != Method::Relay && !matches!(outcome, MethodOutcome::Skipped { .. })
				})
				.count();
			let reached = report
				.results
				.iter()
				.filter(|(method, outcome)| {
					*method != Method::Relay && matches!(outcome, MethodOutcome::Ok { .. })
				})
				.count();
			let detail = format!(
				"{reached}/{tried} direct methods reached the host (local NAT {}, host NAT {})",
				report.local_nat, report.peer_nat
			);
			if reached > 0 {
				Check::ok("punch", detail)
			} else {
				Check::warn("punch", detail)
			}
		},
		Ok(Err(error)) => {
			Check::warn("punch", format!("{error} (local NAT {})", client.punch.host_info().nat))
		},
		Err(error) => Check::warn("punch", error.to_string()),
	}
}

/// A check that failed when it is `needed`, else a warning.
fn bad(needed: bool, name: &'static str, detail: String) -> Check {
	if needed {
		Check::fail(name, detail)
	} else {
		Check::warn(name, detail)
	}
}

/// The relay `infra` names, for the lines: its URL, or that there is none.
fn relay_name(infra: &Infra) -> String {
	infra.relay.as_ref().map_or_else(
		|| stencil_i18n::tr!("daemon.remote_doctor.no_relay",).into_owned(),
		|target| target.url.to_string(),
	)
}

/// `error` with its causes: the relay's errors name the step that failed,
/// their sources why.
fn explain(error: &RelayError) -> String {
	let mut text = error.to_string();
	let mut source = std::error::Error::source(error);
	while let Some(cause) = source {
		let _ = write!(text, ": {cause}");
		source = std::error::Error::source(cause);
	}
	text
}

/// The relay check's line: `probed` is what [`diag::probe_relay`] found
/// of `infra`'s relay. Unreachable, it fails the run when `needed`, else
/// warns, with [`diag::hint_localized`] as the fix.
fn relay_check(infra: &Infra, probed: &Result<(), RelayError>, needed: bool) -> Check {
	let name = relay_name(infra);
	match probed {
		Ok(()) => {
			let way = match infra
				.relay
				.as_ref()
				.map(|target| infra.proxy.for_target(&target.url))
			{
				Some(Ok(Some(mut proxy))) => {
					// Credentials stay out of the output.
					let _ = proxy.set_username("");
					let _ = proxy.set_password(None);
					stencil_i18n::tr!(
						"daemon.remote_doctor.through_proxy",
						proxy = stencil_i18n::Arg::display(&proxy),
					)
				},
				_ => String::from("directly"),
			};
			Check::ok(
				"relay",
				stencil_i18n::tr!(
					"daemon.remote_doctor.reachable_https",
					name = stencil_i18n::Arg::display(&name),
					way = stencil_i18n::Arg::display(&way),
				),
			)
		},
		Err(error) => bad(needed, "relay", format!("{name}: {}", explain(error)))
			.fix(diag::hint_localized(error)),
	}
}

/// The line for whether the relay at `url` routes to endpoint id `id`
/// (`reached`, the relay link's answer). The host not linked fails the
/// run when it is reached by endpoint id (`needed`); a relay that did not
/// answer only warns, since the relay check says why.
fn linked_check(
	id: &str,
	url: &str,
	reached: &Result<SocketAddr, RelayError>,
	needed: bool,
) -> Check {
	match reached {
		Ok(_) => Check::ok(
			"linked",
			stencil_i18n::tr!(
				"daemon.remote_doctor.endpoint_id_linked",
				id = stencil_i18n::Arg::display(&id),
				url = stencil_i18n::Arg::display(&url),
			),
		),
		Err(RelayError::NoPeer(_)) => bad(
			needed,
			"linked",
			stencil_i18n::tr!(
				"daemon.remote_doctor.host_linked_serve_running_there_relay",
				url = stencil_i18n::Arg::display(&url),
			),
		)
		.fix(stencil_i18n::tr!("daemon.remote_doctor.run_doctor_host_there_relay_check")),
		Err(error) => Check::warn("linked", format!("{url}: {}", explain(error)))
			.fix(diag::hint_localized(error)),
	}
}

/// The host key check: what the host presented (`seen`) against the pin.
/// [`Status::Ok`] when connecting would trust it without asking.
fn host_key_check(spec: &HostSpec, known: &KnownHosts, seen: Option<&str>) -> Check {
	let authority = spec.authority();
	let Some(seen) = seen else {
		return Check::skip("host key", "the host did not answer");
	};
	match known.pinned(&authority) {
		Some(pinned) if pinned == seen => Check::ok(
			"host key",
			stencil_i18n::tr!(
				"daemon.remote_doctor.one_pinned",
				seen = stencil_i18n::Arg::display(&seen),
				value_1 = stencil_i18n::Arg::display(&(known.path().display())),
			),
		),
		Some(pinned) => Check::fail(
			"host key",
			stencil_i18n::tr!(
				"daemon.remote_doctor.host_presented_but_pinned_someone_may",
				seen = stencil_i18n::Arg::display(&seen),
				pinned = stencil_i18n::Arg::display(&pinned),
			),
		)
		.fix(stencil_i18n::tr!(
			"daemon.remote_doctor.if_host_s_key_replaced_purpose",
			seen = stencil_i18n::Arg::display(&seen),
			authority = stencil_i18n::Arg::display(&authority),
		)),
		None if spec.endpoint_id().is_some() => Check::ok(
			"host key",
			stencil_i18n::tr!(
				"daemon.remote_doctor.endpoint_id_key",
				seen = stencil_i18n::Arg::display(&seen),
			),
		),
		None => match known_id(known, spec, Some(seen)) {
			Some(id) => Check::ok(
				"host key",
				stencil_i18n::tr!(
					"daemon.remote_doctor.vouched_pinned_endpoint_id",
					seen = stencil_i18n::Arg::display(&seen),
					id = stencil_i18n::Arg::display(&id),
				),
			),
			None => Check::warn(
				"host key",
				stencil_i18n::tr!(
					"daemon.remote_doctor.pinned_yet",
					seen = stencil_i18n::Arg::display(&seen),
				),
			)
			.fix(stencil_i18n::tr!(
				"daemon.remote_doctor.check_what_host_key_prints_host",
				authority = stencil_i18n::Arg::display(&authority),
				seen = stencil_i18n::Arg::display(&seen),
			)),
		},
	}
}

/// The direct check's line: what the authentication probe of a host
/// reached through the relay saw of its connection's path after the login
/// (`seen`), having waited up to `within`.
fn direct_check(seen: &client::PathSeen, within: Duration) -> Check {
	match (seen.at_login, seen.direct_after) {
		(PathKind::Direct, _) => {
			Check::ok("direct", stencil_i18n::tr!("daemon.remote_doctor.direct_path_start",))
		},
		(PathKind::Relayed, Some(after)) => Check::ok(
			"direct",
			stencil_i18n::tr!(
				"daemon.remote_doctor.moved_relay_direct_path_ms_after",
				as_millis = stencil_i18n::Arg::display(&after.as_millis()),
			),
		),
		(PathKind::Relayed, None) => Check::warn(
			"direct",
			stencil_i18n::tr!(
				"daemon.remote_doctor.still_relay_s_after_login",
				as_secs = stencil_i18n::Arg::display(&within.as_secs()),
			),
		)
		.fix(DIRECT_HINT),
	}
}

/// Authenticates for real and says how it went; for a host reached by
/// endpoint id (`by_id`), also whether the connection moved from the relay
/// to a direct path ([`direct_check`]).
fn auth_check(spec: &HostSpec, by_id: bool) -> (Check, Option<Check>) {
	let options = Options { timeout: AUTH_TIMEOUT, ..Options::default() };
	let watch = by_id.then_some(DIRECT_WAIT);
	let error = match client::probe_with(spec, &options, watch) {
		Ok((identity, seen)) => {
			let auth = Check::ok(
				"auth",
				stencil_i18n::tr!(
					"daemon.remote_doctor.accepted",
					acting = stencil_i18n::Arg::display(&identity.acting()),
				),
			);
			return (auth, seen.map(|seen| direct_check(&seen, DIRECT_WAIT)));
		},
		Err(error) => error,
	};
	(auth_failed(&error), None)
}

/// The auth check's line for a failed login.
fn auth_failed(error: &ConnectError) -> Check {
	match error {
		// The denial says what to do (the host command to run, its log).
		ConnectError::Denied(denial) => {
			let (stage, fix) = match &denial.stage {
				DenialStage::Hello => {
					("refused at hello (no offered key both listed and allowed)", None)
				},
				DenialStage::Proof { .. } => (
					"refused the proof",
					Some(
						stencil_i18n::tr!(
							"daemon.remote_doctor.agent_declined_sign_confirmation_hardware_key",
						)
						.into_owned(),
					),
				),
				DenialStage::Session { user, .. } => (
					"refused at login",
					Some(stencil_i18n::tr!(
						"daemon.remote_doctor.host_sudo_doctor_host_checks_pam",
						value_1 = stencil_i18n::Arg::display(
							&(user.as_deref().map_or_default(|u| format!(" --user {u}")))
						),
					)),
				),
			};
			let check = Check::fail("auth", format!("{stage}: {denial}"));
			match fix {
				Some(fix) => check.fix(fix),
				None => check,
			}
		},
		ConnectError::Unsigned { .. } => Check::fail("auth", error.to_string()),
		ConnectError::NoCredentials(_) => Check::fail("auth", error.to_string())
			.fix(stencil_i18n::tr!("daemon.remote_doctor.ssh_add_key_host_authorizes",)),
		_ => Check::fail("auth", error.to_string())
			.fix(stencil_i18n::tr!("daemon.remote_doctor.see_failing_warning_checks_above",)),
	}
}

/// `tern remote doctor --host`: the service's side.
mod host {
	#[cfg(unix)]
	use std::process::{Command, Stdio};
	use std::{
		path::{Path, PathBuf},
		process::ExitCode,
	};

	use stencil_net::{
		NodeId, NodeKey,
		policy::{self, Method, Policy, Privilege},
		proof,
	};
	use stencil_os::user::Account;

	use super::{Check, RELAY_TIMEOUT, Report, diag, relay_check};
	#[cfg(windows)]
	use crate::daemon::remote::control::{self, Found};
	use crate::daemon::remote::{
		DEFAULT_PORT, HOST_KEYS, access, install, relay::default_infra, serve,
	};
	#[cfg(unix)]
	use crate::daemon::remote::{
		install::{SYSTEMD_UNIT, launchd_service},
		serve::{Authorized, Refusal, Verdict},
	};

	/// What a failed read of a file the service reads asks for.
	#[cfg(unix)]
	const UNREADABLE_FIX: &str = "run it as root: sudo tern remote doctor --host";
	/// What a failed read of a file the service reads asks for: a service
	/// started as administrator makes files only administrators read.
	#[cfg(windows)]
	const UNREADABLE_FIX: &str = "run it from an administrator's terminal (the service ran as \
	                              administrator), or give this user the file back";

	/// Parsed `--host` arguments.
	#[derive(Debug, Default)]
	struct Args {
		/// `--mode user` (`Some(true)`) or `--mode system`; else guessed.
		user:            Option<bool>,
		/// `--state-dir`.
		state_dir:       Option<PathBuf>,
		/// `--access`.
		access:          Option<PathBuf>,
		/// `--key`: a fingerprint or public key.
		key:             Option<String>,
		/// `--user`: the account to act as.
		target:          Option<String>,
		/// `--authorized-keys` (the user service's, as it was given).
		authorized_keys: Option<PathBuf>,
		/// `--port`: the service's UDP port.
		port:            Option<u16>,
	}

	/// Parses the arguments.
	fn parse(args: &[String]) -> Result<Args, String> {
		let mut out = Args::default();
		let mut it = args.iter();
		while let Some(arg) = it.next() {
			let mut value = || {
				it.next().cloned().ok_or_else(|| {
					stencil_i18n::tr!(
						"daemon.remote_doctor.needs_value",
						arg = stencil_i18n::Arg::display(&arg),
					)
				})
			};
			match arg.as_str() {
				"--mode" => {
					out.user = Some(match value()?.as_str() {
						"user" => true,
						#[cfg(unix)]
						"system" => false,
						#[cfg(windows)]
						"system" => {
							return Err(String::from(
								"--mode system: a Windows host has the user service only",
							));
						},
						other => {
							return Err(stencil_i18n::tr!(
								"daemon.remote_doctor.mode_neither_system_nor_user",
								other = format!("{:?}", other),
							));
						},
					});
				},
				"--state-dir" => out.state_dir = Some(PathBuf::from(value()?)),
				"--access" => out.access = Some(PathBuf::from(value()?)),
				"--key" => out.key = Some(value()?),
				"--user" => out.target = Some(value()?),
				"--authorized-keys" => out.authorized_keys = Some(PathBuf::from(value()?)),
				"--port" => {
					out.port = Some(value()?.parse().map_err(|e| {
						stencil_i18n::tr!("daemon.remote_doctor.port", e = stencil_i18n::Arg::display(&e),)
					})?);
				},
				other => {
					return Err(stencil_i18n::tr!(
						"daemon.remote_doctor.unknown_argument",
						other = stencil_i18n::Arg::display(&other),
					));
				},
			}
		}
		if out.authorized_keys.is_some() && out.user == Some(false) {
			return Err(String::from(
				"--authorized-keys is for the user service; the system service reads each user's own",
			));
		}
		Ok(out)
	}

	/// Where the service's files are, by mode.
	struct Layout {
		/// The `--user` service (else the system one).
		#[cfg(unix)]
		user:       bool,
		/// The user running this.
		me:         Account,
		/// The host key's directory.
		state:      Option<PathBuf>,
		/// The user service's `authorized_keys`.
		authorized: PathBuf,
	}

	/// `tern remote doctor --host …`.
	pub(super) fn main(args: &[String]) -> ExitCode {
		let args = match parse(args) {
			Ok(args) => args,
			Err(error) => {
				stencil_trace::errln!(
					"{}",
					stencil_i18n::tr!(
						"daemon.remote_doctor.doctor_2",
						error = stencil_i18n::Arg::display(&error),
						usage = super::usage(),
					)
				);
				return ExitCode::from(2);
			},
		};
		let Some(me) = Account::current() else {
			#[cfg(unix)]
			stencil_trace::errln!(
				"{}",
				stencil_i18n::tr!("daemon.remote_doctor.doctor_user_has_no_password_database",)
			);
			#[cfg(windows)]
			stencil_trace::errln!(
				"{}",
				stencil_i18n::tr!("daemon.remote_doctor.doctor_username_userprofile_set",)
			);
			return ExitCode::FAILURE;
		};
		#[cfg(unix)]
		let root = stencil_os::user::is_root();
		// Root's own user service when it has one, else the system's; anyone
		// else's unless only the system's is installed.
		#[cfg(unix)]
		let user = args.user.unwrap_or_else(|| {
			args.authorized_keys.is_some()
				|| if root {
					unit_path(true, &me.home).exists()
				} else {
					!unit_path(false, &me.home).exists()
				}
		});
		// Windows has the user service alone (`parse` refused `--mode system`).
		#[cfg(windows)]
		let user = true;
		let state = args
			.state_dir
			.clone()
			.or_else(|| install::installed(user).and_then(|s| s.state_dir));
		let authorized = args
			.authorized_keys
			.clone()
			.unwrap_or_else(|| me.home.join(".ssh/authorized_keys"));
		let layout = Layout {
			#[cfg(unix)]
			user,
			state: serve::state_dir(user, state.as_deref()),
			me,
			authorized,
		};
		let mut report = Report::printing();
		#[cfg(unix)]
		report.add(mode_check(&layout, root));
		#[cfg(windows)]
		report.add(user_mode_check(&layout.me));
		let access = if user {
			args.access.clone()
		} else {
			Some(args.access.clone().unwrap_or_else(|| {
				layout
					.state
					.clone()
					.unwrap_or_default()
					.join(policy::POLICY_FILE)
			}))
		};
		#[cfg(unix)]
		if let (false, Some(state), Some(access)) = (user, &layout.state, &access) {
			report.add(state_check(state, access));
		}
		let (check, policy) = policy_check(access.as_deref(), &layout.me.name);
		report.add(check);
		if let Some(policy) = &policy {
			report.add(key_check(policy, &layout, args.key.as_deref(), args.target.as_deref()));
		}
		report.add(match &layout.state {
			Some(dir) => host_key_check(dir),
			None => Check::fail("host key", "no state directory (no config directory)"),
		});
		let port = args.port.unwrap_or(DEFAULT_PORT);
		#[cfg(unix)]
		{
			let service = service_state(user, &layout.me);
			report.add(service_check(&service, user));
			report.add(port_check(port, &service, user));
			if !user {
				if let Some(check) = program_check() {
					report.add(check);
				}
				report.add(pam_check());
			}
		}
		#[cfg(windows)]
		{
			let service = service_state();
			report.add(service_check(&service));
			report.add(port_check(port, &service));
		}
		host_relay(&mut report);
		report.exit()
	}

	/// Which service is checked.
	#[cfg(unix)]
	fn mode_check(layout: &Layout, root: bool) -> Check {
		if layout.user {
			return user_mode_check(&layout.me);
		}
		if root {
			Check::ok(
				"mode",
				stencil_i18n::tr!("daemon.remote_doctor.system_service_logins_through_pam",),
			)
		} else {
			Check::warn(
				"mode",
				stencil_i18n::tr!("daemon.remote_doctor.system_service_checked_without_root_some",),
			)
			.fix(stencil_i18n::tr!("daemon.remote_doctor.run_root_sudo_doctor_host"))
		}
	}

	/// The user service of `me`, which refuses to start while sharing
	/// sessions is off.
	fn user_mode_check(me: &Account) -> Check {
		let check = Check::ok(
			"mode",
			stencil_i18n::tr!(
				"daemon.remote_doctor.user_service_serve_user",
				name = stencil_i18n::Arg::display(&me.name),
			),
		);
		match crate::daemon::remote::ensure_sharing_on() {
			Ok(()) => check,
			Err(why) => Check::fail(
				"mode",
				stencil_i18n::tr!(
					"daemon.remote_doctor.user_service",
					name = stencil_i18n::Arg::display(&me.name),
					why = stencil_i18n::Arg::display(&why),
				),
			)
			.fix(stencil_i18n::tr!("daemon.remote_doctor.turn_settings_hosts_share_sessions")),
		}
	}

	/// Whether the system service accepts its state directory `dir` and
	/// policy `access`: root alone may change them.
	#[cfg(unix)]
	fn state_check(dir: &Path, access: &Path) -> Check {
		match serve::root_only(dir).and_then(|_| serve::root_only(access)) {
			Ok(_) => Check::ok(
				"state",
				stencil_i18n::tr!(
					"daemon.remote_doctor.only_root_change",
					dir = stencil_i18n::Arg::display(&dir.display()),
				),
			),
			Err(why) => Check::fail(
				"state",
				stencil_i18n::tr!(
					"daemon.remote_doctor.service_refuses_start",
					why = stencil_i18n::Arg::display(&why),
				),
			)
			.fix(stencil_i18n::tr!("daemon.remote_doctor.chown_root_chmod_go_w_every")),
		}
	}

	/// The policy the service reads (`path`; none: user mode's own-keys
	/// policy for `me`), and whether it lets anyone in.
	fn policy_check(path: Option<&Path>, me: &str) -> (Check, Option<Policy>) {
		let Some(path) = path else {
			let policy = Policy::own_keys(me);
			return (Check::ok("policy", policy.describe()), Some(policy));
		};
		let policy = match access::load(path) {
			Ok((policy, _)) => policy,
			Err(error) => {
				let fix = if error.contains("ermission denied") {
					UNREADABLE_FIX
				} else {
					"fix the file: the service will not start (or denies everyone) while it does not \
					 parse"
				};
				return (Check::fail("policy", error).fix(fix), None);
			},
		};
		let check = if policy.is_empty() {
			Check::fail("policy", policy.describe()).fix(stencil_i18n::tr!(
				"daemon.remote_doctor.add_allow_rule_e_g_method",
				path = stencil_i18n::Arg::display(&path.display()),
				me = stencil_i18n::Arg::display(&me),
			))
		} else {
			Check::ok("policy", policy.describe())
		};
		(check, Some(policy))
	}

	/// Whether `key` (a fingerprint or public key) may act as `target` at
	/// the user service, the only one a Windows host has.
	#[cfg(windows)]
	fn key_check(
		policy: &Policy,
		layout: &Layout,
		key: Option<&str>,
		target: Option<&str>,
	) -> Check {
		let Some(key) = key else {
			return Check::skip(
				"key",
				stencil_i18n::tr!("daemon.remote_doctor.pass_key_sha256_follow_one_key",),
			);
		};
		user_key_check(policy, &layout.me, &layout.authorized, key, target)
	}

	/// Whether `key` (a fingerprint or public key) may act as `target` (the
	/// policy's default for it when `None`).
	#[cfg(unix)]
	fn key_check(
		policy: &Policy,
		layout: &Layout,
		key: Option<&str>,
		target: Option<&str>,
	) -> Check {
		let Some(key) = key else {
			return Check::skip(
				"key",
				stencil_i18n::tr!("daemon.remote_doctor.pass_key_sha256_user_name_follow",),
			);
		};
		if layout.user {
			return user_key_check(policy, &layout.me, &layout.authorized, key, target);
		}
		let Some(check) = serve::check_keys(policy, target, &[key.to_owned()])
			.into_iter()
			.next()
		else {
			return Check::fail(
				"key",
				stencil_i18n::tr!(
					"daemon.remote_doctor.key_fingerprint",
					key = stencil_i18n::Arg::display(&key),
				),
			);
		};
		let line = check.to_string();
		let rule = |user: &str| {
			stencil_i18n::tr!(
				"daemon.remote_doctor.add_allow_rule_identity_any_listed",
				fingerprint = stencil_i18n::Arg::display(&check.fingerprint),
				user = stencil_i18n::Arg::display(&user),
			)
		};
		match &check.verdict {
			Verdict::Passed { .. } => Check::ok("key", line),
			Verdict::Refused { user, refusal: Refusal::NoRule } => {
				Check::fail("key", line).fix(rule(user))
			},
			Verdict::Refused { .. } => Check::fail("key", line).fix(stencil_i18n::tr!(
				"daemon.remote_doctor.name_existing_account_spelled_system_does",
			)),
			Verdict::Failed { user, authorized, rule: allowed } => {
				let listing = match authorized {
					Authorized::Listed => None,
					Authorized::Unlisted(path) => Some(stencil_i18n::tr!(
						"daemon.remote_doctor.append_key_s_public_half",
						path = stencil_i18n::Arg::display(&path.display()),
					)),
					Authorized::Unreadable(_) => Some(stencil_i18n::tr!(
						"daemon.remote_doctor.make_ssh_authorized_keys_owned_root",
						user = stencil_i18n::Arg::display(&user),
					)),
				};
				let fix = match (listing, allowed) {
					(Some(listing), true) => listing,
					(Some(listing), false) => stencil_i18n::tr!(
						"daemon.remote_doctor.message_2",
						listing = stencil_i18n::Arg::display(&listing),
						rule = stencil_i18n::Arg::display(&rule(user)),
					),
					(None, _) => rule(user),
				};
				Check::fail("key", line).fix(fix)
			},
			Verdict::NoUser => Check::fail("key", line)
				.fix(stencil_i18n::tr!("daemon.remote_doctor.name_user_user_name_one_key")),
			Verdict::Unreadable => Check::fail("key", line).fix(stencil_i18n::tr!(
				"daemon.remote_doctor.pass_sha256_fingerprint_openssh_public_key",
			)),
		}
	}

	/// [`key_check`] for the user service: it serves `me` only.
	fn user_key_check(
		policy: &Policy,
		me: &Account,
		authorized: &Path,
		key: &str,
		target: Option<&str>,
	) -> Check {
		if target.is_some_and(|t| t != me.name) {
			let fix = if cfg!(windows) {
				"connect as that user"
			} else {
				"connect as that user, or use the system service"
			};
			return Check::fail(
				"key",
				stencil_i18n::tr!(
					"daemon.remote_doctor.user_service_serves_only",
					name = stencil_i18n::Arg::display(&me.name),
				),
			)
			.fix(fix);
		}
		#[cfg(unix)]
		let privilege = Privilege::of(me.uid);
		// A Windows account has no uid 0: whoever runs it, the user service
		// admits by the rules for anyone.
		#[cfg(windows)]
		let privilege = Privilege::User;
		let fingerprint = stencil_sshkey::PublicKey::from_openssh(key)
			.map_or_else(|_| key.to_owned(), |k| proof::ssh::fingerprint(&k));
		let listed = proof::ssh::authorized_keys(authorized)
			.iter()
			.any(|entry| proof::ssh::fingerprint(&entry.key) == fingerprint);
		if !policy.allows(Method::SshKey, &fingerprint, &me.name, privilege) {
			return Check::fail(
				"key",
				stencil_i18n::tr!(
					"daemon.remote_doctor.no_rule_lets_act",
					fingerprint = stencil_i18n::Arg::display(&fingerprint),
					name = stencil_i18n::Arg::display(&me.name),
				),
			)
			.fix(stencil_i18n::tr!(
				"daemon.remote_doctor.allow_rule_user",
				fingerprint = stencil_i18n::Arg::display(&fingerprint),
				name = stencil_i18n::Arg::display(&me.name),
			));
		}
		if listed {
			Check::ok(
				"key",
				stencil_i18n::tr!(
					"daemon.remote_doctor.may_act",
					fingerprint = stencil_i18n::Arg::display(&fingerprint),
					name = stencil_i18n::Arg::display(&me.name),
				),
			)
		} else {
			Check::fail(
				"key",
				stencil_i18n::tr!(
					"daemon.remote_doctor.message_3",
					fingerprint = stencil_i18n::Arg::display(&fingerprint),
					authorized = stencil_i18n::Arg::display(&authorized.display()),
				),
			)
			.fix(stencil_i18n::tr!(
				"daemon.remote_doctor.append_public_key",
				authorized = stencil_i18n::Arg::display(&authorized.display()),
			))
		}
	}

	/// The host key in `dir`, without making one, and its endpoint id: the
	/// hybrid key's, or, on a host whose service has not started since it
	/// had only a legacy key, that key's (the service makes the hybrid key
	/// when it next starts).
	fn host_key_check(dir: &Path) -> Check {
		let files = HOST_KEYS;
		let key = dir.join(files.key);
		let cert = dir.join(files.cert);
		let hybrid = match std::fs::File::open(dir.join(files.key_v2)) {
			Ok(_) => true,
			Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
			Err(error) => {
				return Check::fail(
					"host key",
					format!("{}: {error}", dir.join(files.key_v2).display()),
				)
				.fix(UNREADABLE_FIX);
			},
		};
		match (std::fs::File::open(&key), cert.exists()) {
			(Ok(_), true) => {},
			(Err(error), _) if hybrid && error.kind() == std::io::ErrorKind::NotFound => {},
			(Ok(_), false) => {
				return Check::fail(
					"host key",
					stencil_i18n::tr!(
						"daemon.remote_doctor.missing",
						cert = stencil_i18n::Arg::display(&cert.display()),
					),
				)
				.fix(stencil_i18n::tr!(
					"daemon.remote_doctor.restart_service_rewrites_certificate_same_key",
				));
			},
			(Err(error), _) if error.kind() == std::io::ErrorKind::NotFound => {
				return Check::fail(
					"host key",
					stencil_i18n::tr!(
						"daemon.remote_doctor.no_host_key",
						dir = stencil_i18n::Arg::display(&dir.display()),
					),
				)
				.fix(stencil_i18n::tr!("daemon.remote_doctor.start_service_once_make_one_if"));
			},
			(Err(error), _) => {
				return Check::fail("host key", format!("{}: {error}", key.display()))
					.fix(UNREADABLE_FIX);
			},
		}
		if !hybrid {
			return match std::fs::read(&key).map(|der| legacy_id(&der)) {
				Ok(Some(id)) => Check::warn(
					"host key",
					stencil_i18n::tr!(
						"daemon.remote_doctor.legacy_key_only",
						fingerprint = stencil_i18n::Arg::display(&id.fingerprint()),
						id = stencil_i18n::Arg::display(&id),
						dir = stencil_i18n::Arg::display(&dir.display()),
					),
				)
				.fix(stencil_i18n::tr!("daemon.remote_doctor.restart_service_makes_hybrid_key")),
				Ok(None) => Check::fail("host key", format!("{}: no Ed25519 key", key.display())),
				Err(error) => {
					Check::fail("host key", format!("{}: {error}", key.display())).fix(UNREADABLE_FIX)
				},
			};
		}
		match NodeKey::load_or_create(dir, files) {
			Ok(host) => Check::ok(
				"host key",
				stencil_i18n::tr!(
					"daemon.remote_doctor.endpoint_id",
					fingerprint = stencil_i18n::Arg::display(&host.fingerprint()),
					id = stencil_i18n::Arg::display(&host.id()),
					dir = stencil_i18n::Arg::display(&dir.display()),
				),
			),
			Err(error) => Check::fail("host key", format!("{}: {error}", dir.display())),
		}
	}

	/// The node id of the legacy Ed25519 key whose PKCS#8 DER is `der` (v1
	/// or v2: the seed follows the algorithm and the private key's octet
	/// strings in both).
	fn legacy_id(der: &[u8]) -> Option<NodeId> {
		const SEED: [u8; 11] = [0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
		let at = der.windows(SEED.len()).position(|w| w == SEED)? + SEED.len();
		let seed: [u8; 32] = der.get(at..at + 32)?.try_into().ok()?;
		Some(NodeId::legacy_from_seed(&seed))
	}

	/// The installed service's unit (systemd) or property list (launchd).
	#[cfg(unix)]
	fn unit_path(user: bool, home: &Path) -> PathBuf {
		if user {
			install::user_service_path(home)
		} else if cfg!(target_os = "macos") {
			Path::new("/").join(install::LAUNCHD_PLIST_PATH)
		} else {
			Path::new("/").join(install::SYSTEMD_UNIT_PATH)
		}
	}

	/// What the service manager says about the service.
	#[cfg(unix)]
	#[derive(Debug, Default)]
	struct Service {
		/// Its unit or property list, if installed.
		unit:   Option<PathBuf>,
		/// Its state as the manager names it (`active`, `running`, …).
		state:  Option<String>,
		/// Whether it runs.
		active: bool,
		/// Its main process.
		pid:    Option<u32>,
	}

	/// The user service as Windows has it, with no service manager.
	#[cfg(windows)]
	#[derive(Debug)]
	struct Service {
		/// Its sign-in entry (`HKCU\…\Run\…`), if installed.
		entry: Option<String>,
		/// Whether it runs, as its control pipe answers.
		found: Found,
	}

	/// Asks the sign-in entry and the control pipe about the user service.
	#[cfg(windows)]
	fn service_state() -> Service {
		Service {
			entry: install::installed(true)
				.map(|_| format!(r"{}\{}", install::RUN_KEY, install::RUN_VALUE)),
			found: control::find(),
		}
	}

	/// Whether the user service is installed and running.
	#[cfg(windows)]
	fn service_check(service: &Service) -> Check {
		match (service.found, &service.entry) {
			(Found::Serving(pid), Some(entry)) => Check::ok(
				"service",
				stencil_i18n::tr!(
					"daemon.remote_doctor.running_pid_starts_sign",
					pid = stencil_i18n::Arg::display(&pid),
					entry = stencil_i18n::Arg::display(&entry),
				),
			),
			(Found::Serving(pid), None) => Check::ok(
				"service",
				stencil_i18n::tr!(
					"daemon.remote_doctor.running_pid_installed_does_start_when",
					pid = stencil_i18n::Arg::display(&pid),
				),
			),
			(Found::Elevated, _) => Check::warn(
				"service",
				stencil_i18n::tr!("daemon.remote_doctor.running_administrator_out_terminal_s_reach",),
			)
			.fix(stencil_i18n::tr!("daemon.remote_doctor.run_administrator_s_terminal_stop_service")),
			(Found::Nothing, None) => Check::skip(
				"service",
				"no user service installed (fine when you run `tern remote serve --user` yourself)",
			),
			(Found::Nothing, Some(entry)) => Check::fail(
				"service",
				stencil_i18n::tr!(
					"daemon.remote_doctor.installed_but_running",
					entry = stencil_i18n::Arg::display(&entry),
				),
			)
			.fix(stencil_i18n::tr!("daemon.remote_doctor.install_user_keeps_files_exist_starts")),
		}
	}

	/// Whether UDP `port` is taken: some socket holds it in the system's UDP
	/// tables. A test bind can't tell on Windows: it succeeds beside the
	/// service's `[::]` socket (a dual-stack bind is shared, and `std` binds
	/// `[::]` v6-only there), so the check failed while the service listened.
	#[cfg(windows)]
	fn port_taken(port: u16) -> bool {
		use windows_sys::Win32::{
			NetworkManagement::IpHelper::{GetExtendedUdpTable, UDP_TABLE_BASIC},
			Networking::WinSock::{AF_INET, AF_INET6},
		};
		// `MIB_UDPTABLE` / `MIB_UDP6TABLE`: a `u32` count, then rows whose
		// last `u32` is the port in network order (in its low 16 bits).
		[(u32::from(AF_INET), 8usize), (u32::from(AF_INET6), 24usize)]
			.into_iter()
			.any(|(family, row)| {
				let mut size = 0u32;
				let mut buffer: Vec<u32> = Vec::new();
				// The table can grow between the size query and the read.
				for _ in 0..4 {
					// SAFETY: `buffer` holds `size` bytes (a null table
					// with size 0 asks for the size).
					let status = unsafe {
						GetExtendedUdpTable(
							buffer.as_mut_ptr().cast(),
							&raw mut size,
							0,
							family,
							UDP_TABLE_BASIC,
							0,
						)
					};
					if status == 0 {
						break;
					}
					if status != windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER {
						return false;
					}
					buffer = vec![0; (size as usize).div_ceil(4)];
				}
				let Some((&count, rows)) = buffer.split_first() else {
					return false;
				};
				let words = row / 4;
				rows
					.chunks_exact(words)
					.take(count as usize)
					.any(|r| u16::from_be(r[words - 1] as u16) == port)
			})
	}

	/// Whether UDP `port` is taken: binding it fails.
	#[cfg(unix)]
	fn port_taken(port: u16) -> bool {
		[std::net::SocketAddr::from(([0u16; 8], port)), std::net::SocketAddr::from(([0u8; 4], port))]
			.into_iter()
			.any(|addr| {
				std::net::UdpSocket::bind(addr)
					.is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)
			})
	}

	/// Whether UDP `port` is taken, against what the control pipe says
	/// (Windows does not name the holder here).
	#[cfg(windows)]
	fn port_check(port: u16, service: &Service) -> Check {
		if !port_taken(port) {
			let check = Check::fail(
				"udp",
				stencil_i18n::tr!(
					"daemon.remote_doctor.nothing_listens_udp",
					port = stencil_i18n::Arg::display(&port),
				),
			);
			return if service.found == Found::Nothing {
				check.fix(stencil_i18n::tr!("daemon.remote_doctor.start_service_see_above"))
			} else {
				check.fix(stencil_i18n::tr!("daemon.remote_doctor.service_runs_but_did_bind_see"))
			};
		}
		match service.found {
			Found::Serving(pid) => Check::ok(
				"udp",
				stencil_i18n::tr!(
					"daemon.remote_doctor.udp_use_service_runs_pid",
					port = stencil_i18n::Arg::display(&port),
					pid = stencil_i18n::Arg::display(&pid),
				),
			),
			Found::Elevated => Check::ok(
				"udp",
				stencil_i18n::tr!(
					"daemon.remote_doctor.udp_use_service_runs_administrator",
					port = stencil_i18n::Arg::display(&port),
				),
			),
			Found::Nothing => Check::warn(
				"udp",
				stencil_i18n::tr!(
					"daemon.remote_doctor.udp_use_while_service_running",
					port = stencil_i18n::Arg::display(&port),
				),
			)
			.fix(stencil_i18n::tr!(
				"daemon.remote_doctor.service_bind_while_another_program_holds",
				port = stencil_i18n::Arg::display(&port),
			)),
		}
	}

	/// Asks the service manager about the service.
	#[cfg(unix)]
	fn service_state(user: bool, me: &Account) -> Service {
		let unit = unit_path(user, &me.home);
		let mut service = Service { unit: unit.exists().then_some(unit), ..Service::default() };
		if service.unit.is_none() {
			return service;
		}
		let (output, state_key, pid_key, separator) = if cfg!(target_os = "macos") {
			(launchd_service(user.then_some(me.uid)).map(|(_, out)| out), "state", "pid", " = ")
		} else {
			let mut command = Command::new("systemctl");
			if user {
				command.arg("--user");
			}
			let output = command
				.args(["show", "-p", "ActiveState", "-p", "MainPID", SYSTEMD_UNIT])
				.stdin(Stdio::null())
				.stderr(Stdio::null())
				.output();
			(output, "ActiveState", "MainPID", "=")
		};
		let Ok(output) = output else {
			return service;
		};
		for line in String::from_utf8_lossy(&output.stdout).lines() {
			let Some((key, value)) = line.trim().split_once(separator) else {
				continue;
			};
			if key == state_key && service.state.is_none() {
				service.active = matches!(value, "active" | "running");
				service.state = Some(value.to_owned());
			} else if key == pid_key && service.pid.is_none() {
				service.pid = value.parse().ok().filter(|&pid| pid != 0);
			}
		}
		service
	}

	/// A warning when the installed system service runs a Tern others than
	/// root can change ([`serve::root_only_exe`]): root runs it for every
	/// login, so whoever changes it becomes root. It keeps working, so the
	/// run does not fail. `None` when the program is root's alone or no
	/// system service is installed.
	#[cfg(unix)]
	fn program_check() -> Option<Check> {
		let program = install::system_program()?;
		let why = serve::root_only_exe(Path::new(&program)).err()?;
		let fix = format!(
			"sudo tern remote install (copies Tern to {} and points the service there)",
			install::SYSTEM_COPY_DIR
		);
		Some(
			Check::warn(
				"service program",
				stencil_i18n::tr!(
					"daemon.remote_doctor.others_change",
					why = stencil_i18n::Arg::display(&why),
				),
			)
			.fix(fix),
		)
	}

	/// Whether the service is installed and running.
	#[cfg(unix)]
	fn service_check(service: &Service, user: bool) -> Check {
		let Some(unit) = &service.unit else {
			return if user {
				Check::skip(
					"service",
					"no user service installed (fine when you run `tern remote serve --user` yourself)",
				)
			} else {
				Check::fail("service", stencil_i18n::tr!("daemon.remote_doctor.installed",))
					.fix(stencil_i18n::tr!("daemon.remote_doctor.sudo_install",))
			};
		};
		if service.active {
			let pid = service.pid.map_or_default(|pid| {
				stencil_i18n::tr!("daemon.remote_doctor.pid", pid = stencil_i18n::Arg::display(&pid),)
			});
			return Check::ok(
				"service",
				stencil_i18n::tr!(
					"daemon.remote_doctor.running",
					unit = stencil_i18n::Arg::display(&unit.display()),
					pid = stencil_i18n::Arg::display(&pid),
				),
			);
		}
		let state = service
			.state
			.as_deref()
			.unwrap_or("unknown to the service manager");
		let fix = match (cfg!(target_os = "macos"), user) {
			(true, false) => format!(
				"sudo launchctl bootstrap system {}; its log: /var/log/tern-remote.log or `log show \
				 --predicate 'process == \"tern\"' --last 10m`",
				unit.display()
			),
			(true, true) => String::from("tern remote install --user --start"),
			(false, false) => format!(
				"sudo systemctl enable --now {SYSTEMD_UNIT}; why it stopped: sudo journalctl -u \
				 {SYSTEMD_UNIT} -n 50"
			),
			(false, true) => format!(
				"systemctl --user enable --now {SYSTEMD_UNIT}; why it stopped: journalctl --user -u \
				 {SYSTEMD_UNIT} -n 50"
			),
		};
		Check::fail(
			"service",
			stencil_i18n::tr!(
				"daemon.remote_doctor.installed_but",
				unit = stencil_i18n::Arg::display(&unit.display()),
				state = stencil_i18n::Arg::display(&state),
			),
		)
		.fix(fix)
	}

	/// Who holds UDP `port`, against what the service manager says.
	#[cfg(unix)]
	fn port_check(port: u16, service: &Service, user: bool) -> Check {
		if !port_taken(port) {
			let check = Check::fail(
				"udp",
				stencil_i18n::tr!(
					"daemon.remote_doctor.nothing_listens_udp",
					port = stencil_i18n::Arg::display(&port),
				),
			);
			return if service.active {
				check.fix(stencil_i18n::tr!("daemon.remote_doctor.service_runs_but_did_bind_see"))
			} else {
				check.fix(stencil_i18n::tr!("daemon.remote_doctor.start_service_see_above"))
			};
		}
		let holders = holders(port);
		let named = |holders: &[(u32, String)]| {
			holders
				.iter()
				.map(|(pid, command)| {
					stencil_i18n::tr!(
						"daemon.remote_doctor.pid_2",
						pid = stencil_i18n::Arg::display(&pid),
						command = stencil_i18n::Arg::display(&command),
					)
				})
				.collect::<Vec<_>>()
				.join(", ")
		};
		match (service.active, service.pid) {
			(true, Some(main)) if !holders.is_empty() && !holders.iter().any(|(p, _)| *p == main) => {
				let pids = holders
					.iter()
					.map(|(p, _)| p.to_string())
					.collect::<Vec<_>>();
				Check::fail(
					"udp",
					stencil_i18n::tr!(
						"daemon.remote_doctor.udp_held_service_pid",
						port = stencil_i18n::Arg::display(&port),
						named = stencil_i18n::Arg::display(&named(&holders)),
						main = stencil_i18n::Arg::display(&main),
					),
				)
				.fix(stencil_i18n::tr!(
					"daemon.remote_doctor.stale_server_kill_then_restart_service",
					pids = stencil_i18n::Arg::display(&pids.join(" ")),
				))
			},
			(false, _) if !user && !holders.is_empty() => {
				let pids = holders
					.iter()
					.map(|(p, _)| p.to_string())
					.collect::<Vec<_>>();
				Check::fail(
					"udp",
					stencil_i18n::tr!(
						"daemon.remote_doctor.udp_held_while_service_running",
						port = stencil_i18n::Arg::display(&port),
						named = stencil_i18n::Arg::display(&named(&holders)),
					),
				)
				.fix(stencil_i18n::tr!(
					"daemon.remote_doctor.service_bind_kill_then_start_service",
					pids = stencil_i18n::Arg::display(&pids.join(" ")),
				))
			},
			_ if holders.is_empty() => Check::ok(
				"udp",
				stencil_i18n::tr!(
					"daemon.remote_doctor.udp_use_whom_hidden_user_root",
					port = stencil_i18n::Arg::display(&port),
				),
			),
			_ => Check::ok(
				"udp",
				stencil_i18n::tr!(
					"daemon.remote_doctor.udp_held",
					port = stencil_i18n::Arg::display(&port),
					named = stencil_i18n::Arg::display(&named(&holders)),
				),
			),
		}
	}

	/// The processes holding UDP `port` this user can see: pid and command.
	#[cfg(unix)]
	fn holders(port: u16) -> Vec<(u32, String)> {
		if cfg!(target_os = "linux") {
			return proc_holders(port);
		}
		let Ok(output) = Command::new("lsof")
			.args([
				"-nP",
				&stencil_i18n::tr!(
					"daemon.remote_doctor.iudp",
					port = stencil_i18n::Arg::display(&port),
				),
				"-Fpc",
			])
			.stdin(Stdio::null())
			.stderr(Stdio::null())
			.output()
		else {
			return Vec::new();
		};
		let mut out: Vec<(u32, String)> = Vec::new();
		for line in String::from_utf8_lossy(&output.stdout).lines() {
			if let Some(pid) = line.strip_prefix('p').and_then(|p| p.parse().ok()) {
				out.push((pid, String::new()));
			} else if let (Some(command), Some(last)) = (line.strip_prefix('c'), out.last_mut()) {
				command.clone_into(&mut last.1);
			}
		}
		out
	}

	/// [`holders`] from `/proc`: the sockets bound to `port`, then the
	/// processes with a descriptor on one.
	#[cfg(unix)]
	fn proc_holders(port: u16) -> Vec<(u32, String)> {
		let mut inodes = Vec::new();
		for table in ["/proc/net/udp", "/proc/net/udp6"] {
			let Ok(text) = std::fs::read_to_string(table) else {
				continue;
			};
			for line in text.lines().skip(1) {
				let fields: Vec<&str> = line.split_whitespace().collect();
				let bound = fields
					.get(1)
					.and_then(|local| local.rsplit_once(':'))
					.and_then(|(_, p)| u16::from_str_radix(p, 16).ok());
				if bound == Some(port)
					&& let Some(inode) = fields.get(9)
				{
					inodes.push(stencil_i18n::tr!(
						"daemon.remote_doctor.socket",
						inode = stencil_i18n::Arg::display(&inode),
					));
				}
			}
		}
		let Ok(procs) = std::fs::read_dir("/proc") else {
			return Vec::new();
		};
		let mut out = Vec::new();
		for entry in procs.flatten() {
			let Some(pid) = entry
				.file_name()
				.to_str()
				.and_then(|p| p.parse::<u32>().ok())
			else {
				continue;
			};
			let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
				continue;
			};
			let holds = fds.flatten().any(|fd| {
				std::fs::read_link(fd.path())
					.is_ok_and(|target| inodes.iter().any(|i| target.as_os_str() == i.as_str()))
			});
			if holds {
				let command = std::fs::read(entry.path().join("cmdline")).map_or_default(|raw| {
					String::from_utf8_lossy(&raw)
						.split('\0')
						.filter(|s| !s.is_empty())
						.collect::<Vec<_>>()
						.join(" ")
				});
				out.push((pid, command));
			}
		}
		out
	}

	/// The PAM profile the system service opens sessions with.
	#[cfg(unix)]
	fn pam_check() -> Check {
		let path = Path::new("/").join(install::PAM_PATH);
		if path.exists() {
			Check::ok(
				"pam",
				stencil_i18n::tr!(
					"daemon.remote_doctor.present",
					path = stencil_i18n::Arg::display(&path.display()),
				),
			)
		} else {
			Check::fail(
				"pam",
				stencil_i18n::tr!(
					"daemon.remote_doctor.missing_logins_fail_session_stage",
					path = stencil_i18n::Arg::display(&path.display()),
				),
			)
			.fix(stencil_i18n::tr!("daemon.remote_doctor.sudo_install_keeps_files_exist"))
		}
	}

	/// Stencil's relay, which clients reach this host by endpoint id
	/// through: unreachable from here, it fails the run.
	fn host_relay(report: &mut Report) {
		let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
			.enable_all()
			.build()
		else {
			report.add(Check::fail("relay", stencil_i18n::tr!("daemon.remote_doctor.start_runtime")));
			return;
		};
		let infra = default_infra();
		let probed = runtime.block_on(diag::probe_relay(&infra, RELAY_TIMEOUT));
		report.add(relay_check(&infra, &probed, true));
	}

	#[cfg(test)]
	mod tests {
		use std::{io, sync::Arc};

		use stencil_net::relay::RelayError;

		use super::*;

		#[test]
		fn a_policy_without_rules_fails_with_the_rule_to_add() {
			let dir = tempfile::tempdir().expect("tmp");
			let path = dir.path().join("access.toml");
			std::fs::write(&path, "# deny-all, as installed\n").expect("policy");
			let (check, policy) = policy_check(Some(&path), "alice");
			assert_eq!(check.status, super::super::Status::Fail, "{check}");
			let fix = check.fix.expect("a fix");
			assert!(fix.contains("[[allow]]") && fix.contains("\"alice\""), "{fix}");
			assert!(policy.is_some_and(|p| p.is_empty()));
			let (missing, _) = policy_check(Some(&dir.path().join("none.toml")), "alice");
			assert_eq!(missing.status, super::super::Status::Fail, "a missing policy denies all");
		}

		#[test]
		fn a_listed_key_a_rule_lets_in_passes_and_others_fail() {
			const KEY: &str = "ssh-ed25519 \
			                   AAAAC3NzaC1lZDI1NTE5AAAAICcZtpyVahl/EBPxdVwPFxaO/HWf/TT624WtcahU7mq3 \
			                   doctor";
			const FINGERPRINT: &str = "SHA256:PgeIPWbDFYSMXhQP8lsW1ONM0XOH6KtMU0jnMv/tCdg";
			let home = tempfile::tempdir().expect("tmp");
			std::fs::create_dir(home.path().join(".ssh")).expect("mkdir");
			std::fs::write(home.path().join(".ssh/authorized_keys"), format!("{KEY}\n"))
				.expect("keys");
			#[cfg(unix)]
			let me = Account {
				name:  String::from("alice"),
				uid:   501,
				gid:   20,
				home:  home.path().to_path_buf(),
				shell: Some(PathBuf::from("/bin/sh")),
			};
			#[cfg(windows)]
			let me = Account { name: String::from("alice"), home: home.path().to_path_buf() };
			let path = home.path().join("access.toml");
			std::fs::write(
				&path,
				format!(
					"[[allow]]\nmethod = \"ssh-key\"\nidentity = \"{FINGERPRINT}\"\nusers = \
					 [\"alice\"]\n"
				),
			)
			.expect("policy");
			let (check, policy) = policy_check(Some(&path), "alice");
			assert_eq!(check.status, super::super::Status::Ok, "{check}");
			let policy = policy.expect("parsed");
			let authorized = home.path().join(".ssh/authorized_keys");
			let layout = Layout {
				#[cfg(unix)]
				user: true,
				me,
				state: None,
				authorized,
			};
			for key in [FINGERPRINT, KEY] {
				let check = key_check(&policy, &layout, Some(key), None);
				assert_eq!(check.status, super::super::Status::Ok, "{check}");
			}
			let other = key_check(&policy, &layout, Some("SHA256:other"), None);
			assert_eq!(other.status, super::super::Status::Fail, "{other}");
			assert!(other.fix.is_some_and(|f| f.contains("[[allow]]")));
			let elsewhere = key_check(&policy, &layout, Some(FINGERPRINT), Some("bob"));
			assert_eq!(elsewhere.status, super::super::Status::Fail, "the user service serves alice");
		}

		#[test]
		fn a_relay_this_host_cannot_reach_fails_with_the_fix_for_why() {
			let infra = default_infra();
			let untrusted = RelayError::Untrusted(Arc::new(io::Error::other("unknown issuer")));
			let check = relay_check(&infra, &Err(untrusted), true);
			assert_eq!(check.status, super::super::Status::Fail, "{check}");
			assert!(check.detail.contains("unknown issuer"), "{check}");
			assert_eq!(check.fix.as_deref(), Some(diag::TRUST_HINT));
			let unreachable = RelayError::Unreachable {
				at:    String::from("my.omp.sh:443"),
				error: Arc::new(io::Error::from(io::ErrorKind::ConnectionRefused)),
			};
			let check = relay_check(&infra, &Err(unreachable), true);
			assert_eq!(check.status, super::super::Status::Fail, "{check}");
			assert_eq!(check.fix.as_deref(), Some(diag::PROXY_HINT));
		}
	}
}

#[cfg(test)]
mod tests {
	use stencil_net::{infra::ProxyMode, relay::RelayTarget};

	use super::{super::DEFAULT_PORT, *};

	/// A connection that logged in on a direct path, or moved to one
	/// within the wait, passes; one still on the relay warns (the session
	/// works) with what usually keeps UDP out, and says how long it waited.
	#[test]
	fn the_direct_check_passes_a_move_and_warns_of_a_connection_left_on_the_relay() {
		let wait = Duration::from_secs(7);
		let direct =
			client::PathSeen { at_login: PathKind::Direct, direct_after: Some(Duration::ZERO) };
		assert_eq!(direct_check(&direct, wait).status, Status::Ok);
		let moved = client::PathSeen {
			at_login:     PathKind::Relayed,
			direct_after: Some(Duration::from_millis(1240)),
		};
		let check = direct_check(&moved, wait);
		assert_eq!(check.status, Status::Ok);
		assert!(check.detail.contains("1240 ms"), "{check}");
		let stayed = client::PathSeen { at_login: PathKind::Relayed, direct_after: None };
		let check = direct_check(&stayed, wait);
		assert_eq!(check.status, Status::Warn, "the relay carries the session: a warning");
		assert!(check.detail.contains("still on the relay 7 s"), "{check}");
		assert_eq!(check.fix.as_deref(), Some(DIRECT_HINT));
	}

	#[test]
	fn any_failed_check_fails_the_run_and_warnings_do_not() {
		let mut report = Report::default();
		report.add(Check::ok("spec", "fine"));
		report.add(Check::warn("agent", "no agent"));
		report.add(Check::skip("udp", "through the relay"));
		assert!(report.passed());
		assert_eq!(report.exit(), ExitCode::SUCCESS);
		report.add(Check::fail("auth", "refused").fix("add the key"));
		assert!(!report.passed());
		assert_eq!(report.exit(), ExitCode::FAILURE);
	}

	#[test]
	fn no_ssh_keys_fail_only_where_keys_are_the_way_in() {
		// A tailnet host takes this machine's Tailscale identity.
		assert_eq!(no_keys(Some(Network::Tailscale)).status, Status::Warn);
		// Over Mesh, elsewhere, and through the relay, SSH keys are all there is.
		assert_eq!(no_keys(Some(Network::Mesh)).status, Status::Fail);
		assert_eq!(no_keys(None).status, Status::Fail);
	}

	#[test]
	fn a_host_not_linked_to_the_relay_fails_only_when_reached_by_endpoint_id() {
		let id = "a".repeat(64);
		let url = "https://relay.example/";
		let routed = Ok(SocketAddr::from(([240, 0, 0, 1], 1)));
		for needed in [true, false] {
			let linked = linked_check(&id, url, &routed, needed);
			assert_eq!(linked.status, Status::Ok, "{linked}");
			assert!(linked.detail.contains(&id), "{linked}");
		}
		let absent = Err(RelayError::NoPeer(NodeId::from_seed(&[0xaa; 32])));
		let check = linked_check(&id, url, &absent, true);
		assert_eq!(check.status, Status::Fail, "{check}");
		assert!(check.detail.contains("tern remote serve"), "{check}");
		assert_eq!(linked_check(&id, url, &absent, false).status, Status::Warn);
		// A relay that did not answer: the relay check says why.
		let silent = Err(RelayError::Timeout(RELAY_TIMEOUT));
		for needed in [true, false] {
			let check = linked_check(&id, url, &silent, needed);
			assert_eq!(check.status, Status::Warn, "{check}");
			assert!(check.fix.is_some(), "{check}");
		}
	}

	#[test]
	fn the_relay_check_names_the_proxy_without_credentials_and_fails_only_when_needed() {
		let target = RelayTarget::new("https://relay.example".parse().expect("url"));
		let proxied = Infra {
			relay: Some(target.clone()),
			proxy: ProxyMode::Url("http://me:secret@proxy.example:3128".parse().expect("url")),
		};
		let check = relay_check(&proxied, &Ok(()), true);
		assert_eq!(check.status, Status::Ok, "{check}");
		assert!(
			check
				.detail
				.contains("through proxy http://proxy.example:3128/"),
			"{check}"
		);
		assert!(!check.detail.contains("secret"), "{check}");
		let direct = Infra { relay: Some(target), proxy: ProxyMode::Off };
		let check = relay_check(&direct, &Ok(()), false);
		assert!(
			check
				.detail
				.contains("https://relay.example/ reachable over HTTPS (directly)")
		);
		let refused = Err(RelayError::Proxy { status: String::from("HTTP/1.1 403 Forbidden") });
		let check = relay_check(&direct, &refused, true);
		assert_eq!(check.status, Status::Fail, "{check}");
		assert_eq!(check.fix.as_deref(), Some(diag::PROXY_HINT));
		assert_eq!(relay_check(&direct, &refused, false).status, Status::Warn);
		let none = relay_check(&Infra::none(), &Err(RelayError::NoRelay), false);
		assert_eq!(none.status, Status::Warn, "{none}");
	}

	#[test]
	fn a_silent_udp_port_says_firewall_and_points_at_the_relay() {
		let spec: HostSpec = "me@arca".parse().expect("spec");
		let addr = SocketAddr::from(([10, 0, 0, 5], DEFAULT_PORT));
		let id = "a".repeat(64);
		let check = udp_check(&spec, addr, None, &Err(String::from("timeout")), Some(&id));
		assert_eq!(check.status, Status::Fail);
		assert!(
			check.detail.contains("no answer over UDP 8376") && check.detail.contains("firewall/NAT")
		);
		let fix = check.fix.expect("a fix");
		assert!(fix.contains(&format!("tern remote doctor me@{id}")), "{fix}");
	}
}
