//! The app's helper ([`MacBundle::helper`](crate::MacBundle::helper)): a
//! background app inside its macOS bundle, at
//! [`helper_bundle`](crate::helper_bundle), whose executable of its own,
//! named as the app's, runs a long-lived process Launch Services must not
//! take for the app (Tern's menu bar extra, `tern-tray`).
//!
//! [`helper_program`] finds the helper's executable for the app's, and
//! [`app_program`] the app's executable for the helper's: a process of the
//! helper starts the app's own processes (its agents, its windows) as the
//! app.

use std::{
	fs,
	path::{Path, PathBuf},
};

use crate::AppIdentity;

/// The executable of `app`'s helper for the app's `exe`.
///
/// That is the helper's when `exe` (or its canonical target, when `exe` is a
/// symlink such as a command-line link on `PATH`) is a macOS bundle's
/// executable (`<App>.app/Contents/MacOS/<exe>`) and the bundle carries the
/// helper; else `exe` (another system, a development build, an older bundle).
pub fn helper_program(app: &AppIdentity, exe: &Path) -> PathBuf {
	let Some(helper) = crate::helper_bundle(app) else {
		return exe.to_owned();
	};
	through_links(exe, |path| helper_for(&helper, path))
}

/// The helper executable inside `exe`'s enclosing bundle, when `exe` sits
/// directly in `<App>.app/Contents/MacOS` and the bundle carries `helper`.
fn helper_for(helper: &str, exe: &Path) -> Option<PathBuf> {
	let name = exe.file_name()?;
	let bundle = exe
		.parent()
		.filter(|dir| dir.ends_with("Contents/MacOS"))?
		.parent()?
		.parent()?;
	let program = bundle.join(helper).join("Contents/MacOS").join(name);
	program.is_file().then_some(program)
}

/// The app's own executable for `exe`: the enclosing bundle's
/// `Contents/MacOS/<exe>` when `exe` (or its canonical target) is the
/// executable of `app`'s helper ([`helper_program`]), else `exe`.
pub fn app_program(app: &AppIdentity, exe: &Path) -> PathBuf {
	let Some(helper) = crate::helper_bundle(app) else {
		return exe.to_owned();
	};
	through_links(exe, |path| app_for(&helper, path))
}

/// The enclosing bundle's `Contents/MacOS/<exe>` when `exe` sits directly in
/// `<App>.app/<helper>/Contents/MacOS`.
fn app_for(helper: &str, exe: &Path) -> Option<PathBuf> {
	let name = exe.file_name()?;
	let dir = exe.parent()?;
	let within = Path::new(helper).join("Contents/MacOS");
	if !dir.ends_with(&within) {
		return None;
	}
	let bundle = dir.ancestors().nth(within.components().count())?;
	let program = bundle.join("Contents/MacOS").join(name);
	program.is_file().then_some(program)
}

/// `find` on `exe`, else on its canonical target; `exe` when neither matches.
fn through_links(exe: &Path, find: impl Fn(&Path) -> Option<PathBuf>) -> PathBuf {
	find(exe)
		.or_else(|| find(&fs::canonicalize(exe).ok()?))
		.unwrap_or_else(|| exe.to_owned())
}

#[cfg(test)]
mod tests {
	use std::fs;

	use super::{app_program, helper_program};
	use crate::{AppIdentity, BundleConfig, MacBundle};

	fn app(helper: Option<&'static str>) -> AppIdentity {
		AppIdentity {
			id:     "so.stencil.example".into(),
			name:   "Example".into(),
			icon:   None,
			bundle: BundleConfig {
				mac: MacBundle { helper, ..MacBundle::DEFAULT },
				..BundleConfig::DEFAULT
			},
		}
	}

	#[test]
	fn the_app_and_its_helper_map_to_each_others_executable() {
		let root = tempfile::tempdir().expect("a temporary folder");
		let macos = root.path().join("Example.app/Contents/MacOS");
		fs::create_dir_all(&macos).expect("the bundle's folder");
		let exe = macos.join("example");
		fs::write(&exe, "").expect("the executable");
		let tray = app(Some("Tray"));
		// An older bundle carries no helper.
		assert_eq!(helper_program(&tray, &exe), exe);
		let helper = root
			.path()
			.join("Example.app/Contents/Helpers/Example Tray.app/Contents/MacOS");
		fs::create_dir_all(&helper).expect("the helper's folder");
		let own = helper.join("example");
		fs::write(&own, "").expect("the helper's executable");
		assert_eq!(helper_program(&tray, &exe), own);
		assert_eq!(app_program(&tray, &own), exe);
		// Each is its own program already.
		assert_eq!(helper_program(&tray, &own), own);
		assert_eq!(app_program(&tray, &exe), exe);
		// An app without a helper runs its executable everywhere.
		let plain = app(None);
		assert_eq!(helper_program(&plain, &exe), exe);
		assert_eq!(app_program(&plain, &own), own);
		// Outside a bundle, as a development build runs.
		let bare = root.path().join("example");
		assert_eq!(helper_program(&tray, &bare), bare);
		assert_eq!(app_program(&tray, &bare), bare);
	}

	#[cfg(unix)]
	#[test]
	fn symlinks_to_the_app_or_helper_resolve_through_the_bundle() {
		use std::os::unix::fs::symlink;

		let root = tempfile::tempdir().expect("a temporary folder");
		let macos = root.path().join("Example.app/Contents/MacOS");
		fs::create_dir_all(&macos).expect("the bundle's folder");
		let exe = macos.join("example");
		fs::write(&exe, "").expect("the executable");
		let helper = root
			.path()
			.join("Example.app/Contents/Helpers/Example Tray.app/Contents/MacOS");
		fs::create_dir_all(&helper).expect("the helper's folder");
		let own = helper.join("example");
		fs::write(&own, "").expect("the helper's executable");

		let bin = root.path().join("bin");
		fs::create_dir_all(&bin).expect("the bin folder");
		let app_link = bin.join("example");
		symlink(&exe, &app_link).expect("symlink to the app");
		let helper_link = bin.join("example-tray");
		symlink(&own, &helper_link).expect("symlink to the helper");

		let tray = app(Some("Tray"));
		let canonical_exe = fs::canonicalize(&exe).expect("canonical app");
		let canonical_own = fs::canonicalize(&own).expect("canonical helper");
		assert_eq!(helper_program(&tray, &app_link), canonical_own);
		assert_eq!(app_program(&tray, &helper_link), canonical_exe);

		// A symlink to an executable outside any bundle stays untouched.
		let bare = root.path().join("bare");
		fs::write(&bare, "").expect("bare executable");
		let bare_link = bin.join("bare-link");
		symlink(&bare, &bare_link).expect("symlink to bare");
		assert_eq!(helper_program(&tray, &bare_link), bare_link);
		assert_eq!(app_program(&tray, &bare_link), bare_link);
	}
}
