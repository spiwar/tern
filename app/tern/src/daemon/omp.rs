//! omp sessions' payloads ([`super::wire::Request::Omp`],
//! [`super::wire::Reply::Omp`]): JSON, as git sessions' are.
//!
//! A window that cannot run omp itself (a browser tab, iOS) or wants its
//! host's (a remote host's git AI help) holds a session with that host's
//! daemon: it posts inference requests to the daemon's shared
//! `omp auth-gateway stdio` ([`OmpRequest::Post`]), any number in flight,
//! each answered under its ticket ([`OmpReply::Posted`]) in whatever order
//! they finish. From [`super::wire::CARLY_LEVEL`] the daemon also hosts the
//! window's Carly ([`OmpRequest::Agent`], [`OmpReply::Agent`]): one per user
//! and window key, parked when her holder goes. From
//! [`super::wire::OMP_USAGE_LEVEL`] it runs `omp usage --json` for a
//! window's usage widgets ([`OmpRequest::Usage`]). Built on every target:
//! the window side runs everywhere.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a window asks an omp session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OmpRequest {
	/// POST `body` to `path` (`/v1/chat/completions`) of the host's shared
	/// `omp auth-gateway stdio`, answered by [`OmpReply::Posted`] under
	/// `ticket`.
	Post {
		/// What the answer names (the window picks it).
		ticket:     u64,
		/// The gateway path.
		path:       String,
		/// The request body.
		body:       Value,
		/// How long omp may take to answer, in milliseconds.
		timeout_ms: u64,
	},
	/// Run `omp usage --json` on the host, answered by [`OmpReply::Posted`]
	/// under `ticket` with what it prints (level
	/// [`super::wire::OMP_USAGE_LEVEL`]).
	Usage {
		/// What the answer names (the window picks it).
		ticket: u64,
		/// Drop omp's cached reports first (`omp usage invalidate`).
		fresh:  bool,
	},
	/// Drop `ticket`'s answer (best effort: omp still finishes it).
	Cancel {
		/// The post.
		ticket: u64,
	},
	/// A message for this window's hosted Carly (level
	/// [`super::wire::CARLY_LEVEL`]).
	Agent(tern_carly::remote::Request),
	/// End the session: answers in flight are dropped and a held Carly
	/// parks.
	Close,
}

/// What an omp session reports.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum OmpReply {
	/// The answer to [`OmpRequest::Post`] `ticket`: the response body, or
	/// why there is none.
	Posted {
		/// The post.
		ticket: u64,
		/// The response body, or why not.
		result: Result<Value, OmpFailure>,
	},
	/// What the window's hosted Carly reports.
	Agent(tern_carly::remote::Reply),
}

/// Why a post has no answer (`stencil_git::omp::OmpError` on the host, plus
/// the link's own).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum OmpFailure {
	/// No omp on the host.
	#[error("{}", stencil_i18n::tr!("daemon.omp.omp_found_ai_help_runs_through"))]
	Missing,
	/// The host cannot run it.
	#[error("{}", stencil_i18n::tr!(
		"daemon.omp.run_omp",
		value_1 = stencil_i18n::Arg::display(&_0),
	))]
	Start(String),
	/// It ended before answering (why, from its stderr).
	#[error("{0}")]
	Exited(String),
	/// It failed without saying why ([`super::wire::OMP_FAILURE_LEVEL`]).
	#[error("{}", stencil_i18n::tr!(
		"cli.usage.omp_failed",
		status = stencil_i18n::Arg::display(&status),
	))]
	Failed {
		/// How it exited.
		status: String,
	},
	/// Its usage report does not read ([`super::wire::OMP_FAILURE_LEVEL`]).
	#[error("{}", stencil_i18n::tr!("cli.usage.omp_s_usage_report_didn_t_read"))]
	Unread,
	/// No answer within the post's deadline.
	#[error("{}", stencil_i18n::tr!(
		"daemon.omp.omp_did_answer_within_s",
		value_1 = stencil_i18n::Arg::display(&(ms / 1000)),
	))]
	Timeout {
		/// The deadline, in milliseconds.
		ms: u64,
	},
	/// omp answered with an error status (the provider's or gateway's).
	#[error("{}", stencil_i18n::tr!(
		"daemon.omp.omp",
		message = stencil_i18n::Arg::display(&message),
	))]
	Status {
		/// HTTP-style status.
		status:  u16,
		/// What went wrong.
		message: String,
	},
	/// The link to the host dropped with the post in flight (window-side).
	#[error("{}", stencil_i18n::tr!("daemon.omp.connection_host_dropped_before_omp_answered"))]
	Lost,
	/// Over a per-client cap, or a host that cannot run omp.
	#[error("{0}")]
	Refused(String),
}

#[cfg(desktop)]
impl OmpFailure {
	/// The failure as a window of protocol level `version` reads it: one too
	/// old for its kind gets it in words.
	pub fn for_level(self, version: u32) -> Self {
		match self {
			Self::Failed { .. } | Self::Unread if version < super::wire::OMP_FAILURE_LEVEL => {
				Self::Exited(self.to_string())
			},
			_ => self,
		}
	}
}

#[cfg(desktop)]
impl From<stencil_git::omp::OmpError> for OmpFailure {
	fn from(error: stencil_git::omp::OmpError) -> Self {
		use stencil_git::omp::OmpError;
		match error {
			OmpError::Missing => Self::Missing,
			OmpError::Start(error) => Self::Start(error.to_string()),
			OmpError::Exited(why) => Self::Exited(why),
			OmpError::Timeout(after) => {
				Self::Timeout { ms: u64::try_from(after.as_millis()).unwrap_or(u64::MAX) }
			},
			OmpError::Status { status, message } => Self::Status { status, message },
		}
	}
}
