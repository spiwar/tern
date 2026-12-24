//! SSH-key authentication: the client signs a challenge bound to the TLS
//! connection with a key from `ssh-agent` or a key file.
//!
//! The server checks
//! the key against the target user's `authorized_keys` and the signature
//! against the transcript.
//!
//! The signature is an SSHSIG (namespace
//! [`ProofDomain::sshsig_namespace`], SHA-512) over [`transcript`]: the
//! domain's tag, the connection's TLS exporter, the server's nonce, the
//! user and the key. The exporter differs on every connection and only its
//! two ends know it, so a captured proof cannot be replayed elsewhere or
//! relayed by a man in the middle.
//!
//! Keys are Ed25519, ECDSA (NIST P-256, P-384, P-521), RSA of 2048 bits or
//! more, and, through the agent, security keys (`sk-ssh-ed25519`,
//! `sk-ecdsa-sha2-nistp256`); [`unsupported`] says why any other is not
//! offered.

use std::{
	io,
	path::{Path, PathBuf},
};

use stencil_i18n::tr;
use stencil_sshkey::{self as sshkey, Key, PrivateKey, PublicKey, Sshsig};
#[cfg(feature = "server")]
use stencil_sshkey::{AuthorizedKey, SkRequirement};

use super::{ProofDomain, agent, ssh_config::HostConfig};

/// `authorized_keys` options that restrict nothing a proof grants.
///
/// The login it admits forwards no ports, agents or X11 and runs no
/// `~/.ssh/rc`. An entry with any other option (`command=`, `from=`,
/// `restrict`, `no-pty`, `cert-authority`, …) is ignored: it cannot be
/// honored. `no-touch-required` and `verify-required` are honored by
/// [`verify`] ([`SkRequirement::OPTIONS`]). The checks from here on are the
/// server's (feature `server`).
#[cfg(feature = "server")]
pub const HARMLESS_OPTIONS: [&str; 10] = [
	"no-port-forwarding",
	"no-agent-forwarding",
	"no-x11-forwarding",
	"no-user-rc",
	"port-forwarding",
	"agent-forwarding",
	"x11-forwarding",
	"user-rc",
	"pty",
	"environment",
];

/// What the proof signs: `domain`'s transcript tag, the connection's
/// `exporter`, the server's `nonce`, the `user` to act as and the offered
/// `key`.
pub fn transcript(
	domain: &ProofDomain,
	exporter: &[u8; 32],
	nonce: &[u8; 32],
	user: &str,
	key: &str,
) -> Vec<u8> {
	let mut out = domain.transcript_tag.to_vec();
	out.extend_from_slice(exporter);
	out.extend_from_slice(nonce);
	out.extend_from_slice(user.as_bytes());
	out.push(0);
	out.extend_from_slice(key.as_bytes());
	out
}

/// `SHA256:…` of an SSH key, as `ssh-keygen -l` shows it.
pub fn fingerprint(key: &PublicKey) -> String {
	key.fingerprint()
}

/// The key as an identity: its fingerprint, then its comment if any.
pub fn principal(key: &PublicKey) -> String {
	match key.comment() {
		"" => fingerprint(key),
		comment => format!("{} {comment}", fingerprint(key)),
	}
}

/// Where a client's keys come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeySource {
	/// Every key `ssh-agent` holds, then `ssh_config`'s `IdentityFile`s, then
	/// the default key files; under `IdentitiesOnly`, only the keys of those
	/// files.
	Auto,
	/// Only `ssh-agent` (under `IdentitiesOnly`, only its keys that
	/// `ssh_config` names).
	Agent,
	/// Only this unencrypted key file.
	File(std::path::PathBuf),
}

/// A key the client can prove it holds.
#[derive(Clone)]
pub struct Credential {
	/// The public half.
	public: PublicKey,
	/// Who signs.
	signer: Signer,
}

/// Who signs for a [`Credential`].
#[derive(Clone)]
enum Signer {
	/// The `ssh-agent` on this socket, with the key's blob.
	Agent(std::path::PathBuf, Vec<u8>),
	/// A private key read from a file.
	File(Box<PrivateKey>),
}

impl Credential {
	/// A credential signing with `key` from memory (a key the application
	/// keeps itself, in a keychain, say).
	pub fn from_key(key: PrivateKey) -> Self {
		Self { public: key.public().clone(), signer: Signer::File(Box::new(key)) }
	}

	/// The public key (with the agent's or the file's comment).
	pub const fn public(&self) -> &PublicKey {
		&self.public
	}

	/// The public key in OpenSSH format (what a hello offers).
	pub fn openssh(&self) -> String {
		self.public.to_openssh()
	}

	/// An SSHSIG over `message` in `domain`'s namespace, in PEM.
	///
	/// # Errors
	/// When the agent refuses or the key cannot sign.
	pub fn sign(&self, domain: &ProofDomain, message: &[u8]) -> io::Result<String> {
		let data = sshkey::sshsig_data(domain.sshsig_namespace, message);
		let signature = match &self.signer {
			Signer::File(key) => key.sign(&data)?,
			Signer::Agent(socket, blob) => {
				let flags = if matches!(self.public.key(), Key::Rsa { .. }) {
					agent::RSA_SHA2_512
				} else {
					0
				};
				agent_signature(agent::connect(socket)?.sign(blob, &data, flags)?)?
			},
		};
		Ok(Sshsig::new(&self.public, domain.sshsig_namespace, signature).to_pem())
	}
}

/// The signature blob in an agent's answer, as it came (a security key's
/// flags and counter follow the signature proper).
///
/// # Errors
/// When it is not an algorithm name and a signature.
fn agent_signature(reply: Vec<u8>) -> io::Result<Vec<u8>> {
	let mut r = sshkey::Reader::new(&reply);
	let name = r
		.string()
		.map(|name| String::from_utf8_lossy(name).into_owned());
	match (name, r.string()) {
		(Ok(_), Ok(_)) => Ok(reply),
		(name, _) => {
			Err(io::Error::other(tr!("ssh.signature", algorithm = name.unwrap_or_default())))
		},
	}
}

/// Why proofs by `key` cannot be checked (and so it is not offered); `None`
/// for the keys of the module docs.
pub fn unsupported(key: &PublicKey) -> Option<String> {
	match key.key() {
		Key::Ed25519(_) | Key::Ecdsa(..) | Key::SkEd25519(..) | Key::SkEcdsaP256(..) => None,
		Key::Rsa { .. } => {
			let bits = key.key().rsa_bits().unwrap_or(0);
			(bits < sshkey::MIN_RSA_BITS)
				.then(|| tr!("ssh.short_rsa", bits = bits, minimum = sshkey::MIN_RSA_BITS))
		},
		Key::Other(name) => Some(tr!("ssh.unsupported", algorithm = name.as_str())),
	}
}

/// A key [`inventory`] found but does not offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
	/// The key: its file, or the agent key's [`fingerprint`] and comment
	/// (`ssh-agent` when the agent itself could not be reached).
	pub key:    String,
	/// Why.
	pub reason: String,
}

/// The key files tried whatever `ssh_config` says, in `~/.ssh`.
const DEFAULT_FILES: [&str; 3] = ["id_ed25519", "id_ecdsa", "id_rsa"];
/// The default key files of security keys. Only the agent signs with those,
/// so they are read just to tell which of its keys `IdentitiesOnly` lets in.
const DEFAULT_SK_FILES: [&str; 2] = ["id_ed25519_sk", "id_ecdsa_sk"];

/// The key files to try for a host `config`ured as it is, each once: its
/// `IdentityFile`s, then the default ones in `home`'s `.ssh`, which
/// `IdentitiesOnly` keeps out when it has any of its own (as `ssh` does).
fn key_files(config: &HostConfig, home: &Path) -> Vec<PathBuf> {
	let only = config.identities_only == Some(true);
	let sk = DEFAULT_SK_FILES.iter().filter(|_| only);
	let defaults = DEFAULT_FILES
		.iter()
		.chain(sk)
		.filter(|_| !only || config.identity_files.is_empty())
		.map(|name| home.join(".ssh").join(name));
	let mut files: Vec<PathBuf> = Vec::new();
	for path in config.identity_files.iter().cloned().chain(defaults) {
		if !files.contains(&path) {
			files.push(path);
		}
	}
	files
}

/// The public half of the key file at `path`, as `ssh` finds it: in the file
/// (a private key, encrypted or not, or a public key), else in `path.pub`.
fn public_half(path: &Path) -> Option<PublicKey> {
	let in_file = std::fs::read_to_string(path).ok().and_then(|text| {
		PublicKey::from_private(&text)
			.ok()
			.or_else(|| public_line(&text))
	});
	in_file.or_else(|| {
		let text = std::fs::read_to_string(path.with_added_extension("pub")).ok()?;
		public_line(&text)
	})
}

/// The first public key line in `text`.
fn public_line(text: &str) -> Option<PublicKey> {
	text
		.lines()
		.find_map(|line| PublicKey::from_openssh(line).ok())
}

/// The keys `source` offers, in order, and those it skips.
///
/// For `Auto` the
/// `preferred` keys (the application's own: this device's key, say) first,
/// so that they are within the keys a hello may offer however many the
/// agent holds (other sources leave them out); then agent keys in the
/// agent's order (from the agent on `agent`: [`agent::socket`]); `Auto`
/// then tries the host's `IdentityFile`s (`config`), in order, before the
/// default `id_ed25519`, `id_ecdsa` and `id_rsa` in `home`'s `.ssh`.
///
/// Under `config`'s `IdentitiesOnly` the agent's keys are only those whose
/// public half is in one of these files, in the files' order (the first key
/// may sign before the host says which it takes), and the default files
/// count only when the host has no `IdentityFile`. `preferred` keys are not
/// `ssh`'s to configure and stay.
///
/// Skipped are keys of an [`unsupported`] kind (certificates, DSA, short
/// RSA), key files that are encrypted, unreadable, a public key alone or a
/// security key's (those sign through the agent), and an unreachable agent;
/// missing key files are not worth a mention, except an `IdentityFile`
/// under `IdentitiesOnly`.
///
/// # Errors
/// When a named key file cannot be used, or `Agent` finds no agent.
#[tracing::instrument(level = "debug", skip_all, name = "remote_credentials")]
pub fn inventory(
	source: &KeySource,
	agent: Option<&Path>,
	config: &HostConfig,
	home: &Path,
	preferred: Vec<PrivateKey>,
) -> io::Result<(Vec<Credential>, Vec<Skipped>)> {
	let mut out = Vec::new();
	let mut skipped = Vec::new();
	let files = key_files(config, home);
	// Under `IdentitiesOnly`, each file's public half: the keys let in.
	let named: Option<Vec<Option<PublicKey>>> = (config.identities_only == Some(true))
		.then(|| files.iter().map(|path| public_half(path)).collect());
	// The files whose key the agent holds, by their place in `files`.
	let mut held = Vec::new();
	if *source == KeySource::Auto {
		out.extend(preferred.into_iter().map(Credential::from_key));
	}
	if matches!(source, KeySource::Auto | KeySource::Agent) {
		let socket = agent.ok_or_else(|| {
			io::Error::new(
				io::ErrorKind::NotFound,
				tr!(
					"ssh.no_agent",
					agent = "ssh-agent",
					socket = "SSH_AUTH_SOCK",
					config = "IdentityAgent none",
				),
			)
		});
		match socket.and_then(|s| agent::connect(s)?.identities().map(|keys| (s, keys))) {
			Ok((socket, keys)) => {
				let mut offered = Vec::new();
				for (blob, comment) in keys {
					let is = |key: &Option<PublicKey>| key.as_ref().is_some_and(|k| k.blob() == blob);
					let place = match &named {
						None => 0,
						Some(named) => {
							let Some(place) = named.iter().position(is) else {
								tracing::debug!(comment, "agent key kept out by IdentitiesOnly");
								continue;
							};
							held.extend((0..named.len()).filter(|&at| is(&named[at])));
							place
						},
					};
					let mut public = match PublicKey::from_blob(&blob) {
						Ok(public) => public,
						Err(error) => {
							let name = sshkey::Reader::new(&blob)
								.string()
								.map_or_default(|name| String::from_utf8_lossy(name).into_owned());
							skipped.push(Skipped {
								key:    format!("{name} {comment}"),
								reason: tr!("ssh.unreadable", error = error.to_string()),
							});
							continue;
						},
					};
					public.set_comment(comment);
					match unsupported(&public) {
						Some(reason) => skipped.push(Skipped { key: principal(&public), reason }),
						None => offered.push((place, Credential {
							public,
							signer: Signer::Agent(socket.to_path_buf(), blob),
						})),
					}
				}
				offered.sort_by_key(|(place, _)| *place);
				out.extend(offered.into_iter().map(|(_, credential)| credential));
			},
			Err(error) if *source == KeySource::Agent => return Err(error),
			Err(error) => {
				skipped.push(Skipped { key: String::from("ssh-agent"), reason: error.to_string() });
			},
		}
	}
	match source {
		KeySource::File(path) => out.push(key_file(path).map_err(|reason| {
			io::Error::other(tr!("paths.error", path = path.display().to_string(), error = reason))
		})?),
		KeySource::Auto => {
			let required = |path| named.is_some() && config.identity_files.contains(path);
			for (at, path) in files.iter().enumerate() {
				if held.contains(&at) || !(path.exists() || required(path)) {
					continue;
				}
				match key_file(path) {
					Ok(key) => out.push(key),
					Err(reason) => skipped.push(Skipped { key: path.display().to_string(), reason }),
				}
			}
		},
		KeySource::Agent => {},
	}
	for Skipped { key, reason } in &skipped {
		tracing::debug!(key = %key, reason = %reason, "key not offered");
	}
	Ok((out, skipped))
}

/// The unencrypted private key at `path` (encrypted keys belong in the
/// agent: nothing here can ask for a passphrase), if it can sign a proof;
/// else why not.
fn key_file(path: &Path) -> Result<Credential, String> {
	let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
	let key = PrivateKey::from_openssh(&text).map_err(|e| match e {
		sshkey::Error::Encrypted => tr!("ssh.encrypted", agent = "ssh-agent"),
		_ if public_line(&text).is_some() => tr!("ssh.public_only", agent = "ssh-agent"),
		e => e.to_string(),
	})?;
	if let Some(reason) = unsupported(key.public()) {
		return Err(reason);
	}
	if matches!(key.public().key(), Key::SkEd25519(..) | Key::SkEcdsaP256(..)) {
		return Err(tr!("ssh.security_key", agent = "ssh-agent"));
	}
	Ok(Credential::from_key(key))
}

/// Why a proof was not accepted (for the log: a client should hear only
/// "denied").
#[cfg(feature = "server")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
	/// The key is not in the user's `authorized_keys` (or only with options
	/// that cannot be honored: [`HARMLESS_OPTIONS`]).
	NotAuthorized,
	/// The key is authorized but of a kind proofs cannot check
	/// ([`unsupported`]).
	Unsupported,
	/// The signature is by another key than the one offered.
	WrongKey,
	/// The signature does not verify over this connection's transcript.
	BadSignature,
	/// A security key signed without the touch (or the user verification)
	/// the key's `authorized_keys` entry asks for.
	NotAttested,
	/// The proof is not an SSHSIG.
	Malformed,
}

#[cfg(feature = "server")]
impl std::fmt::Display for Reject {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(match self {
			Self::NotAuthorized => "key not authorized",
			Self::Unsupported => "key type not supported",
			Self::WrongKey => "signature by another key",
			Self::BadSignature => "signature does not verify",
			Self::NotAttested => "security key not touched, or the user not verified",
			Self::Malformed => "malformed proof",
		})
	}
}

/// The entries in `authorized_keys` at `path` whose keys may log in (those
/// with options that cannot be honored left out); none when it is missing.
#[cfg(feature = "server")]
pub fn authorized_keys(path: &Path) -> Vec<AuthorizedKey> {
	std::fs::read_to_string(path).map_or_default(|text| parse_authorized_keys(&text))
}

/// The entries in `authorized_keys` text whose keys may log in (those with
/// options that cannot be honored left out).
#[cfg(feature = "server")]
pub fn parse_authorized_keys(text: &str) -> Vec<AuthorizedKey> {
	sshkey::authorized_keys(text).filter(honorable).collect()
}

/// Whether every option on `entry` is honored: by construction
/// ([`HARMLESS_OPTIONS`]), or by [`verify`] ([`SkRequirement::OPTIONS`]).
#[cfg(feature = "server")]
fn honorable(entry: &AuthorizedKey) -> bool {
	entry.options.iter().all(|opt| {
		let name = opt.split('=').next().unwrap_or(opt).to_ascii_lowercase();
		HARMLESS_OPTIONS.contains(&name.as_str())
			|| SkRequirement::OPTIONS
				.iter()
				.any(|o| opt.eq_ignore_ascii_case(o))
	})
}

/// Checks a proof: `offered` is authorized, `signature` (SSHSIG PEM) is by
/// it, in `domain`'s namespace, over `message`.
///
/// A security key's signature must also attest what the first entry listing
/// the key asks ([`AuthorizedKey::sk_requirement`]).
///
/// # Errors
/// The first [`Reject`] that applies.
#[cfg(feature = "server")]
#[tracing::instrument(level = "debug", skip_all, name = "remote_proof")]
pub fn verify(
	domain: &ProofDomain,
	offered: &PublicKey,
	authorized: &[AuthorizedKey],
	signature: &str,
	message: &[u8],
) -> Result<(), Reject> {
	let Some(entry) = authorized.iter().find(|e| e.key.blob() == offered.blob()) else {
		return Err(Reject::NotAuthorized);
	};
	if unsupported(offered).is_some() {
		return Err(Reject::Unsupported);
	}
	let sig = Sshsig::from_pem(signature).map_err(|_| Reject::Malformed)?;
	if sig.public != offered.blob() {
		return Err(Reject::WrongKey);
	}
	offered
		.verify(&sig, domain.sshsig_namespace, message, entry.sk_requirement())
		.map_err(|e| match e {
			sshkey::Error::NotAttested => Reject::NotAttested,
			_ => Reject::BadSignature,
		})
}

// The service's checks and a Unix `ssh-agent`.
#[cfg(all(test, unix, feature = "server"))]
mod tests {
	use super::*;

	/// Tern's domain, which proofs were first made in.
	const DOMAIN: ProofDomain = ProofDomain {
		exporter_label:   b"EXPORTER-tern-auth",
		sshsig_namespace: "tern-auth@stencil.so",
		transcript_tag:   b"tern-auth-v1\0",
	};
	/// [`DOMAIN`]'s SSHSIG namespace.
	const NAMESPACE: &str = DOMAIN.sshsig_namespace;
	/// No home: `Auto` finds no default key files there.
	const NO_HOME: &str = "/nonexistent";

	/// A fresh Ed25519 key.
	fn key(comment: &str) -> PrivateKey {
		PrivateKey::ed25519(comment).expect("key")
	}

	/// A credential signing with `key` from memory.
	fn credential(key: &PrivateKey) -> Credential {
		Credential { public: key.public().clone(), signer: Signer::File(Box::new(key.clone())) }
	}

	/// An `authorized_keys` entry listing `key` without options.
	fn entry(key: &PublicKey) -> AuthorizedKey {
		AuthorizedKey { options: Vec::new(), key: key.clone() }
	}

	#[test]
	fn a_good_key_passes_and_wrong_keys_replays_and_junk_fail() {
		let me = key("me@laptop");
		let other = key("other");
		let authorized = vec![entry(me.public())];
		let pem = me.public().to_openssh();
		let (a, b, nonce) = ([1; 32], [2; 32], [3; 32]);
		let message = transcript(&DOMAIN, &a, &nonce, "me", &pem);
		let proof = credential(&me).sign(&DOMAIN, &message).expect("signs");
		assert_eq!(verify(&DOMAIN, me.public(), &authorized, &proof, &message), Ok(()));
		// Replayed on another connection (another exporter), for another
		// user, or answering another nonce.
		assert_eq!(
			verify(
				&DOMAIN,
				me.public(),
				&authorized,
				&proof,
				&transcript(&DOMAIN, &b, &nonce, "me", &pem)
			),
			Err(Reject::BadSignature)
		);
		assert_eq!(
			verify(
				&DOMAIN,
				me.public(),
				&authorized,
				&proof,
				&transcript(&DOMAIN, &a, &nonce, "root", &pem)
			),
			Err(Reject::BadSignature)
		);
		assert_eq!(
			verify(
				&DOMAIN,
				me.public(),
				&authorized,
				&proof,
				&transcript(&DOMAIN, &a, &[4; 32], "me", &pem)
			),
			Err(Reject::BadSignature)
		);
		// A key nobody authorized, and a signature by another key than the
		// one offered.
		let theirs = credential(&other).sign(&DOMAIN, &message).expect("signs");
		assert_eq!(
			verify(&DOMAIN, other.public(), &authorized, &theirs, &message),
			Err(Reject::NotAuthorized)
		);
		assert_eq!(
			verify(&DOMAIN, me.public(), &authorized, &theirs, &message),
			Err(Reject::WrongKey)
		);
		// A signature from another namespace (an ordinary `ssh-keygen -Y
		// sign`, say) proves nothing here.
		let signature = me
			.sign(&sshkey::sshsig_data("git", &message))
			.expect("signs");
		let git = Sshsig::new(me.public(), "git", signature).to_pem();
		assert_eq!(
			verify(&DOMAIN, me.public(), &authorized, &git, &message),
			Err(Reject::BadSignature)
		);
		assert_eq!(
			verify(&DOMAIN, me.public(), &authorized, "junk", &message),
			Err(Reject::Malformed)
		);
	}

	/// A security key's P-256 public half (a key standing in for its
	/// device's) and what its agent answers for SSHSIG data with given flags
	/// and counter.
	fn security_key() -> (PublicKey, impl Fn(&[u8], u8, u32) -> Vec<u8>) {
		use p256::ecdsa::signature::Signer as _;
		use sha2::{Digest as _, Sha256};
		const APPLICATION: &str = "ssh:";
		let ec = p256::ecdsa::SigningKey::from_slice(&[7; 32]).expect("key");
		let mut blob = Vec::new();
		for field in [
			&b"sk-ecdsa-sha2-nistp256@openssh.com"[..],
			b"nistp256",
			ec.verifying_key().to_sec1_point(false).as_bytes(),
			APPLICATION.as_bytes(),
		] {
			sshkey::put_string(&mut blob, field);
		}
		let sk = PublicKey::from_blob(&blob).expect("a security key");
		// What the agent answers: the key's signature over the application's
		// and the data's hashes around its flags and counter, both also after
		// the signature string.
		let reply = move |data: &[u8], flags: u8, counter: u32| {
			let mut signed = Sha256::digest(APPLICATION).to_vec();
			signed.push(flags);
			signed.extend_from_slice(&counter.to_be_bytes());
			signed.extend_from_slice(Sha256::digest(data).as_slice());
			let ecdsa: p256::ecdsa::Signature = ec.sign(&signed);
			let (r, s) = ecdsa.split_bytes();
			let mut body = Vec::new();
			sshkey::put_mpint(&mut body, &r);
			sshkey::put_mpint(&mut body, &s);
			let mut out = Vec::new();
			sshkey::put_string(&mut out, b"sk-ecdsa-sha2-nistp256@openssh.com");
			sshkey::put_string(&mut out, &body);
			out.push(flags);
			out.extend_from_slice(&counter.to_be_bytes());
			out
		};
		(sk, reply)
	}

	#[test]
	fn a_security_key_ecdsa_proof_from_the_agent_verifies_with_its_flags_and_counter() {
		let (sk, reply) = security_key();
		assert_eq!(unsupported(&sk), None, "offered");
		let authorized = [entry(&sk)];
		let message = transcript(&DOMAIN, &[1; 32], &[2; 32], "me", &sk.to_openssh());
		let data = sshkey::sshsig_data(NAMESPACE, &message);
		// User present.
		let signed = agent_signature(reply(&data, 0x01, 7)).expect("decodes");
		let signed = Sshsig::new(&sk, NAMESPACE, signed);
		assert_eq!(verify(&DOMAIN, &sk, &authorized, &signed.to_pem(), &message), Ok(()));
		// The counter is signed: a proof claiming another one fails.
		let mut forged = reply(&data, 0x01, 7);
		let last = forged.len() - 1;
		forged[last] ^= 1;
		let forged = Sshsig::new(&sk, NAMESPACE, forged).to_pem();
		assert_eq!(verify(&DOMAIN, &sk, &authorized, &forged, &message), Err(Reject::BadSignature));
	}

	#[test]
	fn a_security_key_proof_attests_what_its_authorized_keys_entry_asks() {
		let (sk, reply) = security_key();
		let message = transcript(&DOMAIN, &[1; 32], &[2; 32], "me", &sk.to_openssh());
		let data = sshkey::sshsig_data(NAMESPACE, &message);
		let proof = |flags| Sshsig::new(&sk, NAMESPACE, reply(&data, flags, 7)).to_pem();
		let line = |options: &str| format!("{options}{}\n", sk.to_openssh());
		let check = |text: &str, flags| {
			verify(&DOMAIN, &sk, &parse_authorized_keys(text), &proof(flags), &message)
		};
		// Untouched: refused unless the entry waives the touch.
		assert_eq!(check(&line(""), 0x00), Err(Reject::NotAttested));
		assert_eq!(check(&line("no-port-forwarding "), 0x00), Err(Reject::NotAttested));
		assert_eq!(check(&line("no-touch-required "), 0x00), Ok(()));
		assert_eq!(check(&line("No-Touch-Required,no-agent-forwarding "), 0x00), Ok(()));
		// An option it cannot honor still leaves the entry out.
		assert_eq!(check(&line("no-touch-required,no-pty "), 0x00), Err(Reject::NotAuthorized));
		// Asking for the user verified: a touch alone is refused.
		assert_eq!(check(&line("verify-required "), 0x01), Err(Reject::NotAttested));
		assert_eq!(check(&line("verify-required "), 0x05), Ok(()));
		// The first entry listing the key decides.
		let both = [line(""), line("no-touch-required ")].concat();
		assert_eq!(check(&both, 0x00), Err(Reject::NotAttested));
	}

	#[test]
	fn authorized_keys_entries_with_unenforceable_options_are_ignored() {
		let keys: Vec<PrivateKey> = (0..10).map(|i| key(&format!("k{i}"))).collect();
		let line = |opts: &str, k: &PrivateKey| format!("{opts}{}\n", k.public().to_openssh());
		let text = [
			line("", &keys[0]),
			line("no-port-forwarding,no-agent-forwarding,environment=\"A=b\" ", &keys[1]),
			line("command=\"/bin/true\" ", &keys[2]),
			line("from=\"10.0.0.0/8\" ", &keys[3]),
			line("restrict ", &keys[4]),
			line("expiry-time=\"20300101\" ", &keys[5]),
			line("no-pty ", &keys[6]),
			// One unenforceable option spoils an otherwise harmless list,
			// wherever it stands and however it is spelled.
			line("no-agent-forwarding,expiry-time=\"20300101\",no-x11-forwarding ", &keys[7]),
			line("pty,NO-PTY ", &keys[8]),
			line("no-user-rc,cert-authority ", &keys[9]),
			String::from("# comment\nnot a key\n"),
		]
		.concat();
		let dir = tempfile::tempdir().expect("tmp");
		let path = dir.path().join("authorized_keys");
		std::fs::write(&path, &text).expect("write");
		let allowed = authorized_keys(&path);
		let ok = |k: &PrivateKey| allowed.iter().any(|a| a.key.blob() == k.public().blob());
		assert!(ok(&keys[0]) && ok(&keys[1]));
		for (i, k) in keys.iter().enumerate().skip(2) {
			assert!(!ok(k), "entry {i} has an option a proof cannot honor");
		}
		assert_eq!(parse_authorized_keys(&text).len(), 2);
		assert!(authorized_keys(&dir.path().join("missing")).is_empty());
	}

	/// An `ssh-agent` on a socket in a temporary directory, killed when
	/// dropped.
	struct TestAgent {
		/// The agent process.
		child:  std::process::Child,
		/// Its socket.
		socket: PathBuf,
	}

	impl TestAgent {
		/// Starts one in `dir`; `None` when there is no `ssh-agent` here.
		fn start(dir: &Path) -> Option<Self> {
			let socket = dir.join("agent.sock");
			let child = std::process::Command::new("ssh-agent")
				.arg("-D")
				.arg("-a")
				.arg(&socket)
				.stdout(std::process::Stdio::null())
				.spawn()
				.ok()?;
			let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
			while !socket.exists() && std::time::Instant::now() < deadline {
				std::thread::sleep(std::time::Duration::from_millis(20));
			}
			Some(Self { child, socket })
		}

		/// `ssh-add`s the key file at `path` (and its certificate, if any).
		fn add(&self, path: &Path) {
			let added = std::process::Command::new("ssh-add")
				.arg(path)
				.env("SSH_AUTH_SOCK", &self.socket)
				.output()
				.expect("ssh-add runs");
			assert!(added.status.success(), "ssh-add: {}", String::from_utf8_lossy(&added.stderr));
		}
	}

	impl Drop for TestAgent {
		fn drop(&mut self) {
			let _ = self.child.kill();
			let _ = self.child.wait();
		}
	}

	/// An unencrypted key made by `ssh-keygen -t kind -b bits` at
	/// `dir/name`, commented `name`.
	fn keygen(dir: &Path, name: &str, kind: &str, bits: &str) -> PathBuf {
		let path = dir.join(name);
		let made = std::process::Command::new("ssh-keygen")
			.args(["-q", "-t", kind, "-b", bits, "-N", "", "-C", name, "-f"])
			.arg(&path)
			.output()
			.expect("ssh-keygen runs");
		assert!(made.status.success(), "ssh-keygen: {}", String::from_utf8_lossy(&made.stderr));
		path
	}

	/// The keys `source` offers, and those it skips, with no configuration
	/// and no home.
	fn offered(
		source: &KeySource,
		agent: Option<&Path>,
	) -> io::Result<(Vec<Credential>, Vec<Skipped>)> {
		inventory(source, agent, &HostConfig::default(), Path::new(NO_HOME), Vec::new())
	}

	/// The comments of `keys`, in order.
	fn comments(keys: &[Credential]) -> Vec<&str> {
		keys.iter().map(|k| k.public().comment()).collect()
	}

	/// The entry the `authorized_keys` line in `path.pub` makes.
	fn authorized(path: &Path) -> Vec<AuthorizedKey> {
		let pub_path = path.with_added_extension("pub");
		parse_authorized_keys(&std::fs::read_to_string(pub_path).expect("public key"))
	}

	/// Signs proofs over distinct transcripts with `credential`, each of
	/// which must verify against `authorized` (and not over another
	/// transcript). An ECDSA signature is two `mpint`s, `r` and `s`: signing
	/// goes on until one needed a leading zero byte (its top bit set) and one
	/// was shorter than the curve's field, the encodings a fixed-width
	/// conversion gets wrong.
	fn proofs_verify(credential: &Credential, authorized: &[AuthorizedKey]) {
		let field = match credential.public().key() {
			Key::Ecdsa(sshkey::Curve::P256, _) => Some(32),
			Key::Ecdsa(sshkey::Curve::P384, _) => Some(48),
			Key::Ecdsa(sshkey::Curve::P521, _) => Some(66),
			_ => None,
		};
		let (mut padded, mut short) = (false, false);
		let mut i: u32 = 0;
		while i < 4 || (field.is_some() && !(padded && short)) {
			assert!(i < 10_000, "{}: no short or padded r/s in {i} signatures", credential.openssh());
			let mut nonce = [0; 32];
			nonce[..4].copy_from_slice(&i.to_be_bytes());
			let message = transcript(&DOMAIN, &[1; 32], &nonce, "me", &credential.openssh());
			let proof = credential
				.sign(&DOMAIN, &message)
				.unwrap_or_else(|e| panic!("proof {i} by {}: {e}", credential.openssh()));
			assert_eq!(
				verify(&DOMAIN, credential.public(), authorized, &proof, &message),
				Ok(()),
				"proof {i} by {}",
				credential.openssh()
			);
			if i == 0 {
				let elsewhere = transcript(&DOMAIN, &[9; 32], &nonce, "me", &credential.openssh());
				assert_eq!(
					verify(&DOMAIN, credential.public(), authorized, &proof, &elsewhere),
					Err(Reject::BadSignature)
				);
			}
			if let Some(field) = field {
				let sig = Sshsig::from_pem(&proof).expect("sshsig");
				let mut r = sshkey::Reader::new(sig.body().expect("an ECDSA signature"));
				for _ in 0..2 {
					let int = r.string().expect("mpint");
					padded |= int.first() == Some(&0);
					short |= int.iter().skip_while(|&&b| b == 0).count() < field;
				}
			}
			i += 1;
		}
	}

	/// An OpenSSH P-521 key whose private scalar `ssh-keygen` wrote in 65
	/// bytes (as it does for a quarter of them).
	const SHORT_P521: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAArAAAABNlY2RzYS
1zaGEyLW5pc3RwNTIxAAAACG5pc3RwNTIxAAAAhQQA1nAf/OgmGCAUMfbq3RQQOK4WOCMt
J3VGR09exOiomAibpFC77ZDRS/wQln53/6TSpOhN4wOdZqGN6uxF/PF+G50AXX7xddTN28
HqX5Cl6a0DEj+7emdULCHuYkGGmBn6e6CR2P156VFpxW/k+ZNO4elNbOcF1/d4qjOj04IH
mTjAbWkAAAEItSvbE7Ur2xMAAAATZWNkc2Etc2hhMi1uaXN0cDUyMQAAAAhuaXN0cDUyMQ
AAAIUEANZwH/zoJhggFDH26t0UEDiuFjgjLSd1RkdPXsToqJgIm6RQu+2Q0Uv8EJZ+d/+k
0qToTeMDnWahjersRfzxfhudAF1+8XXUzdvB6l+QpemtAxI/u3pnVCwh7mJBhpgZ+nugkd
j9eelRacVv5PmTTuHpTWznBdf3eKozo9OCB5k4wG1pAAAAQWO8HtrXj+vez5XFNnqKPDSU
7DZJyWB6dZkvLNru98mCrCK+cjEW0VSIifUS1uC8ZZHHF8RvsXwamzKD9KkA1BKrAAAACn
Nob3J0LXA1MjEB
-----END OPENSSH PRIVATE KEY-----
";

	#[test]
	fn every_supported_key_type_proves_from_files_and_the_agent() {
		let dir = tempfile::tempdir().expect("tmp");
		let Some(agent) = TestAgent::start(dir.path()) else {
			eprintln!("no ssh-agent here; skipping");
			return;
		};
		let kinds = [
			("id_ed25519", "ed25519", "256"),
			("id_ecdsa256", "ecdsa", "256"),
			("id_ecdsa384", "ecdsa", "384"),
			("id_ecdsa521", "ecdsa", "521"),
			("id_rsa", "rsa", "2048"),
		];
		let mut files = Vec::new();
		for (name, kind, bits) in kinds {
			let path = keygen(dir.path(), name, kind, bits);
			let (keys, skipped) =
				offered(&KeySource::File(path.clone()), None).expect("the key file loads");
			assert!(skipped.is_empty(), "{skipped:?}");
			assert_eq!(keys.len(), 1);
			assert_eq!(keys[0].public().comment(), name);
			proofs_verify(&keys[0], &authorized(&path));
			agent.add(&path);
			files.push(path);
		}
		let (keys, skipped) =
			offered(&KeySource::Agent, Some(&agent.socket)).expect("the agent answers");
		assert!(skipped.is_empty(), "{skipped:?}");
		assert_eq!(keys.len(), kinds.len(), "the agent offers every key");
		for ((key, path), (name, ..)) in keys.iter().zip(&files).zip(kinds) {
			assert_eq!(key.public().comment(), name, "in the agent's order, by its comment");
			proofs_verify(key, &authorized(path));
		}

		let short = dir.path().join("id_short_p521");
		std::fs::write(&short, SHORT_P521).expect("key file");
		let key = key_file(&short).expect("a P-521 key with a short scalar loads");
		assert_eq!(key.public().comment(), "short-p521");
		proofs_verify(&key, &[entry(key.public())]);
	}

	#[test]
	fn identities_only_offers_just_the_configured_keys_of_the_agent() {
		let dir = tempfile::tempdir().expect("tmp");
		let Some(agent) = TestAgent::start(dir.path()) else {
			eprintln!("no ssh-agent here; skipping");
			return;
		};
		let ssh = dir.path().join(".ssh");
		std::fs::create_dir(&ssh).expect("mkdir");
		// The agent's order: a key of no file named below, then two others.
		let unrelated = keygen(dir.path(), "unrelated", "ed25519", "256");
		let work = keygen(dir.path(), "work", "ed25519", "256");
		let personal = keygen(dir.path(), "personal", "ecdsa", "384");
		for path in [&unrelated, &work, &personal] {
			agent.add(path);
		}
		let absent = keygen(dir.path(), "absent", "ed25519", "256");
		let default = keygen(&ssh, "id_ed25519", "ed25519", "256");
		let only = |files: &[PathBuf], preferred: Vec<PrivateKey>| {
			let config = HostConfig {
				identity_files: files.to_vec(),
				identities_only: Some(true),
				..HostConfig::default()
			};
			inventory(&KeySource::Auto, Some(&agent.socket), &config, dir.path(), preferred)
				.expect("an inventory")
		};
		let public = |path: &Path| path.with_added_extension("pub");

		// A public key file names the agent's key, whatever the agent's order.
		let (keys, skipped) = only(&[public(&personal)], Vec::new());
		assert_eq!(comments(&keys), ["personal"]);
		assert!(skipped.is_empty(), "{skipped:?}");
		proofs_verify(&keys[0], &authorized(&personal));

		// The files' order, and a key named by both of its files once.
		let (keys, skipped) = only(&[public(&personal), work.clone(), public(&work)], Vec::new());
		assert_eq!(comments(&keys), ["personal", "work"]);
		assert!(skipped.is_empty(), "{skipped:?}");

		// An encrypted key's file still names the agent's key.
		let locked = std::process::Command::new("ssh-keygen")
			.args(["-q", "-p", "-P", "", "-N", "secret", "-f"])
			.arg(&work)
			.output()
			.expect("ssh-keygen runs");
		assert!(locked.status.success(), "{}", String::from_utf8_lossy(&locked.stderr));
		std::fs::remove_file(public(&work)).expect("no public file");
		let (keys, _) = only(std::slice::from_ref(&work), Vec::new());
		assert_eq!(comments(&keys), ["work"]);

		// Not in the agent: said so, and no other key takes its place.
		let missing = dir.path().join("missing");
		let (keys, skipped) = only(&[public(&absent), missing.clone()], Vec::new());
		assert!(keys.is_empty(), "{:?}", comments(&keys));
		let named: Vec<_> = skipped.iter().map(|s| s.key.clone()).collect();
		assert_eq!(named, [public(&absent), missing].map(|p| p.display().to_string()));
		assert!(skipped[0].reason.contains("ssh-agent"), "{skipped:?}");

		// The application's own key stays, first.
		let (keys, _) = only(&[public(&personal)], vec![key("device")]);
		assert_eq!(comments(&keys), ["device", "personal"]);

		// Without an IdentityFile the default files are the configured ones.
		let (keys, skipped) = only(&[], Vec::new());
		assert_eq!(comments(&keys), ["id_ed25519"]);
		assert!(skipped.is_empty(), "{skipped:?}");
		agent.add(&default);
		let (keys, _) = only(&[], Vec::new());
		assert_eq!(comments(&keys), ["id_ed25519"], "from the agent, not again from its file");

		// `IdentitiesOnly no` keeps offering everything.
		let config = HostConfig {
			identity_files: vec![personal],
			identities_only: Some(false),
			..HostConfig::default()
		};
		let (keys, _) =
			inventory(&KeySource::Agent, Some(&agent.socket), &config, dir.path(), Vec::new())
				.expect("the agent answers");
		assert_eq!(comments(&keys), ["unrelated", "work", "personal", "id_ed25519"]);
	}

	#[test]
	fn keys_that_cannot_prove_are_skipped_with_a_reason() {
		let dir = tempfile::tempdir().expect("tmp");
		let Some(agent) = TestAgent::start(dir.path()) else {
			eprintln!("no ssh-agent here; skipping");
			return;
		};
		let plain = keygen(dir.path(), "id_ed25519", "ed25519", "256");
		let ca = keygen(dir.path(), "ca", "ed25519", "256");
		let signed = std::process::Command::new("ssh-keygen")
			.args(["-q", "-I", "tern", "-n", "me", "-s"])
			.arg(&ca)
			.arg(plain.with_extension("pub"))
			.output()
			.expect("ssh-keygen runs");
		assert!(signed.status.success(), "{}", String::from_utf8_lossy(&signed.stderr));
		let weak = keygen(dir.path(), "id_rsa1024", "rsa", "1024");
		// The key and, beside it, its certificate.
		agent.add(&plain);
		agent.add(&weak);

		let (keys, skipped) =
			offered(&KeySource::Agent, Some(&agent.socket)).expect("the agent answers");
		assert_eq!(comments(&keys), ["id_ed25519"], "only the plain Ed25519 key is offered");
		assert_eq!(skipped.len(), 2, "{skipped:?}");
		assert!(
			skipped
				.iter()
				.any(|s| format!("{} {}", s.key, s.reason).contains("cert-v01@openssh.com")),
			"{skipped:?}"
		);
		assert!(
			skipped
				.iter()
				.any(|s| s.key.contains("id_rsa1024") && s.reason.contains("1024-bit RSA")),
			"{skipped:?}"
		);

		let named = offered(&KeySource::File(weak.clone()), None).map(|_| ());
		let error = named.expect_err("a named weak key is an error").to_string();
		assert!(error.contains("1024-bit RSA"), "{error}");
		let authorized = authorized(&weak);
		assert_eq!(
			verify(&DOMAIN, &authorized[0].key, &authorized, "junk", b"message"),
			Err(Reject::Unsupported)
		);
	}
}
