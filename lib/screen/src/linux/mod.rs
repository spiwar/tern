//! Linux hosting: the graphical session's own protocol, Wayland (the desktop
//! portal over `PipeWire`, [`wayland`]) before X11 ([`x11`]), since an X11
//! display in a Wayland session is Xwayland, which sees only X clients.
//!
//! Which session that is comes from a [`SessionEnv`]: the one a viewer on
//! this machine named, else this process's own environment. A host started
//! before the compositor or outside it keeps an environment without the
//! session's variables for as long as it runs, so its own is only the
//! fallback.

mod wayland;
mod x11;

use std::{borrow::Cow, path::PathBuf};

pub use self::wayland::hold_restores;
use crate::{
	Display, Failure, FailureKind,
	proto::SessionEnv,
	source::{Sink, Source},
};

/// What the displays of `session` are (`None`: of this process's session).
pub fn displays(session: Option<&SessionEnv>) -> Result<Vec<Display>, Failure> {
	let session = hosted(session);
	if wayland::detect(&session) {
		wayland::displays(&session)
	} else if x11::detect(&session) {
		x11::displays(&session)
	} else {
		Err(no_session())
	}
}

/// Starts sharing `display` of `session` (`None`: of this process's
/// session) into `sink`.
pub fn open(
	display: &Display,
	session: Option<&SessionEnv>,
	sink: Sink,
) -> Result<Box<dyn Source>, Failure> {
	let session = hosted(session);
	if wayland::detect(&session) {
		wayland::open(display, &session, sink)
	} else if x11::detect(&session) {
		x11::open(display, &session, sink)
	} else {
		Err(no_session())
	}
}

/// The session to share: the one the viewer named, else the one this
/// process is in.
fn hosted(session: Option<&SessionEnv>) -> Cow<'_, SessionEnv> {
	let session = session.map_or_else(|| Cow::Owned(SessionEnv::current()), Cow::Borrowed);
	tracing::debug!(
		desktop = session.get("XDG_CURRENT_DESKTOP"),
		hyprland = session.get("HYPRLAND_INSTANCE_SIGNATURE").is_some(),
		"screen session environment"
	);
	session
}

/// The runtime directory of `session`'s user, where its compositor and
/// session bus listen: its `XDG_RUNTIME_DIR`, else `/run/user/<uid>`, where
/// `systemd-logind` makes it.
fn runtime_dir(session: &SessionEnv) -> PathBuf {
	session
		.get("XDG_RUNTIME_DIR")
		.map(PathBuf::from)
		.filter(|dir| dir.is_absolute())
		.unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", stencil_os::user::uid())))
}

/// Neither protocol reaches a graphical session.
fn no_session() -> Failure {
	Failure::new(FailureKind::Unsupported, stencil_i18n::tr!("linux.no_desktop"))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_named_session_is_shared_instead_of_this_processs_own() {
		let named: SessionEnv =
			[("WAYLAND_DISPLAY", "wayland-7"), ("XDG_RUNTIME_DIR", "/run/user/7")]
				.into_iter()
				.collect();
		assert_eq!(*hosted(Some(&named)), named);
		assert_eq!(runtime_dir(&named), PathBuf::from("/run/user/7"));
		// No viewer named one: this process's environment decides, as before.
		assert_eq!(*hosted(None), SessionEnv::current());
		// A session without the variable keeps the user's default directory.
		let bare = SessionEnv::default();
		assert_eq!(
			runtime_dir(&bare),
			PathBuf::from(format!("/run/user/{}", stencil_os::user::uid()))
		);
	}
}
