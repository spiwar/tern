//! OpenSSH keys and signatures.
//!
//! The encodings `ssh-keygen`, `ssh-agent` and `authorized_keys` use: public
//! keys (wire blobs, one-line OpenSSH text, `SHA256:` fingerprints),
//! unencrypted `openssh-key-v1` private keys, SSHSIG signatures in PEM, and
//! `authorized_keys` entries.
//!
//! Keys that sign and verify: Ed25519, ECDSA on NIST P-256, P-384 and P-521,
//! RSA (signing `rsa-sha2-512`; `rsa-sha2-256` verifies too) and the security
//! keys `sk-ssh-ed25519@openssh.com` and `sk-ecdsa-sha2-nistp256@openssh.com`,
//! whose private halves only their agent can use. Any other key (DSA,
//! certificates) reads as [`Key::Other`]: it has a fingerprint, but no
//! signature by it verifies.
//!
//! Tern remoting's key authentication and its device key (a client without
//! `~/.ssh`) are built on it.
//!
//! ```ignore
//! let key = PrivateKey::ed25519("me@laptop")?;
//! let data = sshsig_data("tern-auth@stencil.so", b"challenge");
//! let proof = Sshsig::new(key.public(), "tern-auth@stencil.so", key.sign(&data)?).to_pem();
//! let sig = Sshsig::from_pem(&proof)?;
//! key.public().verify(&sig, "tern-auth@stencil.so", b"challenge", SkRequirement::TOUCH)?;
//! ```

use std::{
	fmt::{self, Write as _},
	io,
};

use p256::ecdsa::signature::{Signer as _, Verifier as _};
use sha2::{Digest as _, Sha256, Sha512};
use stencil_encoding::base64::{Engine as _, STANDARD, STANDARD_NO_PAD, decode_forgiving};
use stencil_i18n::tr;

mod i18n;

/// Why SSH data cannot be read or a signature is not accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
	/// Truncated or malformed SSH encoding, PEM or base64, or a key whose
	/// fields do not describe one (a point off its curve, a short seed).
	Malformed,
	/// A kind of key no signature can be made or checked with.
	Unsupported(String),
	/// A passphrase-protected private key (nothing here can ask for one).
	Encrypted,
	/// A security key's private half: only its agent can sign.
	SecurityKey,
	/// A private half stored with another key's public half.
	Mismatch,
	/// The signature is not by the key, over the data, in the namespace.
	BadSignature,
	/// A security key's genuine signature whose flags lack what the
	/// [`SkRequirement`] asks: it was made without a touch, or without
	/// verifying the user.
	NotAttested,
	/// RSA's private-key operation failed.
	Sign(String),
}

impl fmt::Display for Error {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Malformed => f.write_str(&tr!("error.malformed")),
			Self::Unsupported(algorithm) => {
				f.write_str(&tr!("error.unsupported", algorithm = algorithm))
			},
			Self::Encrypted => f.write_str(&tr!("error.encrypted")),
			Self::SecurityKey => f.write_str(&tr!("error.security-key")),
			Self::Mismatch => f.write_str(&tr!("error.mismatch")),
			Self::BadSignature => f.write_str(&tr!("error.bad-signature")),
			Self::NotAttested => f.write_str(&tr!("error.not-attested")),
			Self::Sign(why) => f.write_str(&tr!("error.sign", why = why)),
		}
	}
}

impl std::error::Error for Error {}

impl From<Error> for io::Error {
	fn from(error: Error) -> Self {
		Self::new(io::ErrorKind::InvalidData, error)
	}
}

/// [`std::result::Result`] defaulting to this module's [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// `ssh-ed25519`.
const ED25519: &str = "ssh-ed25519";
/// `ssh-rsa`: an RSA key (its signatures name their hash).
const RSA: &str = "ssh-rsa";
/// What RSA keys sign as here.
const RSA_SHA2_512: &str = "rsa-sha2-512";
/// The other RSA signature that verifies.
const RSA_SHA2_256: &str = "rsa-sha2-256";
/// A security key's Ed25519 key.
const SK_ED25519: &str = "sk-ssh-ed25519@openssh.com";
/// A security key's P-256 key.
const SK_ECDSA: &str = "sk-ecdsa-sha2-nistp256@openssh.com";
/// The smallest RSA modulus that verifies.
pub const MIN_RSA_BITS: usize = 2048;
/// The largest RSA modulus read (as OpenSSH's limit).
const MAX_RSA_BITS: usize = 16384;

/// A security key's signature flag: the user touched it.
const USER_PRESENT: u8 = 0x01;
/// A security key's signature flag: it verified the user (a PIN or a
/// biometric).
const USER_VERIFIED: u8 = 0x04;
/// The `authorized_keys` option waiving a security key's touch.
const NO_TOUCH_REQUIRED: &str = "no-touch-required";
/// The `authorized_keys` option asking a security key to verify the user.
const VERIFY_REQUIRED: &str = "verify-required";

/// What a security key's signature must attest through its flags.
///
/// As sshd asks it of an `authorized_keys` entry
/// ([`AuthorizedKey::sk_requirement`]): a touch unless the entry says
/// `no-touch-required`, and the user verified when it says
/// `verify-required`. Signatures by other keys carry no flags and need none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SkRequirement {
	/// The flags that must be set.
	flags: u8,
}

impl SkRequirement {
	/// The `authorized_keys` options it is read from.
	pub const OPTIONS: [&str; 2] = [NO_TOUCH_REQUIRED, VERIFY_REQUIRED];
	/// A touch: what an entry without options asks.
	pub const TOUCH: Self = Self { flags: USER_PRESENT };

	/// What an entry with `options` asks, their names matched in any case
	/// (as OpenSSH reads them).
	fn of_options<S: AsRef<str>>(options: &[S]) -> Self {
		let says = |name: &str| {
			options
				.iter()
				.any(|o| o.as_ref().eq_ignore_ascii_case(name))
		};
		let mut flags = 0;
		if !says(NO_TOUCH_REQUIRED) {
			flags |= USER_PRESENT;
		}
		if says(VERIFY_REQUIRED) {
			flags |= USER_VERIFIED;
		}
		Self { flags }
	}

	/// Whether a signature with `flags` attests what this asks.
	///
	/// # Errors
	/// [`Error::NotAttested`] when it does not.
	const fn check(self, flags: u8) -> Result<()> {
		if flags & self.flags == self.flags {
			Ok(())
		} else {
			Err(Error::NotAttested)
		}
	}
}

/// An ECDSA curve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Curve {
	/// NIST P-256 (SHA-256).
	P256,
	/// NIST P-384 (SHA-384).
	P384,
	/// NIST P-521 (SHA-512).
	P521,
}

impl Curve {
	/// The curve's SSH name (`nistp256`).
	const fn name(self) -> &'static str {
		match self {
			Self::P256 => "nistp256",
			Self::P384 => "nistp384",
			Self::P521 => "nistp521",
		}
	}

	/// The key algorithm (`ecdsa-sha2-nistp256`).
	const fn algorithm(self) -> &'static str {
		match self {
			Self::P256 => "ecdsa-sha2-nistp256",
			Self::P384 => "ecdsa-sha2-nistp384",
			Self::P521 => "ecdsa-sha2-nistp521",
		}
	}

	/// The size of a scalar (and of each signature half), in bytes.
	const fn field(self) -> usize {
		match self {
			Self::P256 => 32,
			Self::P384 => 48,
			Self::P521 => 66,
		}
	}

	/// The curve whose key algorithm is `name`.
	fn of_algorithm(name: &str) -> Option<Self> {
		[Self::P256, Self::P384, Self::P521]
			.into_iter()
			.find(|c| c.algorithm() == name)
	}
}

/// A public key's material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
	/// An Ed25519 point.
	Ed25519([u8; 32]),
	/// An ECDSA point (SEC1, uncompressed).
	Ecdsa(Curve, Vec<u8>),
	/// RSA's exponent and modulus (big-endian, no leading zeros).
	Rsa {
		/// Public exponent.
		e: Vec<u8>,
		/// Modulus.
		n: Vec<u8>,
	},
	/// A security key's Ed25519 point and its FIDO application (`ssh:`).
	SkEd25519([u8; 32], String),
	/// A security key's P-256 point and its FIDO application.
	SkEcdsaP256(Vec<u8>, String),
	/// Any other kind, by its algorithm name.
	Other(String),
}

impl Key {
	/// The key's algorithm, as its blob and OpenSSH text name it.
	pub fn algorithm(&self) -> &str {
		match self {
			Self::Ed25519(_) => ED25519,
			Self::Ecdsa(curve, _) => curve.algorithm(),
			Self::Rsa { .. } => RSA,
			Self::SkEd25519(..) => SK_ED25519,
			Self::SkEcdsaP256(..) => SK_ECDSA,
			Self::Other(name) => name,
		}
	}

	/// The size of an RSA modulus in bits; `None` for other keys.
	pub fn rsa_bits(&self) -> Option<usize> {
		match self {
			Self::Rsa { n, .. } => Some(bits(n)),
			_ => None,
		}
	}
}

/// The size in bits of the big-endian number `digits` (no leading zeros).
fn bits(digits: &[u8]) -> usize {
	digits
		.first()
		.map_or_default(|top| digits.len() * 8 - top.leading_zeros() as usize)
}

/// A public key with its comment.
#[derive(Clone, Debug)]
pub struct PublicKey {
	/// The material.
	key:     Key,
	/// The SSH wire encoding (what fingerprints hash and agents name keys by).
	blob:    Vec<u8>,
	/// The comment (`me@laptop`), possibly empty.
	comment: String,
}

impl PublicKey {
	/// The key a wire blob encodes, uncommented. A blob of an unknown kind
	/// reads as [`Key::Other`].
	///
	/// # Errors
	/// [`Error::Malformed`] when a known kind's fields are missing, extra
	/// or not a valid key.
	pub fn from_blob(blob: &[u8]) -> Result<Self> {
		let mut r = Reader::new(blob);
		let name = r.str()?;
		let key = match name {
			ED25519 => Key::Ed25519(point(r.string()?)?),
			RSA => {
				let e = r.mpint()?.to_vec();
				let n = r.mpint()?.to_vec();
				Key::Rsa { e, n }
			},
			SK_ED25519 => {
				let point = point(r.string()?)?;
				Key::SkEd25519(point, r.str()?.to_owned())
			},
			SK_ECDSA => {
				let point = ecdsa_point(Curve::P256, &mut r)?;
				Key::SkEcdsaP256(point, r.str()?.to_owned())
			},
			name => {
				let Some(curve) = Curve::of_algorithm(name) else {
					let key = Key::Other(name.to_owned());
					return Ok(Self { key, blob: blob.to_vec(), comment: String::new() });
				};
				Key::Ecdsa(curve, ecdsa_point(curve, &mut r)?)
			},
		};
		r.end()?;
		Ok(Self { key, blob: blob.to_vec(), comment: String::new() })
	}

	/// The key in an OpenSSH public key line (`ssh-ed25519 AAAA… comment`).
	///
	/// # Errors
	/// [`Error::Malformed`] when `line` is not one, or its algorithm and
	/// blob disagree.
	pub fn from_openssh(line: &str) -> Result<Self> {
		let mut fields = line.trim().splitn(3, char::is_whitespace);
		let (Some(name), Some(base64)) = (fields.next(), fields.next()) else {
			return Err(Error::Malformed);
		};
		let blob = STANDARD.decode(base64).map_err(|_| Error::Malformed)?;
		let mut key = Self::from_blob(&blob)?;
		if key.algorithm() != name {
			return Err(Error::Malformed);
		}
		fields
			.next()
			.unwrap_or_default()
			.trim()
			.clone_into(&mut key.comment);
		Ok(key)
	}

	/// The public half of the OpenSSH private key in `pem`, readable without
	/// the passphrase of an encrypted one (its comment is not, and left out).
	///
	/// # Errors
	/// [`Error::Malformed`] when `pem` is not one.
	pub fn from_private(pem: &str) -> Result<Self> {
		let raw = unarmor(PRIVATE_LABEL, pem)?;
		private_header(&mut Reader::new(&raw)).map(|(_, public)| public)
	}

	/// The key as an OpenSSH public key line (an `authorized_keys` entry).
	pub fn to_openssh(&self) -> String {
		let base64 = STANDARD.encode(&self.blob);
		match self.comment.as_str() {
			"" => format!("{} {base64}", self.algorithm()),
			comment => format!("{} {base64} {comment}", self.algorithm()),
		}
	}

	/// `SHA256:…`, as `ssh-keygen -l` shows the key.
	pub fn fingerprint(&self) -> String {
		let digest = Sha256::digest(&self.blob);
		format!("SHA256:{}", STANDARD_NO_PAD.encode(digest))
	}

	/// The key's material.
	pub const fn key(&self) -> &Key {
		&self.key
	}

	/// The key's algorithm (`ssh-ed25519`, `ecdsa-sha2-nistp256`, …).
	pub fn algorithm(&self) -> &str {
		self.key.algorithm()
	}

	/// The SSH wire encoding; two keys are the same key when these are equal.
	pub fn blob(&self) -> &[u8] {
		&self.blob
	}

	/// The comment, possibly empty.
	pub fn comment(&self) -> &str {
		&self.comment
	}

	/// Replaces the comment.
	pub fn set_comment(&mut self, comment: impl Into<String>) {
		self.comment = comment.into();
	}

	/// Checks `sig`: by this key, in `namespace`, over `message`, and, made
	/// by a security key, attesting what `requirement` asks.
	///
	/// # Errors
	/// [`Error::BadSignature`] when any of that fails; [`Error::NotAttested`]
	/// for a security key's signature lacking a flag `requirement` asks for;
	/// [`Error::Unsupported`] for a [`Key::Other`] or an RSA key under
	/// [`MIN_RSA_BITS`].
	pub fn verify(
		&self,
		sig: &Sshsig,
		namespace: &str,
		message: &[u8],
		requirement: SkRequirement,
	) -> Result<()> {
		if sig.public != self.blob || sig.namespace != namespace {
			return Err(Error::BadSignature);
		}
		let data = signed_data(namespace, &sig.hash, message)?;
		self.verify_signature(&sig.signature, &data, requirement)
	}

	/// Checks a signature blob (algorithm name and signature, SSH encoded)
	/// by this key over `data`; a security key's must also carry the flags
	/// `requirement` asks for.
	fn verify_signature(&self, blob: &[u8], data: &[u8], requirement: SkRequirement) -> Result<()> {
		/// Any failure of the curve and RSA crates is a bad signature.
		fn bad<E>(_: E) -> Error {
			Error::BadSignature
		}
		let mut r = Reader::new(blob);
		let name = r.str()?;
		match &self.key {
			Key::Ed25519(point) if name == ED25519 => {
				let sig = r.string()?;
				r.end()?;
				ed25519_verify(point, sig, data)
			},
			Key::Ecdsa(curve, point) if name == curve.algorithm() => {
				let rs = ecdsa_signature(*curve, r.string()?)?;
				r.end()?;
				match curve {
					Curve::P256 => p256::ecdsa::VerifyingKey::from_sec1_bytes(point)
						.map_err(bad)?
						.verify(data, &p256::ecdsa::Signature::from_slice(&rs).map_err(bad)?)
						.map_err(bad),
					Curve::P384 => p384::ecdsa::VerifyingKey::from_sec1_bytes(point)
						.map_err(bad)?
						.verify(data, &p384::ecdsa::Signature::from_slice(&rs).map_err(bad)?)
						.map_err(bad),
					Curve::P521 => p521::ecdsa::VerifyingKey::from_sec1_bytes(point)
						.map_err(bad)?
						.verify(data, &p521::ecdsa::Signature::from_slice(&rs).map_err(bad)?)
						.map_err(bad),
				}
			},
			Key::Rsa { e, n } if name == RSA_SHA2_512 || name == RSA_SHA2_256 => {
				use rsa::signature::Verifier as _;
				let sig = r.string()?;
				r.end()?;
				let public = rsa_public(e, n)?;
				let sig = rsa::pkcs1v15::Signature::try_from(sig).map_err(bad)?;
				if name == RSA_SHA2_512 {
					rsa::pkcs1v15::VerifyingKey::<rsa::sha2::Sha512>::new(public).verify(data, &sig)
				} else {
					rsa::pkcs1v15::VerifyingKey::<rsa::sha2::Sha256>::new(public).verify(data, &sig)
				}
				.map_err(bad)
			},
			Key::SkEd25519(point, application) if name == SK_ED25519 => {
				let sig = r.string()?;
				let (signed, flags) = sk_signed(application, &mut r, data)?;
				ed25519_verify(point, sig, &signed)?;
				requirement.check(flags)
			},
			Key::SkEcdsaP256(point, application) if name == SK_ECDSA => {
				let rs = ecdsa_signature(Curve::P256, r.string()?)?;
				let (signed, flags) = sk_signed(application, &mut r, data)?;
				p256::ecdsa::VerifyingKey::from_sec1_bytes(point)
					.map_err(bad)?
					.verify(&signed, &p256::ecdsa::Signature::from_slice(&rs).map_err(bad)?)
					.map_err(bad)?;
				requirement.check(flags)
			},
			Key::Other(name) => Err(Error::Unsupported(name.clone())),
			_ => Err(Error::BadSignature),
		}
	}
}

/// An Ed25519 point (32 bytes).
fn point(bytes: &[u8]) -> Result<[u8; 32]> {
	bytes.as_array().copied().ok_or(Error::Malformed)
}

/// An ECDSA key's curve name and point, the name matching `curve`.
fn ecdsa_point(curve: Curve, r: &mut Reader<'_>) -> Result<Vec<u8>> {
	if r.str()? != curve.name() {
		return Err(Error::Malformed);
	}
	Ok(r.string()?.to_vec())
}

/// `r || s` at the curve's field size from an SSH ECDSA signature (two
/// `mpint`s).
fn ecdsa_signature(curve: Curve, bytes: &[u8]) -> Result<Vec<u8>> {
	let mut r = Reader::new(bytes);
	let mut out = fixed(r.mpint()?, curve.field()).ok_or(Error::BadSignature)?;
	out.extend(fixed(r.mpint()?, curve.field()).ok_or(Error::BadSignature)?);
	r.end()?;
	Ok(out)
}

/// `digits` (big-endian, no leading zeros) left-padded to `size` bytes;
/// `None` when they do not fit.
fn fixed(digits: &[u8], size: usize) -> Option<Vec<u8>> {
	let mut out = vec![0; size.checked_sub(digits.len())?];
	out.extend_from_slice(digits);
	Some(out)
}

/// Verifies an Ed25519 signature (strictly: no malleable encodings).
fn ed25519_verify(point: &[u8; 32], sig: &[u8], data: &[u8]) -> Result<()> {
	let key = ed25519_dalek::VerifyingKey::from_bytes(point).map_err(|_| Error::BadSignature)?;
	let sig = ed25519_dalek::Signature::try_from(sig).map_err(|_| Error::BadSignature)?;
	key.verify_strict(data, &sig)
		.map_err(|_| Error::BadSignature)
}

/// What a security key signs for `data`: its application's hash, the flags
/// and counter that follow its signature in `r`, and the data's hash; with
/// those flags.
fn sk_signed(application: &str, r: &mut Reader<'_>, data: &[u8]) -> Result<(Vec<u8>, u8)> {
	let flags = r.u8()?;
	let counter = r.take(4)?;
	r.end()?;
	let mut out = Sha256::digest(application.as_bytes()).to_vec();
	out.push(flags);
	out.extend_from_slice(counter);
	out.extend_from_slice(Sha256::digest(data).as_slice());
	Ok((out, flags))
}

/// An RSA public key of a size that verifies.
fn rsa_public(e: &[u8], n: &[u8]) -> Result<rsa::RsaPublicKey> {
	let bits = bits(n);
	if bits < MIN_RSA_BITS {
		return Err(Error::Unsupported(tr!("error.rsa-bits", bits = bits)));
	}
	rsa::RsaPublicKey::new_with_max_size(
		rsa::BigUint::from_bytes_be(n),
		rsa::BigUint::from_bytes_be(e),
		MAX_RSA_BITS,
	)
	.map_err(|_| Error::Malformed)
}

/// A private key, with the OpenSSH PEM it was read from or made as.
#[derive(Clone)]
pub struct PrivateKey {
	/// The public half, commented.
	public: PublicKey,
	/// What signs.
	secret: Secret,
	/// `-----BEGIN OPENSSH PRIVATE KEY-----…`.
	pem:    String,
}

/// A private key's signing half.
#[derive(Clone)]
enum Secret {
	/// Ed25519.
	Ed25519(ed25519_dalek::SigningKey),
	/// ECDSA on P-256.
	P256(p256::ecdsa::SigningKey),
	/// ECDSA on P-384.
	P384(p384::ecdsa::SigningKey),
	/// ECDSA on P-521.
	P521(p521::ecdsa::SigningKey),
	/// RSA.
	Rsa(Box<rsa::RsaPrivateKey>),
	/// A security key's handle: only its agent signs.
	SecurityKey,
}

impl fmt::Debug for PrivateKey {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("PrivateKey")
			.field("public", &self.public)
			.finish_non_exhaustive()
	}
}

/// The armor of an OpenSSH private key.
const PRIVATE_LABEL: &str = "OPENSSH PRIVATE KEY";
/// The binary format's magic.
const MAGIC: &[u8] = b"openssh-key-v1\0";
/// Unencrypted private sections pad to this.
const BLOCK: usize = 8;

impl PrivateKey {
	/// A new Ed25519 key from the OS's randomness, commented `comment`.
	///
	/// # Errors
	/// When the OS has no randomness to give.
	pub fn ed25519(comment: &str) -> io::Result<Self> {
		let mut seed = [0; 32];
		let mut check = [0; 4];
		getrandom::fill(&mut seed)
			.and_then(|()| getrandom::fill(&mut check))
			.map_err(|e| io::Error::other(e.to_string()))?;
		let secret = ed25519_dalek::SigningKey::from_bytes(&seed);
		let point = secret.verifying_key().to_bytes();
		let mut blob = Vec::new();
		put_string(&mut blob, ED25519.as_bytes());
		put_string(&mut blob, &point);
		let mut section = check.repeat(2);
		section.extend_from_slice(&blob);
		put_string(&mut section, &[&seed[..], &point[..]].concat());
		put_string(&mut section, comment.as_bytes());
		section.extend((1..=BLOCK as u8).take((BLOCK - section.len() % BLOCK) % BLOCK));
		let mut raw = MAGIC.to_vec();
		for field in [&b"none"[..], b"none", b""] {
			put_string(&mut raw, field);
		}
		raw.extend_from_slice(&1_u32.to_be_bytes());
		put_string(&mut raw, &blob);
		put_string(&mut raw, &section);
		let mut public = PublicKey::from_blob(&blob)?;
		public.set_comment(comment);
		Ok(Self { public, secret: Secret::Ed25519(secret), pem: armor(PRIVATE_LABEL, &raw) })
	}

	/// The unencrypted OpenSSH private key in `pem`. OpenSSH writes an
	/// ECDSA scalar as an `mpint`, so without its leading zero bytes; it is
	/// read at the curve's size.
	///
	/// # Errors
	/// [`Error::Encrypted`] for a passphrase-protected key,
	/// [`Error::Unsupported`] for a kind that cannot sign,
	/// [`Error::Mismatch`] when the private half is another key's, and
	/// [`Error::Malformed`] otherwise.
	pub fn from_openssh(pem: &str) -> Result<Self> {
		let raw = unarmor(PRIVATE_LABEL, pem)?;
		let mut r = Reader::new(&raw);
		let (cipher, public) = private_header(&mut r)?;
		if cipher != b"none" {
			return Err(Error::Encrypted);
		}
		let section = r.string()?;
		r.end()?;
		let mut p = Reader::new(section);
		if p.take(4)? != p.take(4)? {
			return Err(Error::Malformed);
		}
		let secret = private_fields(&mut p, &public)?;
		let mut public = public;
		public.set_comment(String::from_utf8_lossy(p.string()?).into_owned());
		let padding = p.rest();
		if padding.len() >= BLOCK || padding.iter().zip(1..).any(|(&b, i)| b != i) {
			return Err(Error::Malformed);
		}
		Ok(Self { public, secret, pem: pem.to_owned() })
	}

	/// The public half (with the key's comment).
	pub const fn public(&self) -> &PublicKey {
		&self.public
	}

	/// The key as OpenSSH writes it (unencrypted).
	pub fn to_openssh(&self) -> &str {
		&self.pem
	}

	/// A signature blob (algorithm name and signature, SSH encoded) over
	/// `data`; RSA keys sign `rsa-sha2-512`.
	///
	/// # Errors
	/// [`Error::SecurityKey`] for a security key's handle, [`Error::Sign`]
	/// when RSA fails.
	pub fn sign(&self, data: &[u8]) -> Result<Vec<u8>> {
		let (name, sig) = match &self.secret {
			Secret::Ed25519(key) => {
				let sig: ed25519_dalek::Signature = key.sign(data);
				(ED25519, sig.to_bytes().to_vec())
			},
			Secret::P256(key) => {
				let sig: p256::ecdsa::Signature = key.sign(data);
				(Curve::P256.algorithm(), ecdsa_body(sig.split_bytes()))
			},
			Secret::P384(key) => {
				let sig: p384::ecdsa::Signature = key.sign(data);
				(Curve::P384.algorithm(), ecdsa_body(sig.split_bytes()))
			},
			Secret::P521(key) => {
				let sig: p521::ecdsa::Signature = key.sign(data);
				(Curve::P521.algorithm(), ecdsa_body(sig.split_bytes()))
			},
			Secret::Rsa(key) => (RSA_SHA2_512, rsa_sign(key, data)?),
			Secret::SecurityKey => return Err(Error::SecurityKey),
		};
		let mut out = Vec::new();
		put_string(&mut out, name.as_bytes());
		put_string(&mut out, &sig);
		Ok(out)
	}
}

/// An SSH ECDSA signature's body: `r` and `s` as `mpint`s.
fn ecdsa_body<T: AsRef<[u8]>>((r, s): (T, T)) -> Vec<u8> {
	let mut out = Vec::new();
	put_mpint(&mut out, r.as_ref());
	put_mpint(&mut out, s.as_ref());
	out
}

/// An `rsa-sha2-512` signature (PKCS #1 v1.5) by `key` over `data`.
fn rsa_sign(key: &rsa::RsaPrivateKey, data: &[u8]) -> Result<Vec<u8>> {
	use rsa::signature::{RandomizedSigner as _, SignatureEncoding as _};
	// Randomized: the private-key operation is blinded.
	Ok(rsa::pkcs1v15::SigningKey::<rsa::sha2::Sha512>::new(key.clone())
		.try_sign_with_rng(&mut rsa::rand_core::OsRng, data)
		.map_err(|e| Error::Sign(e.to_string()))?
		.to_vec())
}

/// The private fields of an `openssh-key-v1` section for `public`.
fn private_fields(p: &mut Reader<'_>, public: &PublicKey) -> Result<Secret> {
	if p.str()? != public.algorithm() {
		return Err(Error::Mismatch);
	}
	let mismatch = |ok: bool| ok.ok_or(Error::Mismatch);
	Ok(match public.key() {
		Key::Ed25519(point) => {
			mismatch(p.string()? == point)?;
			let pair = p.string()?;
			let (seed, half) = pair.split_first_chunk::<32>().ok_or(Error::Malformed)?;
			let key = ed25519_dalek::SigningKey::from_bytes(seed);
			mismatch(half == point && key.verifying_key().as_bytes() == point)?;
			Secret::Ed25519(key)
		},
		Key::Ecdsa(curve, point) => {
			mismatch(p.str()? == curve.name() && p.string()? == point.as_slice())?;
			let scalar = fixed(strip(p.string()?), curve.field()).ok_or(Error::Malformed)?;
			let (secret, derived) = match curve {
				Curve::P256 => {
					let key =
						p256::ecdsa::SigningKey::from_slice(&scalar).map_err(|_| Error::Malformed)?;
					let derived = key.verifying_key().to_sec1_point(false).as_bytes().to_vec();
					(Secret::P256(key), derived)
				},
				Curve::P384 => {
					let key =
						p384::ecdsa::SigningKey::from_slice(&scalar).map_err(|_| Error::Malformed)?;
					let derived = key.verifying_key().to_sec1_point(false).as_bytes().to_vec();
					(Secret::P384(key), derived)
				},
				Curve::P521 => {
					let key =
						p521::ecdsa::SigningKey::from_slice(&scalar).map_err(|_| Error::Malformed)?;
					let derived = key.verifying_key().to_sec1_point(false).as_bytes().to_vec();
					(Secret::P521(key), derived)
				},
			};
			mismatch(derived == *point)?;
			secret
		},
		Key::Rsa { e, n } => {
			let int = |bytes: &[u8]| rsa::BigUint::from_bytes_be(bytes);
			mismatch(p.mpint()? == n.as_slice() && p.mpint()? == e.as_slice())?;
			let d = p.mpint()?;
			let _iqmp = p.mpint()?;
			let (prime_p, prime_q) = (p.mpint()?, p.mpint()?);
			let key = rsa::RsaPrivateKey::from_components(int(n), int(e), int(d), vec![
				int(prime_p),
				int(prime_q),
			])
			.map_err(|_| Error::Malformed)?;
			Secret::Rsa(Box::new(key))
		},
		Key::SkEd25519(point, application) => {
			mismatch(p.string()? == point && p.str()? == application)?;
			// Flags, key handle, reserved.
			p.take(1)?;
			p.string()?;
			p.string()?;
			Secret::SecurityKey
		},
		Key::SkEcdsaP256(point, application) => {
			mismatch(
				p.str()? == Curve::P256.name()
					&& p.string()? == point.as_slice()
					&& p.str()? == application,
			)?;
			p.take(1)?;
			p.string()?;
			p.string()?;
			Secret::SecurityKey
		},
		Key::Other(name) => return Err(Error::Unsupported(name.clone())),
	})
}

/// An SSHSIG signature (`ssh-keygen -Y sign`): who signed, in which
/// namespace, with which hash of the message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sshsig {
	/// The signer's public key blob.
	pub public:    Vec<u8>,
	/// The namespace (what the signature is for).
	pub namespace: String,
	/// The hash the message was signed through (`sha512`, `sha256`).
	pub hash:      String,
	/// The signature blob (algorithm name and signature, SSH encoded; a
	/// security key's flags and counter after it).
	pub signature: Vec<u8>,
}

/// The armor of an SSHSIG.
const SSHSIG_LABEL: &str = "SSH SIGNATURE";
/// The SSHSIG magic.
const SSHSIG_MAGIC: &[u8] = b"SSHSIG";
/// The SSHSIG version written and read.
const SSHSIG_VERSION: u32 = 1;

impl Sshsig {
	/// A SHA-512 SSHSIG by `public` in `namespace` carrying `signature`
	/// (over [`sshsig_data`] of the same namespace).
	pub fn new(public: &PublicKey, namespace: &str, signature: Vec<u8>) -> Self {
		Self {
			public: public.blob.clone(),
			namespace: namespace.to_owned(),
			hash: String::from("sha512"),
			signature,
		}
	}

	/// The signature in PEM, as `ssh-keygen -Y sign` writes it.
	pub fn to_pem(&self) -> String {
		let mut raw = SSHSIG_MAGIC.to_vec();
		raw.extend_from_slice(&SSHSIG_VERSION.to_be_bytes());
		put_string(&mut raw, &self.public);
		put_string(&mut raw, self.namespace.as_bytes());
		put_string(&mut raw, b"");
		put_string(&mut raw, self.hash.as_bytes());
		put_string(&mut raw, &self.signature);
		armor(SSHSIG_LABEL, &raw)
	}

	/// The SSHSIG in `pem`.
	///
	/// # Errors
	/// [`Error::Malformed`] when it is not one.
	pub fn from_pem(pem: &str) -> Result<Self> {
		let raw = unarmor(SSHSIG_LABEL, pem)?;
		let mut r = Reader::new(&raw);
		if r.take(SSHSIG_MAGIC.len())? != SSHSIG_MAGIC || r.u32()? != SSHSIG_VERSION {
			return Err(Error::Malformed);
		}
		let public = r.string()?.to_vec();
		let namespace = r.str()?.to_owned();
		r.string()?;
		let hash = r.str()?.to_owned();
		let signature = r.string()?.to_vec();
		r.end()?;
		Ok(Self { public, namespace, hash, signature })
	}

	/// The signature blob's body: what follows its algorithm name (an ECDSA
	/// key's `mpint`s, an Ed25519 key's 64 bytes).
	///
	/// # Errors
	/// [`Error::Malformed`] when the blob is not one.
	pub fn body(&self) -> Result<&[u8]> {
		let mut r = Reader::new(&self.signature);
		r.string()?;
		r.string()
	}
}

/// What an SHA-512 SSHSIG in `namespace` signs for `message`.
pub fn sshsig_data(namespace: &str, message: &[u8]) -> Vec<u8> {
	signed_data(namespace, "sha512", message).unwrap_or_default()
}

/// What an SSHSIG in `namespace` through `hash` signs for `message`.
fn signed_data(namespace: &str, hash: &str, message: &[u8]) -> Result<Vec<u8>> {
	let digest = match hash {
		"sha512" => Sha512::digest(message).to_vec(),
		"sha256" => Sha256::digest(message).to_vec(),
		_ => return Err(Error::BadSignature),
	};
	let mut out = SSHSIG_MAGIC.to_vec();
	put_string(&mut out, namespace.as_bytes());
	put_string(&mut out, b"");
	put_string(&mut out, hash.as_bytes());
	put_string(&mut out, &digest);
	Ok(out)
}

/// One `authorized_keys` entry.
#[derive(Clone, Debug)]
pub struct AuthorizedKey {
	/// Its options (`no-pty`, `command="…"`), as written.
	pub options: Vec<String>,
	/// The key, with the line's comment.
	pub key:     PublicKey,
}

impl AuthorizedKey {
	/// What a security key's signature must attest to log in by this entry,
	/// as its options say ([`SkRequirement::OPTIONS`]).
	pub fn sk_requirement(&self) -> SkRequirement {
		SkRequirement::of_options(&self.options)
	}
}

/// The entries of `authorized_keys` text, lines that are blank, comments or
/// unreadable left out.
pub fn authorized_keys(text: &str) -> impl Iterator<Item = AuthorizedKey> + '_ {
	text.lines().filter_map(|line| {
		let line = line.trim();
		if line.is_empty() || line.starts_with('#') {
			return None;
		}
		PublicKey::from_openssh(line)
			.map(|key| AuthorizedKey { options: Vec::new(), key })
			.or_else(|_| {
				let (options, rest) = split_options(line)?;
				Ok::<_, Error>(AuthorizedKey { options, key: PublicKey::from_openssh(rest)? })
			})
			.ok()
	})
}

/// A line's leading options (comma-separated, double-quoted values may hold
/// commas, spaces and `\"`) and the rest of it.
fn split_options(line: &str) -> Result<(Vec<String>, &str)> {
	let (mut options, mut current) = (Vec::new(), String::new());
	let (mut quoted, mut escaped) = (false, false);
	for (i, c) in line.char_indices() {
		match c {
			_ if escaped => {
				current.push(c);
				escaped = false;
			},
			'\\' if quoted => {
				current.push(c);
				escaped = true;
			},
			'"' => {
				current.push(c);
				quoted = !quoted;
			},
			',' if !quoted => options.push(std::mem::take(&mut current)),
			c if c.is_whitespace() && !quoted => {
				options.push(current);
				return Ok((options, line[i..].trim_start()));
			},
			c => current.push(c),
		}
	}
	Err(Error::Malformed)
}

/// `bytes` armored as PEM under `label`, wrapped at 70 columns (as OpenSSH
/// writes it).
fn armor(label: &str, bytes: &[u8]) -> String {
	let body = STANDARD.encode(bytes);
	let mut pem = format!("-----BEGIN {label}-----\n");
	for line in body.as_bytes().chunks(70) {
		pem.push_str(std::str::from_utf8(line).unwrap_or_default());
		pem.push('\n');
	}
	let _ = writeln!(pem, "-----END {label}-----");
	pem
}

/// The bytes of the PEM block `label` in `text`.
fn unarmor(label: &str, text: &str) -> Result<Vec<u8>> {
	let begin = format!("-----BEGIN {label}-----");
	let end = format!("-----END {label}-----");
	let body = text
		.split_once(&begin)
		.and_then(|(_, rest)| rest.split_once(&end))
		.ok_or(Error::Malformed)?
		.0;
	decode_forgiving(body.as_bytes()).map_err(|_| Error::Malformed)
}

/// Reads an OpenSSH private key up to its private section: the cipher that
/// section is in (`none`: in the clear) and the public half.
fn private_header<'a>(r: &mut Reader<'a>) -> Result<(&'a [u8], PublicKey)> {
	if r.take(MAGIC.len())? != MAGIC {
		return Err(Error::Malformed);
	}
	let (cipher, _kdf, _kdf_options) = (r.string()?, r.string()?, r.string()?);
	if r.u32()? != 1 {
		return Err(Error::Malformed);
	}
	Ok((cipher, PublicKey::from_blob(r.string()?)?))
}

/// Appends an SSH string (big-endian `u32` length, then the bytes).
pub fn put_string(out: &mut Vec<u8>, bytes: &[u8]) {
	out.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_be_bytes());
	out.extend_from_slice(bytes);
}

/// Appends a non-negative `mpint` with magnitude `digits` (big-endian).
pub fn put_mpint(out: &mut Vec<u8>, digits: &[u8]) {
	let digits = strip(digits);
	if digits.first().is_some_and(|&b| b & 0x80 != 0) {
		put_string(out, &[&[0][..], digits].concat());
	} else {
		put_string(out, digits);
	}
}

/// `digits` without leading zero bytes.
fn strip(digits: &[u8]) -> &[u8] {
	&digits[digits.iter().take_while(|&&b| b == 0).count()..]
}

/// Reads SSH-encoded values (key and signature blobs, agent messages).
pub struct Reader<'a> {
	/// The data.
	buf: &'a [u8],
	/// Read position.
	at:  usize,
}

impl<'a> Reader<'a> {
	/// Reads from the start of `buf`.
	pub const fn new(buf: &'a [u8]) -> Self {
		Self { buf, at: 0 }
	}

	/// The next `n` bytes.
	///
	/// # Errors
	/// [`Error::Malformed`] when fewer are left.
	pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
		let end = self
			.at
			.checked_add(n)
			.filter(|&e| e <= self.buf.len())
			.ok_or(Error::Malformed)?;
		let out = &self.buf[self.at..end];
		self.at = end;
		Ok(out)
	}

	/// One byte.
	///
	/// # Errors
	/// [`Error::Malformed`] at the end.
	pub fn u8(&mut self) -> Result<u8> {
		Ok(self.take(1)?[0])
	}

	/// A big-endian `u32`.
	///
	/// # Errors
	/// [`Error::Malformed`] when fewer than four bytes are left.
	pub fn u32(&mut self) -> Result<u32> {
		let mut bytes = [0; 4];
		bytes.copy_from_slice(self.take(4)?);
		Ok(u32::from_be_bytes(bytes))
	}

	/// An SSH string.
	///
	/// # Errors
	/// [`Error::Malformed`] when it runs past the end.
	pub fn string(&mut self) -> Result<&'a [u8]> {
		let len = self.u32()? as usize;
		self.take(len)
	}

	/// An SSH string that is UTF-8.
	fn str(&mut self) -> Result<&'a str> {
		std::str::from_utf8(self.string()?).map_err(|_| Error::Malformed)
	}

	/// A non-negative `mpint`'s magnitude (no leading zeros).
	fn mpint(&mut self) -> Result<&'a [u8]> {
		let bytes = self.string()?;
		if bytes.first().is_some_and(|&b| b & 0x80 != 0) {
			return Err(Error::Malformed);
		}
		Ok(strip(bytes))
	}

	/// What is left.
	fn rest(&mut self) -> &'a [u8] {
		let out = &self.buf[self.at..];
		self.at = self.buf.len();
		out
	}

	/// Nothing is left.
	const fn end(&self) -> Result<()> {
		if self.at == self.buf.len() {
			Ok(())
		} else {
			Err(Error::Malformed)
		}
	}
}

// OpenSSH (`ssh-keygen`) is the oracle: keys and signatures each side makes
// must read and verify on the other.
#[cfg(all(test, unix))]
mod tests {
	use std::{
		path::Path,
		process::{Command, Output, Stdio},
	};

	use super::*;

	/// The namespace the tests sign in.
	const NAMESPACE: &str = "test@stencil.so";

	/// Runs `ssh-keygen args`, feeding it `stdin`; `None` when there is none.
	fn ssh_keygen(args: &[&str], path: &Path, stdin: &[u8]) -> Option<Output> {
		use std::io::Write as _;
		let mut child = Command::new("ssh-keygen")
			.args(args)
			.arg(path)
			.stdin(Stdio::piped())
			.stdout(Stdio::piped())
			.stderr(Stdio::piped())
			.spawn()
			.ok()?;
		child.stdin.take()?.write_all(stdin).ok()?;
		child.wait_with_output().ok()
	}

	/// `ssh-keygen`'s output, which must have succeeded.
	fn ok(output: Option<Output>) -> String {
		let output = output.expect("ssh-keygen runs");
		assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
		String::from_utf8_lossy(&output.stdout).into_owned()
	}

	#[test]
	fn keys_and_signatures_cross_with_openssh() {
		let dir = tempfile::tempdir().expect("tmp");
		if ssh_keygen(&["-l", "-f"], &dir.path().join("none"), b"").is_none() {
			eprintln!("no ssh-keygen here; skipping");
			return;
		}
		let message = b"the transcript";
		let kinds = [
			("ed25519", "256"),
			("ecdsa", "256"),
			("ecdsa", "384"),
			("ecdsa", "521"),
			("rsa", "2048"),
		];
		for (kind, bits) in kinds {
			let path = dir.path().join(format!("id_{kind}{bits}"));
			let pub_path = path.with_extension("pub");
			let keygen = ["-q", "-t", kind, "-b", bits, "-N", "", "-C", "me@laptop", "-f"];
			ok(ssh_keygen(&keygen, &path, b""));
			let key = PrivateKey::from_openssh(&std::fs::read_to_string(&path).expect("key"))
				.expect("ssh-keygen's key reads");
			let line = std::fs::read_to_string(&pub_path).expect("public key");
			assert_eq!(key.public().to_openssh(), line.trim(), "{kind}{bits}: the same public line");
			let listed = ok(ssh_keygen(&["-l", "-E", "sha256", "-f"], &pub_path, b""));
			assert!(listed.contains(&key.public().fingerprint()), "{kind}{bits}: {listed}");

			// OpenSSH signs, this verifies.
			let theirs = ok(ssh_keygen(&["-Y", "sign", "-n", NAMESPACE, "-f"], &path, message));
			let sig = Sshsig::from_pem(&theirs).expect("ssh-keygen's SSHSIG reads");
			let verify = |namespace: &str, message: &[u8]| {
				key.public()
					.verify(&sig, namespace, message, SkRequirement::TOUCH)
			};
			assert_eq!(verify(NAMESPACE, message), Ok(()), "{kind}{bits}");
			assert_eq!(verify(NAMESPACE, b"another message"), Err(Error::BadSignature));
			assert_eq!(verify("git", message), Err(Error::BadSignature));

			// This signs, OpenSSH verifies.
			let signature = key.sign(&sshsig_data(NAMESPACE, message)).expect("signs");
			let sig_path = dir.path().join("message.sig");
			std::fs::write(&sig_path, Sshsig::new(key.public(), NAMESPACE, signature).to_pem())
				.expect("signature");
			let sig_arg = sig_path.to_str().expect("a UTF-8 path");
			let check = ["-Y", "check-novalidate", "-n", NAMESPACE, "-s", sig_arg, "-f"];
			ok(ssh_keygen(&check, &pub_path, message));
		}

		// A key this made reads in OpenSSH as the same key.
		let made = PrivateKey::ed25519("made@here").expect("key");
		let path = dir.path().join("id_made");
		std::fs::write(&path, made.to_openssh()).expect("key file");
		let owner_only = std::os::unix::fs::PermissionsExt::from_mode(0o600);
		std::fs::set_permissions(&path, owner_only).expect("chmod");
		let derived = ok(ssh_keygen(&["-y", "-f"], &path, b""));
		assert!(derived.starts_with(&made.public().to_openssh()), "{derived}");
		assert_eq!(
			PrivateKey::from_openssh(made.to_openssh())
				.expect("rereads")
				.public()
				.blob(),
			made.public().blob()
		);

		// A passphrase-protected key is refused as such.
		let locked = dir.path().join("id_locked");
		ok(ssh_keygen(&["-q", "-t", "ed25519", "-N", "secret", "-f"], &locked, b""));
		let text = std::fs::read_to_string(&locked).expect("key");
		assert_eq!(PrivateKey::from_openssh(&text).map(|_| ()), Err(Error::Encrypted));
	}

	/// A security key's FIDO application.
	const APPLICATION: &str = "ssh:";

	/// A security key's public half: its `algorithm`, its point's `fields`
	/// and [`APPLICATION`].
	fn security_key(algorithm: &str, fields: &[&[u8]]) -> PublicKey {
		let mut blob = Vec::new();
		put_string(&mut blob, algorithm.as_bytes());
		for field in fields {
			put_string(&mut blob, field);
		}
		put_string(&mut blob, APPLICATION.as_bytes());
		PublicKey::from_blob(&blob).expect("a security key")
	}

	/// An SSHSIG by the security key `public` in [`NAMESPACE`] over
	/// `message`, as its agent answers: `sign`'s signature over the
	/// application's and the data's hashes around `flags` and a counter, both
	/// also after the signature string.
	fn sk_sshsig(public: &PublicKey, sign: &dyn Fn(&[u8]) -> Vec<u8>, flags: u8) -> Sshsig {
		use sha2::Digest as _;
		let counter = 7_u32.to_be_bytes();
		let mut signed = Sha256::digest(APPLICATION).to_vec();
		signed.push(flags);
		signed.extend_from_slice(&counter);
		signed.extend_from_slice(Sha256::digest(sshsig_data(NAMESPACE, b"message")).as_slice());
		let mut blob = Vec::new();
		put_string(&mut blob, public.algorithm().as_bytes());
		put_string(&mut blob, &sign(&signed));
		blob.push(flags);
		blob.extend_from_slice(&counter);
		Sshsig::new(public, NAMESPACE, blob)
	}

	#[test]
	fn security_key_signatures_must_attest_what_the_entry_asks() {
		use p256::ecdsa::signature::Signer as _;
		let ed = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
		let ec = p256::ecdsa::SigningKey::from_slice(&[7; 32]).expect("key");
		let ec_point = ec.verifying_key().to_sec1_point(false);
		let ed_sign = |data: &[u8]| {
			let sig: ed25519_dalek::Signature = ed.sign(data);
			sig.to_bytes().to_vec()
		};
		let ec_sign = |data: &[u8]| {
			let sig: p256::ecdsa::Signature = ec.sign(data);
			ecdsa_body(sig.split_bytes())
		};
		type Sign<'a> = &'a dyn Fn(&[u8]) -> Vec<u8>;
		let keys: [(PublicKey, Sign<'_>); 2] = [
			(security_key(SK_ED25519, &[&ed.verifying_key().as_bytes()[..]]), &ed_sign),
			(security_key(SK_ECDSA, &[&b"nistp256"[..], ec_point.as_bytes()]), &ec_sign),
		];
		let touch = SkRequirement::of_options::<&str>(&[]);
		let no_touch = SkRequirement::of_options(&["NO-TOUCH-REQUIRED"]);
		let verified = SkRequirement::of_options(&["no-pty", "verify-required"]);
		let verified_only = SkRequirement::of_options(&["no-touch-required", "verify-required"]);
		assert_eq!(touch, SkRequirement::TOUCH);
		for (public, sign) in &keys {
			let verify = |flags, requirement| {
				let sig = sk_sshsig(public, *sign, flags);
				public.verify(&sig, NAMESPACE, b"message", requirement)
			};
			let name = public.algorithm();
			assert_eq!(verify(0x01, touch), Ok(()), "{name}: touched");
			assert_eq!(verify(0x00, touch), Err(Error::NotAttested), "{name}: untouched");
			assert_eq!(verify(0x04, touch), Err(Error::NotAttested), "{name}: untouched");
			assert_eq!(verify(0x00, no_touch), Ok(()), "{name}: touch waived");
			assert_eq!(verify(0x01, verified), Err(Error::NotAttested), "{name}: unverified");
			assert_eq!(verify(0x04, verified), Err(Error::NotAttested), "{name}: untouched");
			assert_eq!(verify(0x05, verified), Ok(()), "{name}: touched and verified");
			assert_eq!(verify(0x04, verified_only), Ok(()), "{name}: verified");
			assert_eq!(verify(0x01, verified_only), Err(Error::NotAttested), "{name}: unverified");
			// The flags are signed: claiming a touch the key did not sign fails.
			let mut claimed = sk_sshsig(public, *sign, 0x00);
			let at = claimed.signature.len() - 5;
			claimed.signature[at] = 0x01;
			assert_eq!(
				public.verify(&claimed, NAMESPACE, b"message", touch),
				Err(Error::BadSignature),
				"{name}: forged flags"
			);
		}

		// An ordinary key's signature has no flags and needs none.
		let key = PrivateKey::ed25519("").expect("key");
		let signature = key
			.sign(&sshsig_data(NAMESPACE, b"message"))
			.expect("signs");
		let sig = Sshsig::new(key.public(), NAMESPACE, signature);
		assert_eq!(key.public().verify(&sig, NAMESPACE, b"message", verified), Ok(()));
	}

	#[test]
	fn authorized_keys_options_keep_quoted_commas_and_spaces() {
		let key = PrivateKey::ed25519("").expect("key");
		let line = key.public().to_openssh();
		let text = format!(
			"# a comment\n\n{line} plain\ncommand=\"echo a, b \\\"c\\\"\",no-pty {line} quoted\nnot \
			 a key\nno-pty\n"
		);
		let entries: Vec<_> = authorized_keys(&text).collect();
		assert_eq!(entries.len(), 2, "{entries:?}");
		assert!(entries[0].options.is_empty());
		assert_eq!(entries[0].key.comment(), "plain");
		assert_eq!(entries[1].options, ["command=\"echo a, b \\\"c\\\"\"", "no-pty"]);
		assert_eq!(entries[1].key.comment(), "quoted");
		assert!(entries.iter().all(|e| e.key.blob() == key.public().blob()));
	}
}
