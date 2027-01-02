//! Who reads the git status of the repository the Files pane shows.
//!
//! Three readers may want one checkout's `git status`: the Files engine (its
//! tree's marks and header, on every change the watcher reports,
//! [`stencil_files::worker`]), an open repository's worker (the git views'
//! working tree, richer: renames, every untracked file, line counts) and
//! the pane headers ([`crate::gitinfo`]). One run per change serves them
//! all, by this rule:
//!
//! - While a git view on screen shows the repository holding the Files pane's
//!   root (on this machine, the pane showing, the repository read once), the
//!   engine lends its runs there
//!   ([`stencil_files::worker::Worker::lend_status`]): a run falling due asks
//!   that repository to refresh instead, and each status read the repository
//!   applies goes back to the engine
//!   ([`stencil_git::repo::RepoSession::worktree_status`]), which sends the
//!   tree its delta as from its own run. The engine's watcher is then the
//!   repository's clock: the git view's periodic poll sits out ([`lent_to`],
//!   `crate::view::git`), and a finished command or window focus asks the
//!   engine, not the repository.
//! - Otherwise the engine runs `git status` itself.
//! - Either way the pane headers in that checkout show the Files root's summary
//!   ([`super::covers`]) instead of reading it themselves.
//!
//! Without the Files pane, the pane headers in a repository a git view
//! keeps reading show that read ([`git_covers`]), so a terminal and a git
//! view on one checkout also cost one run per change.
//!
//! Remote hosts keep their engine's own runs (it runs in their daemon), as
//! does a build without in-process git or engine (a browser tab).

#[cfg(native)]
use std::path::Path;
use std::path::PathBuf;

#[cfg(native)]
use stencil_files::proto::Request;
use stencil_git::repos::Place;
#[cfg(native)]
use stencil_thread::{Qos, Wake, blocking};

use crate::session::{Session, hosts};
#[cfg(native)]
use crate::view::services::Capability;

/// The lend's state ([`super::Files::lend`]).
#[derive(Default)]
#[cfg_attr(wasm, allow(dead_code, reason = "a browser tab runs no engine of its own"))]
pub struct Lend {
	/// The repositories on screen in the git views and the Files pane's git
	/// tabs, as they last named them ([`shown`]).
	shown:    Vec<Place>,
	/// The lent repository: the engine's spelling of its root, and the
	/// place the git views open it at.
	to:       Option<(PathBuf, Place)>,
	/// The engine's asks taken ([`stencil_files::worker::Worker::status_asks`]).
	asks:     u64,
	/// The repository's status read last supplied
	/// ([`stencil_git::repo::StatusRead::count`]); `None` before one.
	supplied: Option<u64>,
	/// The Files engine's repository and its match among the current shown
	/// places.
	#[cfg(native)]
	lookup:   Option<(PathBuf, Lookup)>,
}

/// Names the repositories on screen in the git views and the Files pane's
/// git tabs (every render of them), then hands the status over again.
pub fn shown(session: &mut Session, roots: &[Place]) {
	let lend = &mut session.files.lend;
	if lend.shown != roots {
		lend.shown = roots.to_vec();
		#[cfg(native)]
		{
			lend.lookup = None;
		}
		sync(session);
	}
}

/// The repository the Files engine lends its status runs to, as the git
/// views open it; `None` while it runs them itself.
pub fn lent_to(session: &Session) -> Option<&Place> {
	session.files.lend.to.as_ref().map(|(_, place)| place)
}

/// The repositories git views on screen keep reading, as covers for the
/// pane headers there ([`crate::gitinfo::Cover`]).
///
/// Each on this machine with a status read landed, unfailed, that a file
/// watch keeps fresh ([`crate::gitwatch`]) or that is no older than
/// [`crate::gitinfo::cover_lasts`]; not the lent one, which the Files
/// root's cover already names ([`super::covers`]).
#[cfg(native)]
pub fn git_covers(session: &Session) -> Vec<crate::gitinfo::Cover> {
	let now = web_time::Instant::now();
	let lent = lent_to(session);
	session
		.files
		.lend
		.shown
		.iter()
		.filter(|place| place.host == hosts::LOCAL && Some(*place) != lent)
		.filter_map(|place| {
			let repo = session.repos.get(place)?;
			let read = repo.status_read();
			let at = read.at.filter(|_| !read.failed)?;
			let live = session.gitwatch.covers(place);
			let fresh = now.saturating_duration_since(at) < crate::gitinfo::cover_lasts(read.took);
			(live || fresh).then(|| crate::gitinfo::Cover {
				root: place.root.clone(),
				summary: repo.worktree_summary(),
				reads: read.count,
				live,
			})
		})
		.collect()
}

/// Which repository a local command may need to refresh. The session
/// resolves shell paths and aliases on a worker, not while pumping output.
#[cfg(native)]
pub(crate) fn command_root(files: &super::Files) -> Option<&Path> {
	files
		.root()
		.filter(|root| root.key.host == hosts::LOCAL && files.backend_shown(root.key.host))?
		.repo
		.as_deref()
}

/// Refresh only if the Files pane still shows the same repository.
#[cfg(native)]
pub(crate) fn command_finished(files: &super::Files, root: &Path) {
	if command_root(files) == Some(root) {
		files.send(hosts::LOCAL, Request::Refresh);
	}
}

/// Applies alias matches on the Git wake, so the Git view updates its watches
/// when the Files engine takes over watching a repository.
pub(crate) fn poll(session: &mut Session) -> bool {
	#[cfg(native)]
	if let Some((_, lookup)) = &mut session.files.lend.lookup {
		lookup.poll();
	}
	sync(session)
}

/// Brings the lend in step with the shown views and reports a change of owner.
/// Forwards status requests and completed reads between the two engines.
pub fn sync(session: &mut Session) -> bool {
	#[cfg(native)]
	{
		let target = target(session);
		let files = &mut session.files;
		let lend = &mut files.lend;
		let Some(engine) = files
			.backends
			.iter()
			.find_map(|(host, backend)| match backend {
				super::Backend::Local(worker) if *host == hosts::LOCAL => Some(worker),
				_ => None,
			})
		else {
			return lend.to.take().is_some();
		};
		let changed = lend.to != target;
		if changed {
			tracing::debug!(to = ?target.as_ref().map(|(_, place)| &place.root), "files status lent");
			engine.lend_status(target.as_ref().map(|(repo, _)| repo.clone()));
			lend.asks = engine.status_asks();
			lend.supplied = None;
			lend.to = target;
		}
		let Some((repo, place)) = &lend.to else {
			return changed;
		};
		if changed && repo != &place.root {
			// Found late, by another spelling: the files may have changed since
			// the Git view's last read, so only its next one counts.
			lend.supplied = session.repos.get(place).map(|r| r.status_read().count);
			session.repos.refresh(place);
			return true;
		}
		let asks = engine.status_asks();
		if asks != lend.asks {
			lend.asks = asks;
			session.repos.refresh(place);
		}
		let Some(repository) = session.repos.get(place) else {
			return changed;
		};
		let read = repository.status_read();
		if lend.supplied == Some(read.count) {
			return changed;
		}
		lend.supplied = Some(read.count);
		let status = if read.failed {
			Err(String::from("the repository's status read failed"))
		} else {
			Ok(repository.worktree_status())
		};
		engine.supply_status(repo.clone(), status, read.took);
		changed
	}
	#[cfg(wasm)]
	{
		let _ = session;
		false
	}
}

/// What the engine should lend its runs to now: the repository holding the
/// shown root, on this machine, when a git view on screen shows it and its
/// first read landed.
#[cfg(native)]
fn target(session: &mut Session) -> Option<(PathBuf, Place)> {
	let files = &session.files;
	let repo = if hosts::runs_git_here(hosts::LOCAL) && files.backend_shown(hosts::LOCAL) {
		files
			.root()
			.filter(|r| r.opened)
			.and_then(|r| r.repo.as_ref())
	} else {
		None
	};
	let Some(repo) = repo else {
		session.files.lend.lookup = None;
		return None;
	};
	if files.lend.lookup.as_ref().is_none_or(|(at, _)| at != repo) {
		let lookup = Lookup::start(
			repo,
			&files.lend.shown,
			|| session.waker_for(Capability::Git),
			|path| std::fs::canonicalize(path).ok(),
		);
		session.files.lend.lookup = Some((repo.clone(), lookup));
	}
	let (repo, lookup) = session.files.lend.lookup.as_ref()?;
	let place = lookup.found()?;
	session.repos.get(place).filter(|r| r.ready)?;
	Some((repo.clone(), place.clone()))
}

/// A match may need filesystem access when the engine and Git views spell
/// the same path differently. Dropping the lookup retires its response.
#[cfg(native)]
enum Lookup {
	Pending(flume::Receiver<Option<Place>>),
	Ready(Option<Place>),
}

#[cfg(native)]
impl Lookup {
	fn start(
		repo: &Path,
		shown: &[Place],
		wake: impl FnOnce() -> Wake,
		canonicalize: impl Fn(&Path) -> Option<PathBuf> + Send + 'static,
	) -> Self {
		let local = || shown.iter().filter(|p| p.host == hosts::LOCAL);
		if let Some(exact) = local().find(|p| p.root == repo) {
			return Self::Ready(Some(exact.clone()));
		}
		let candidates: Vec<_> = local().cloned().collect();
		if candidates.is_empty() {
			return Self::Ready(None);
		}
		let path = repo.to_owned();
		let wake = wake();
		let (tx, rx) = flume::bounded(1);
		if let Err(error) = blocking::run(Qos::User, move || {
			if tx.is_disconnected() {
				return;
			}
			let found = canonicalize(&path).and_then(|real| {
				candidates.into_iter().find(|place| {
					!tx.is_disconnected() && canonicalize(&place.root).as_ref() == Some(&real)
				})
			});
			if tx.send(found).is_ok() {
				wake.wake();
			}
		}) {
			tracing::warn!(%error, path = %repo.display(), "cannot start repository alias lookup");
			return Self::Ready(None);
		}
		Self::Pending(rx)
	}

	fn poll(&mut self) {
		let Self::Pending(rx) = self else { return };
		match rx.try_recv() {
			Ok(found) => *self = Self::Ready(found),
			Err(flume::TryRecvError::Disconnected) => *self = Self::Ready(None),
			Err(flume::TryRecvError::Empty) => {},
		}
	}

	fn found(&self) -> Option<&Place> {
		match self {
			Self::Ready(found) => found.as_ref(),
			Self::Pending(_) => None,
		}
	}
}

#[cfg(all(test, native))]
mod tests {
	use std::time::Duration;

	use super::*;

	const LIMIT: Duration = Duration::from_secs(5);

	#[test]
	fn repository_alias_lookup_does_not_wait_on_the_window_thread() {
		let origin = std::thread::current().id();
		let shown = Place::local(PathBuf::from("checkout"));
		let (resume, blocked) = flume::bounded(1);
		let (wake, ready) = flume::bounded(1);
		let canonical = move |path: &Path| {
			assert_ne!(
				std::thread::current().id(),
				origin,
				"resolving a repository alias blocked the window thread"
			);
			if path == Path::new("alias") {
				blocked
					.recv()
					.expect("the window could carry on before releasing the disk read");
			}
			Some(PathBuf::from("checkout"))
		};

		let mut lookup = Lookup::start(
			Path::new("alias"),
			std::slice::from_ref(&shown),
			|| Wake::Channel(wake),
			canonical,
		);
		lookup.poll();
		assert_eq!(lookup.found(), None);
		resume.send(()).unwrap();
		ready
			.recv_timeout(LIMIT)
			.expect("the lookup wakes the window when it answers");
		lookup.poll();
		assert_eq!(lookup.found(), Some(&shown));
	}

	#[test]
	fn exact_paths_match_only_local_repositories_without_io() {
		let root = PathBuf::from("checkout");
		let local = Place::local(root.clone());
		let foreign = Place::new(1, root.clone());
		let no_io = || panic!("exact paths and remote-only views don't need a filesystem lookup");
		assert_eq!(
			Lookup::start(&root, &[foreign.clone(), local.clone()], no_io, |_| unreachable!()).found(),
			Some(&local)
		);
		assert_eq!(Lookup::start(&root, &[foreign], no_io, |_| unreachable!()).found(), None);
	}

	#[cfg(unix)]
	#[test]
	fn a_shown_repository_is_matched_through_another_spelling_of_its_root() {
		let home = tempfile::tempdir().expect("a directory");
		let real = std::fs::canonicalize(home.path()).expect("its real path");
		let repo = real.join("repo");
		std::fs::create_dir(&repo).expect("the repository");
		let link = real.join("link");
		std::os::unix::fs::symlink(&repo, &link).expect("a link");
		let shown = Place::local(repo);
		let (wake, ready) = flume::bounded(1);
		let mut lookup = Lookup::start(
			&link,
			std::slice::from_ref(&shown),
			|| Wake::Channel(wake),
			|path| std::fs::canonicalize(path).ok(),
		);
		ready.recv_timeout(LIMIT).expect("the symlink is resolved");
		lookup.poll();
		assert_eq!(lookup.found(), Some(&shown));
	}
}
