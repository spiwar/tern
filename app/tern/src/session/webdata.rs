//! Browser blocks' website data stores: where each block keeps its
//! cookies, storage and caches, and the names that pick them.
//!
//! A block's page names its store ([`WebProfile`]), which sticks to the
//! block, persists in the published structure and follows on every window
//! showing it. Tern names stores by what they belong to:
//!
//! | Store ([`Store`]) | [`WebProfile`] |
//! |---|---|
//! | Shared | `Default` |
//! | a repository on this machine | `Named("folder:<abs repo root>")` |
//! | a directory on a remote host | `Named("folder:<host address>:<path>")` |
//! | a session | `Named("session:<space key>")` ([`Space::key`](super::Space::key)) |
//! | a profile the user made | `Named(<name>)` (trimmed, non-blank, no `:`) |
//! | Private | `Private` (never written to disk) |
//!
//! Scripts' stores (the agents' own, [`AGENT`]; a name an `open` gave) stay
//! bare names, so scripts can use a profile the user made; [`AGENT`] shows
//! as [`Store::Agent`], another one the user never made as
//! [`Store::Other`].
//!
//! [`Settings::browser_data`] picks the store a new block starts in
//! ([`Session::new_page_profile`]), [`Settings::browser_agent_data`] the
//! one a page scripts open starts in ([`Session::agent_page_profile`]); the
//! block's profile chip switches it (`view::webdata`).
//!
//! [`Settings::browser_data`]: crate::settings::Settings::browser_data
//! [`Settings::browser_agent_data`]: crate::settings::Settings::browser_agent_data

use std::{
	path::{Path, PathBuf},
	sync::atomic::{AtomicU64, Ordering},
};

use stencil_webview::WebProfile;

use super::{
	Session,
	hosts::{self, HostId},
};
use crate::settings::BrowserData;

/// The prefix of a repository's (or a directory's) store name.
const FOLDER: &str = "folder:";
/// The prefix of a session's store name.
const SESSION: &str = "session:";
/// The agents' own store: where the pages scripts open keep their data
/// unless Settings › General › Browser names another, or the `open` does.
pub const AGENT: &str = "agent";

/// A website data store as the profile chip and its menu show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Store {
	/// The store every block shares unless it picked another.
	Shared,
	/// A repository's: its root on this machine (`host: None`), or a
	/// directory on the remote host at `host` (its address).
	Repository {
		/// The remote host's address; `None` on this machine.
		host: Option<String>,
		/// The repository's root (on a remote host, the block's directory).
		root: PathBuf,
	},
	/// The session whose [`Space::key`](super::Space::key) this is.
	Session(String),
	/// A profile the user made ([`Settings::browser_profiles`]).
	///
	/// [`Settings::browser_profiles`]: crate::settings::Settings::browser_profiles
	Named(String),
	/// Kept in memory only, gone with the web view.
	Private,
	/// The agents' own ([`AGENT`]), unless the user made a profile so named.
	Agent,
	/// A store a script named that is no profile the user made.
	Other(String),
}

impl Store {
	/// The store `profile` names; `named` are the profiles the user made.
	pub fn of(profile: &WebProfile, named: &[String]) -> Self {
		let name = match profile {
			WebProfile::Default => return Self::Shared,
			WebProfile::Private => return Self::Private,
			WebProfile::Named(name) => name,
		};
		if let Some(rest) = name.strip_prefix(FOLDER)
			&& let Some((host, root)) = folder(rest)
		{
			return Self::Repository { host, root };
		}
		if let Some(key) = name.strip_prefix(SESSION)
			&& !key.is_empty()
		{
			return Self::Session(key.to_owned());
		}
		if named.iter().any(|n| n == name) {
			Self::Named(name.clone())
		} else if name == AGENT {
			Self::Agent
		} else {
			Self::Other(name.clone())
		}
	}

	/// The [`WebProfile`] naming this store.
	pub fn profile(&self) -> WebProfile {
		match self {
			Self::Shared => WebProfile::Default,
			Self::Private => WebProfile::Private,
			Self::Repository { host: None, root } => {
				WebProfile::Named(format!("{FOLDER}{}", root.display()))
			},
			Self::Repository { host: Some(host), root } => {
				WebProfile::Named(format!("{FOLDER}{host}:{}", root.display()))
			},
			Self::Session(key) => WebProfile::Named(format!("{SESSION}{key}")),
			Self::Agent => WebProfile::Named(AGENT.to_owned()),
			Self::Named(name) | Self::Other(name) => WebProfile::Named(name.clone()),
		}
	}
}

/// Whether `path` starts with a Windows drive root (`C:\…`).
///
/// Forward-slash drive paths (`X:/…`) are excluded because `folder:b:/srv/app`
/// (single-letter POSIX host) and `folder:fe80::a:/srv/app` (unbracketed IPv6
/// host ending in a single hex group) are valid remote store names.
const fn is_windows_drive_path(path: &str) -> bool {
	match path.as_bytes() {
		// `folder:b:\\server\share`: host `b`, and a UNC root there.
		[_, b':', b'\\', b'\\', ..] => false,
		[drive, b':', b'\\', ..] => drive.is_ascii_alphabetic(),
		_ => false,
	}
}

/// Whether `path` is a Windows absolute path (drive root, UNC share, or
/// `\\?\` / `\\.\` device path).
fn is_windows_absolute(path: &str) -> bool {
	path.starts_with(r"\\") || is_windows_drive_path(path)
}

/// Whether `path` names a root on this machine (POSIX `/…` or Windows
/// absolute path).
fn is_local_root(path: &str) -> bool {
	path.starts_with('/') || is_windows_absolute(path)
}

/// A folder store name's host and path (after `folder:`): a path naming
/// its root is this machine's; else the host's address runs to the `:`
/// before the path (`/…`, `~…`, or a Windows absolute path), or to the
/// last `:`.
fn folder(rest: &str) -> Option<(Option<String>, PathBuf)> {
	if is_local_root(rest) {
		return Some((None, PathBuf::from(rest)));
	}
	let at = rest
		.match_indices(':')
		.map(|(i, _)| i)
		.find(|&i| {
			let after = &rest[i + 1..];
			after.starts_with(['/', '~']) || is_windows_absolute(after)
		})
		.or_else(|| rest.rfind(':'))?;
	let (host, path) = (&rest[..at], &rest[at + 1..]);
	(!host.is_empty() && !path.is_empty()).then(|| (Some(host.to_owned()), PathBuf::from(path)))
}

/// The display label for a repository or remote directory path: splits
/// Windows drive, UNC, and `\\?\` paths by Windows' rules on any machine
/// while keeping `\` literal in POSIX names.
fn folder_label(root: &Path) -> String {
	if let Some((_, name)) = root.to_str().and_then(crate::pathlink::windows_split) {
		return name.to_owned();
	}
	root
		.file_name()
		.map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// `input` as the name of a profile the user makes: trimmed, `None` when
/// blank or holding `:` (which only Tern's own store names use).
pub fn profile_name(input: &str) -> Option<String> {
	let name = input.trim();
	(!name.is_empty() && !name.contains(':')).then(|| name.to_owned())
}

/// The repository holding directory `dir` on this machine: the nearest
/// folder from `dir` up holding `.git` (a folder, or a worktree's file),
/// else `dir` itself.
pub fn repository_root(dir: &Path) -> PathBuf {
	dir.ancestors()
		.find(|d| d.join(".git").exists())
		.unwrap_or(dir)
		.to_path_buf()
}

/// A new session's key ([`Space::key`](super::Space::key)): 128 random
/// bits in hex.
pub fn space_key() -> String {
	let key = crate::random().unwrap_or_else(|| {
		// Unique enough without the system's randomness: the clock's
		// nanoseconds and how many keys this process made.
		static MADE: AtomicU64 = AtomicU64::new(0);
		tracing::warn!("no randomness for a session key; using the clock");
		let nanos = web_time::SystemTime::now()
			.duration_since(web_time::UNIX_EPOCH)
			.map_or_default(|d| d.as_nanos());
		nanos ^ (u128::from(MADE.fetch_add(1, Ordering::Relaxed)) << 96)
	});
	format!("{key:032x}")
}

impl Session {
	/// The store a new browser block in directory `cwd` on host `host`
	/// starts in, as [`Settings::browser_data`] says ([`Self::data_profile`]
	/// in the current session).
	///
	/// [`Settings::browser_data`]: crate::settings::Settings::browser_data
	pub fn new_page_profile(&self, cwd: &Path, host: HostId) -> WebProfile {
		self.data_profile(&self.settings.browser_data, cwd, host, &self.current_space().key)
	}

	/// The store a page scripts open over block `owner` naming none starts
	/// in, as [`Settings::browser_agent_data`] says: the agents' own
	/// ([`AGENT`]) unless it names another ([`Self::data_profile`], by
	/// `owner`'s directory and session).
	///
	/// [`Settings::browser_agent_data`]: crate::settings::Settings::browser_agent_data
	pub fn agent_page_profile(&self, owner: u64) -> WebProfile {
		let agent = || WebProfile::Named(AGENT.to_owned());
		let Some(data) = &self.settings.browser_agent_data else {
			return agent();
		};
		let Some(pane) = self.pane(owner) else {
			return agent();
		};
		let space = self
			.pane_space(owner)
			.and_then(|s| self.space_of(s))
			.unwrap_or_else(|| self.current_space());
		self.data_profile(data, &pane.dir.path, hosts::host_of(owner), &space.key)
	}

	/// The store `data` names for a block in directory `cwd` on host
	/// `host` in the session keyed `space`: the shared one, its repository's
	/// ([`repository_root`] on this machine; elsewhere the directory, named
	/// with its host), the session's or a profile the user made.
	fn data_profile(&self, data: &BrowserData, cwd: &Path, host: HostId, space: &str) -> WebProfile {
		match data {
			BrowserData::Shared => WebProfile::Default,
			BrowserData::Repository => self.folder_store(cwd, host).profile(),
			BrowserData::Session => Store::Session(space.to_owned()).profile(),
			BrowserData::Profile(name) => Store::Named(name.clone()).profile(),
		}
	}

	/// The repository store of a block in directory `cwd` on host `host`.
	pub fn folder_store(&self, cwd: &Path, host: HostId) -> Store {
		if hosts::on_this_machine(host) {
			Store::Repository { host: None, root: repository_root(cwd) }
		} else {
			let address = self.host(host).map_or_default(|h| h.address().to_owned());
			Store::Repository { host: Some(address), root: cwd.to_path_buf() }
		}
	}

	/// The store browser block `id` keeps its page in, if it is one.
	pub fn page_store(&self, id: u64) -> Option<Store> {
		let page = self.pane(id)?.page()?;
		Some(Store::of(&page.profile, &self.settings.browser_profiles))
	}

	/// What the profile chip calls `store`: "Shared", the repository's
	/// folder name, the session's name, the profile's name, "Private",
	/// "Agents", or a script's store's raw name.
	pub fn store_label(&self, store: &Store) -> String {
		match store {
			Store::Shared => stencil_i18n::tr!("cli.session_webdata.shared").into_owned(),
			Store::Private => stencil_i18n::tr!("cli.session_webdata.private").into_owned(),
			Store::Agent => stencil_i18n::tr!("cli.session_webdata.agents").into_owned(),
			Store::Repository { root, .. } => folder_label(root),
			Store::Session(key) => self.spaces.iter().find(|s| s.key == *key).map_or_else(
				|| stencil_i18n::tr!("cli.session_webdata.session").into_owned(),
				|s| s.name.clone(),
			),
			Store::Named(name) | Store::Other(name) => name.clone(),
		}
	}

	/// Moves browser block `id`'s tabs to `profile`'s store (each page loads
	/// again there in every window); whether it changed.
	pub fn set_page_profile(&mut self, id: u64, profile: WebProfile) -> bool {
		let moved = self
			.pane_mut(id)
			.and_then(super::Pane::tabs_mut)
			.is_some_and(|tabs| {
				tabs
					.pages_mut()
					.fold(false, |moved, page| page.move_to(profile.clone()) | moved)
			});
		if moved {
			self.touch();
		}
		moved
	}
}

#[cfg(test)]
mod tests {
	use std::fs;

	use super::*;

	#[test]
	fn store_names_read_back_as_the_store_they_name() {
		let named = [String::from("Work")];
		let stores = [
			Store::Shared,
			Store::Private,
			Store::Repository { host: None, root: PathBuf::from("/src/stencil") },
			Store::Repository {
				host: Some(String::from("me@box:22")),
				root: PathBuf::from("/srv/app"),
			},
			Store::Repository { host: Some(String::from("box")), root: PathBuf::from("~/app") },
			Store::Session(String::from("00ff")),
			Store::Named(String::from("Work")),
			Store::Agent,
			Store::Other(String::from("scraper")),
		];
		for store in stores {
			assert_eq!(Store::of(&store.profile(), &named), store, "{store:?}");
		}
		// A user's profile is a bare name, which scripts may name too.
		assert_eq!(Store::Named(String::from("Work")).profile(), WebProfile::Named("Work".into()));
		assert_eq!(Store::of(&WebProfile::Named("Work".into()), &[]), Store::Other("Work".into()));
		// A profile the user named `agent` is theirs, not the agents' own.
		let agent = WebProfile::Named(AGENT.into());
		assert_eq!(Store::of(&agent, &[AGENT.into()]), Store::Named(AGENT.into()));
	}

	#[test]
	fn windows_and_remote_windows_folder_stores_round_trip() {
		let named = [];
		let stores = [
			Store::Repository { host: None, root: PathBuf::from(r"C:\Users\me\tern") },
			Store::Repository { host: None, root: PathBuf::from(r"C:\") },
			Store::Repository { host: None, root: PathBuf::from(r"\\?\C:\Users\me\tern") },
			Store::Repository { host: None, root: PathBuf::from(r"\\server\share\tern") },
			Store::Repository {
				host: Some(String::from("winbox")),
				root: PathBuf::from(r"C:\Users\me\tern"),
			},
			Store::Repository {
				host: Some(String::from("me@winbox:22")),
				root: PathBuf::from(r"C:\Users\me\tern"),
			},
			Store::Repository {
				host: Some(String::from("[::1]:22")),
				root: PathBuf::from(r"C:\repo"),
			},
			Store::Repository { host: Some(String::from("fe80::a")), root: PathBuf::from(r"C:\repo") },
			Store::Repository {
				host: Some(String::from("winbox")),
				root: PathBuf::from(r"\\server\share\tern"),
			},
			Store::Repository {
				host: Some(String::from("b")),
				root: PathBuf::from(r"\\server\share\tern"),
			},
			Store::Repository { host: Some(String::from("b")), root: PathBuf::from("/srv/app") },
			Store::Repository { host: Some(String::from("fe80::a")), root: PathBuf::from("/srv/app") },
			Store::Repository {
				host: Some(String::from("me@box:22")),
				root: PathBuf::from("/srv/app"),
			},
			Store::Repository { host: Some(String::from("box")), root: PathBuf::from("~/app") },
			Store::Repository { host: Some(String::from("box")), root: PathBuf::from("relative/dir") },
		];
		for store in stores {
			assert_eq!(Store::of(&store.profile(), &named), store, "{store:?}");
		}

		for bad in ["folder:", "folder:C:", "folder:box:", "folder::/a"] {
			assert_eq!(
				Store::of(&WebProfile::Named(bad.into()), &named),
				Store::Other(bad.into()),
				"{bad:?}"
			);
		}
	}

	#[test]
	fn folder_labels_handle_posix_and_windows_paths() {
		let cases = [
			("/", "/"),
			("/src/stencil", "stencil"),
			("/src/stencil/", "stencil"),
			(r"C:\Users\me\tern", "tern"),
			(r"C:\Users\me\tern\", "tern"),
			(r"C:\", r"C:\"),
			(r"\\?\C:\", r"\\?\C:\"),
			(r"\\?\C:\Users\me\tern", "tern"),
			(r"\\server\share\tern", "tern"),
			(r"\\?\UNC\server\share", "share"),
			(r"\\", r"\\"),
			("~/app", "app"),
			("~", "~"),
		];
		for (raw, expected) in cases {
			assert_eq!(folder_label(Path::new(raw)), expected, "{raw:?}");
		}
		#[cfg(not(windows))]
		assert_eq!(folder_label(Path::new(r"/srv/foo\bar")), r"foo\bar");
	}

	#[test]
	fn profile_names_are_trimmed_and_never_blank_or_hold_a_colon() {
		assert_eq!(profile_name("  Work "), Some(String::from("Work")));
		assert_eq!(profile_name("a b"), Some(String::from("a b")));
		for bad in ["", "   ", "\t", "folder:x", ":", "work:"] {
			assert_eq!(profile_name(bad), None, "{bad:?}");
		}
	}

	#[test]
	fn a_repository_is_the_nearest_folder_holding_git_else_the_directory() {
		let tmp = tempfile::tempdir().expect("a temp dir");
		let repo = tmp.path().join("repo");
		let deep = repo.join("crates/a/src");
		fs::create_dir_all(&deep).expect("dirs");
		fs::create_dir_all(repo.join(".git")).expect(".git");
		assert_eq!(repository_root(&deep), repo);
		assert_eq!(repository_root(&repo), repo);
		// A worktree's `.git` is a file.
		let worktree = tmp.path().join("wt");
		fs::create_dir_all(worktree.join("sub")).expect("dirs");
		fs::write(worktree.join(".git"), "gitdir: elsewhere").expect(".git file");
		assert_eq!(repository_root(&worktree.join("sub")), worktree);
		let plain = tmp.path().join("plain/dir");
		fs::create_dir_all(&plain).expect("dirs");
		assert_eq!(repository_root(&plain), plain);
	}

	#[test]
	fn session_keys_are_128_random_bits_in_hex() {
		let (a, b) = (space_key(), space_key());
		assert_eq!(a.len(), 32);
		assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
		assert_ne!(a, b);
	}
}
