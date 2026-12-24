//! The needs-attention inbox: what panes did while nobody was looking,
//! across every tab and session, newest first.
//!
//! [`Session`](crate::session::Session) records an [`Entry`] whenever a
//! pane out of sight rings the bell, finishes a long command, exits with a
//! failure, or its program says it waits on you, finished or failed (OSC
//! 7501; a program that does not report its status waits on you when it
//! sends a notification), and drops a pane's entries once the pane is seen
//! or closed.
//! Repeats coalesce: a pane has at most one entry per kind, moved to the
//! top with a count, so a chatty program never floods the list. Order comes
//! from a sequence number, never the clock, so headless runs are
//! deterministic; the wall time is kept only to show "2m" beside live
//! entries.
//!
//! It also counts the bells each tab rang out of sight while the window
//! lives: a tab past [`CHATTY`] is chatty, and the Notification Center
//! asks whether to keep hearing it or mute it ([`Inbox::chatty`]).

use std::time::Duration;

use stencil_term::status::State;
use tern_surface::text::is_icon;
use web_time::Instant;

use crate::session::{Alert, Session, Tab, duration};

/// Bells a tab rings out of sight before the Notification Center asks
/// whether to mute it ([`Inbox::chatty`]).
pub const CHATTY: u32 = 10;

/// Whether `alert` says work completed: a program finished, a command
/// succeeded.
///
/// On the desktop only these get a passing banner, and the Notification
/// Center keeps them in its history with the bells.
pub const fn completes(alert: Alert) -> bool {
	matches!(alert, Alert::Finished | Alert::Done(0))
}

/// Whether `alert` says a command failed: a long one finished with a
/// failing status, or the pane's program exited with one.
///
/// Nothing waits on you there, so on the desktop these get a banner that
/// stays until it is clicked, swiped or its pane seen, not a needs-you card;
/// the Notification Center keeps them in its history.
pub const fn command_failed(alert: Alert) -> bool {
	match alert {
		Alert::Exited(_) => true,
		Alert::Done(status) => status != 0,
		Alert::Bell | Alert::Waiting | Alert::Finished | Alert::Failed => false,
	}
}

/// Whether `alert` needs you: a program waiting on you or one saying it
/// failed (an agent's turn).
///
/// On the desktop these become needs-you cards that stay until resolved
/// instead of banners.
pub const fn needs_you(alert: Alert) -> bool {
	matches!(alert, Alert::Waiting | Alert::Failed)
}

/// The detail of a finished command: `cargo test · exit 1 · 12.3s` (the
/// line and duration when known).
pub fn done_detail(line: &str, status: i32, took: Option<Duration>) -> String {
	let mut detail = if line.is_empty() {
		stencil_i18n::tr!("cli.inbox.exit", status = stencil_i18n::Arg::display(&status))
	} else {
		stencil_i18n::tr!(
			"cli.inbox.exit_2",
			line = stencil_i18n::Arg::display(&line),
			status = stencil_i18n::Arg::display(&status),
		)
	};
	if let Some(took) = took {
		detail.push_str(" · ");
		detail.push_str(&duration(took));
	}
	detail
}

/// A finished command's parts back from its [`done_detail`]: the command
/// line (empty when none was known), the exit status and how long it ran.
/// `None` for any other detail.
pub fn done_parts(detail: &str) -> Option<(&str, i32, Option<&str>)> {
	let (line, rest) = match detail.rsplit_once(" · exit ") {
		Some((line, rest)) => (line, rest),
		None => ("", detail.strip_prefix("exit ")?),
	};
	let (status, took) = match rest.split_once(" · ") {
		Some((status, took)) => (status, Some(took)),
		None => (rest, None),
	};
	Some((line, status.parse().ok()?, took))
}

/// The detail of a program that exited: `exit 130 · ~/src/app`.
pub fn exited_detail(status: i32, place: &str) -> String {
	stencil_i18n::tr!(
		"cli.inbox.exit_3",
		status = stencil_i18n::Arg::display(&status),
		place = stencil_i18n::Arg::display(&place),
	)
}

/// What an alert is, in words (tooltips and details that would only
/// repeat the label).
pub fn phrase(alert: Alert) -> String {
	match alert {
		Alert::Bell => stencil_i18n::tr!("cli.inbox.rang_the_bell").into_owned(),
		Alert::Done(0) => stencil_i18n::tr!("cli.inbox.finished").into_owned(),
		Alert::Done(status) => {
			stencil_i18n::tr!("cli.inbox.failed_with", status = stencil_i18n::Arg::display(&status),)
		},
		Alert::Exited(status) => {
			stencil_i18n::tr!("cli.inbox.exited_with", status = stencil_i18n::Arg::display(&status),)
		},
		Alert::Waiting => stencil_i18n::tr!("cli.inbox.waiting_for_you").into_owned(),
		Alert::Finished => stencil_i18n::tr!("cli.inbox.finished").into_owned(),
		Alert::Failed => stencil_i18n::tr!("cli.inbox.failed").into_owned(),
	}
}

/// The line beside the label of a pane something happened in.
///
/// `alert` happened in the pane labelled `label`, with detail `detail`. The
/// line is the detail, else what happened in words (a detail that is empty
/// or would only repeat the label, as a program that said it finished
/// without a message and a bell record the pane's label). With it comes
/// whether it is a machine string (a command, a title), laid out in parts,
/// rather than prose (a phrase, a program's message).
pub fn line(alert: Alert, label: &str, detail: &str) -> (String, bool) {
	if detail.is_empty() || detail == label {
		(phrase(alert), false)
	} else {
		let said = matches!(alert, Alert::Waiting | Alert::Finished | Alert::Failed);
		(detail.to_owned(), !said)
	}
}

/// What a notification titled `label` says of `alert` with detail `detail`.
///
/// That is what happened in words, then its [`line`] when that says more.
/// A window's system notification and the session daemon's push to a phone
/// both say it, so the same event reads the same on both.
pub fn notice_body(alert: Alert, label: &str, detail: &str) -> String {
	let said = phrase(alert);
	match line(alert, label, detail) {
		(line, _) if line != said && !line.chars().all(|c| is_icon(c) || c == ' ') => {
			without_icons(format!("{said}: {line}"))
		},
		_ => said,
	}
}

/// `text` as a notification shows it: without Nerd Fonts icons, which the
/// system's font draws as boxes, and the space each leaves over. Emoji stay,
/// and so does text that is nothing but icons.
pub fn without_icons(mut text: String) -> String {
	if text.chars().all(|c| is_icon(c) || c == ' ') {
		return text;
	}
	let (mut after_icon, mut after_space) = (false, true);
	text.retain(|c| {
		let left_over = after_icon && after_space && c == ' ';
		after_icon = is_icon(c);
		let keep = !after_icon && !left_over;
		if keep {
			after_space = c.is_whitespace();
		}
		keep
	});
	text
}

/// What kind of thing happened, without its payload (entries coalesce per
/// pane and kind).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
	/// A bell.
	Bell,
	/// A long command finished.
	Done,
	/// The program exited with a failure.
	Exited,
	/// A program sent a notification.
	Waiting,
	/// A program reports being blocked.
	StatusWait,
	/// A program finished a piece of work.
	Finished,
	/// A program failed.
	Failed,
}

impl Kind {
	/// The kind of `alert`.
	pub const fn of(alert: Alert) -> Self {
		match alert {
			Alert::Bell => Self::Bell,
			Alert::Done(_) => Self::Done,
			Alert::Exited(_) => Self::Exited,
			Alert::Waiting => Self::Waiting,
			Alert::Finished => Self::Finished,
			Alert::Failed => Self::Failed,
		}
	}
}

/// One thing a pane did out of sight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
	/// Order of arrival (higher is newer; unique).
	pub seq:    u64,
	/// The `seq` it first arrived with, which its repeats keep.
	pub first:  u64,
	/// The pane it happened in.
	pub pane:   u64,
	/// What happened.
	pub alert:  Alert,
	/// What it coalesces with in this pane.
	kind:       Kind,
	/// One line about it: the command with its status and duration, the
	/// program's title or its message.
	pub detail: String,
	/// How many times it happened since the pane was last seen.
	pub count:  u32,
	/// When it last happened; `None` in headless sessions (no clocks).
	pub at:     Option<Instant>,
}

impl Entry {
	/// What this entry coalesces with in the same pane.
	pub(crate) const fn kind(&self) -> Kind {
		self.kind
	}
}

/// The log, newest first.
#[derive(Debug, Default)]
pub struct Inbox {
	/// Entries, newest first.
	entries: Vec<Entry>,
	/// The next sequence number.
	next:    u64,
	/// Entries note the wall time (never in headless sessions).
	clock:   bool,
	/// Tabs whose alerts are muted ([`Session::mute_tab`]): nothing they do
	/// is recorded.
	muted:   Vec<u64>,
	/// Bells each tab rang out of sight since the window opened.
	bells:   Vec<(u64, u32)>,
	/// Tabs whose chatty prompt was answered Keep: never asked again.
	kept:    Vec<u64>,
}

impl Inbox {
	/// An empty inbox; `clock`: note when entries arrive.
	pub const fn new(clock: bool) -> Self {
		Self {
			entries: Vec::new(),
			next: 0,
			clock,
			muted: Vec::new(),
			bells: Vec::new(),
			kept: Vec::new(),
		}
	}

	/// Every entry, newest first.
	pub fn entries(&self) -> &[Entry] {
		&self.entries
	}

	/// How many entries wait.
	pub const fn len(&self) -> usize {
		self.entries.len()
	}

	/// Whether nothing waits.
	pub const fn is_empty(&self) -> bool {
		self.entries.is_empty()
	}

	/// The number the next entry gets: every entry so far is numbered below
	/// it.
	pub const fn next(&self) -> u64 {
		self.next
	}

	/// Records `alert` in pane `pane`: a repeat of the same kind there
	/// replaces its entry (counting it) and moves it to the top.
	fn push(&mut self, pane: u64, alert: Alert, kind: Kind, detail: String) {
		let at = self.clock.then(Instant::now);
		let seq = self.next;
		self.next += 1;
		let (first, count) = self
			.entries
			.iter()
			.position(|e| e.pane == pane && e.kind == kind)
			.map_or((seq, 1), |i| {
				let e = self.entries.remove(i);
				(e.first, e.count.saturating_add(1))
			});
		self
			.entries
			.insert(0, Entry { seq, first, pane, alert, kind, detail, count, at });
	}

	/// Refreshes a program status message without counting it as another
	/// alert or notifying the user again.
	pub(crate) fn refresh_status(&mut self, pane: u64, alert: Alert, detail: String) {
		let kind = if alert == Alert::Waiting {
			Kind::StatusWait
		} else {
			Kind::of(alert)
		};
		if let Some(entry) = self
			.entries
			.iter_mut()
			.find(|e| e.pane == pane && e.kind == kind)
		{
			entry.detail = detail;
		}
	}

	/// Drops pane `pane`'s entries; true when there were any.
	pub fn clear_pane(&mut self, pane: u64) -> bool {
		let before = self.entries.len();
		self.entries.retain(|e| e.pane != pane);
		self.entries.len() != before
	}

	/// Drops the entry numbered `seq`; true when it was there.
	pub fn dismiss(&mut self, seq: u64) -> bool {
		let before = self.entries.len();
		self.entries.retain(|e| e.seq != seq);
		self.entries.len() != before
	}

	/// Drops every entry.
	pub fn clear(&mut self) {
		self.entries.clear();
	}

	/// Takes out the entries numbered in `seqs`, newest first.
	pub fn take(&mut self, seqs: &[u64]) -> Vec<Entry> {
		let (taken, kept) = std::mem::take(&mut self.entries)
			.into_iter()
			.partition(|e| seqs.contains(&e.seq));
		self.entries = kept;
		taken
	}

	/// Puts entries taken out ([`Self::take`]) back in their places, unless
	/// their pane has a newer entry of the same kind by now (it took their
	/// place, as a repeat does).
	pub fn restore(&mut self, entries: Vec<Entry>) {
		for e in entries {
			let taken = self
				.entries
				.iter()
				.any(|n| n.pane == e.pane && n.kind == e.kind);
			if taken || self.entries.iter().any(|n| n.seq == e.seq) {
				continue;
			}
			let at = self.entries.partition_point(|n| n.seq > e.seq);
			self.entries.insert(at, e);
		}
	}

	/// Whether tab `tab`'s alerts are muted.
	pub fn muted(&self, tab: u64) -> bool {
		self.muted.contains(&tab)
	}

	/// Counts a bell tab `tab` rang out of sight.
	fn ring(&mut self, tab: u64) {
		match self.bells.iter_mut().find(|(t, _)| *t == tab) {
			Some((_, n)) => *n = n.saturating_add(1),
			None => self.bells.push((tab, 1)),
		}
	}

	/// How many bells tab `tab` rang out of sight since the window opened.
	pub fn bells(&self, tab: u64) -> u32 {
		self
			.bells
			.iter()
			.find(|(t, _)| *t == tab)
			.map_or(0, |&(_, n)| n)
	}

	/// The tabs the Notification Center asks about, with their bell counts:
	/// at least [`CHATTY`] bells, neither kept nor muted, in the order they
	/// first rang.
	pub fn chatty(&self) -> impl Iterator<Item = (u64, u32)> + '_ {
		self
			.bells
			.iter()
			.copied()
			.filter(|&(tab, n)| n >= CHATTY && !self.kept.contains(&tab) && !self.muted(tab))
	}

	/// Keeps hearing tab `tab` however chatty it is: its prompt goes for as
	/// long as the window lives.
	pub fn keep(&mut self, tab: u64) {
		if !self.kept.contains(&tab) {
			self.kept.push(tab);
		}
	}

	/// Keeps only the entries whose pane `alive` accepts.
	pub fn retain_panes(&mut self, alive: impl Fn(u64) -> bool) {
		self.entries.retain(|e| alive(e.pane));
	}

	/// The newest entry's alert in pane `pane`.
	pub fn latest(&self, pane: u64) -> Option<Alert> {
		self
			.entries
			.iter()
			.find(|e| e.pane == pane)
			.map(|e| e.alert)
	}
}

impl Session {
	/// Records `alert` in pane `pane` (its inbox entry and the unseen mark
	/// its tab shows), with one line of `detail`. A parked pane that alert
	/// calls for attention moves to its deck's calling stack
	/// ([`crate::session::park`]).
	pub fn record(&mut self, pane: u64, alert: Alert, detail: String) {
		self.record_as(pane, alert, Kind::of(alert), Some(detail));
	}

	/// Records an out-of-sight program status wait separately from notices.
	pub(crate) fn record_status_wait(&mut self, pane: u64, detail: Option<String>) {
		self.record_as(pane, Alert::Waiting, Kind::StatusWait, detail);
	}

	/// Resolves only the pane's status wait and restores its newest remaining
	/// mark.
	pub(crate) fn resolve_status_wait(&mut self, pane: u64) {
		let Some(index) = self
			.inbox
			.entries
			.iter()
			.position(|e| e.pane == pane && e.kind == Kind::StatusWait)
		else {
			return;
		};
		self.inbox.entries.remove(index);
		self.remark(std::iter::once(pane));
	}

	fn record_as(&mut self, pane: u64, alert: Alert, kind: Kind, detail: Option<String>) {
		if self.pane_tab(pane).is_some_and(|t| self.inbox.muted(t.id)) {
			return;
		}
		let tab = self.pane_tab(pane).map(|t| t.id);
		let Some(p) = self.pane_mut(pane) else {
			return;
		};
		p.signals.alert = Some(alert);
		let detail = detail.unwrap_or_else(|| p.label());
		if let (Alert::Bell, Some(tab)) = (alert, tab) {
			self.inbox.ring(tab);
		}
		self.inbox.push(pane, alert, kind, detail);
		self.call_parked(pane, alert);
		self.version += 1;
	}

	/// Drops the inbox entry numbered `seq` (its pane keeps any other).
	pub fn dismiss_entry(&mut self, seq: u64) {
		let Some(pane) = self
			.inbox
			.entries()
			.iter()
			.find(|e| e.seq == seq)
			.map(|e| e.pane)
		else {
			return;
		};
		self.inbox.dismiss(seq);
		let latest = self.inbox.latest(pane);
		if let Some(p) = self.pane_mut(pane) {
			p.signals.alert = latest;
		}
		self.version += 1;
	}

	/// Takes the entries numbered in `seqs` out of the inbox, their panes'
	/// marks following what is left; they come back with
	/// [`Self::restore_entries`] (Undo).
	pub fn take_entries(&mut self, seqs: &[u64]) -> Vec<Entry> {
		let taken = self.inbox.take(seqs);
		self.remark(taken.iter().map(|e| e.pane));
		taken
	}

	/// Puts entries taken out back (Undo), except resolved status waits
	/// and entries whose pane is gone, and restores their panes' marks.
	pub fn restore_entries(&mut self, entries: Vec<Entry>) {
		let alive: Vec<Entry> = entries
			.into_iter()
			.filter(|e| {
				self
					.pane(e.pane)
					.is_some_and(|p| e.kind != Kind::StatusWait || p.state() == Some(State::Blocked))
			})
			.collect();
		#[expect(
			clippy::needless_collect,
			reason = "`alive` moves into the inbox before the panes are remarked"
		)]
		let panes: Vec<u64> = alive.iter().map(|e| e.pane).collect();
		self.inbox.restore(alive);
		self.remark(panes.into_iter());
	}

	/// Mutes tab `tab`'s alerts (`on`), taking its entries out (returned, for
	/// Undo), or lets them through again.
	pub fn mute_tab(&mut self, tab: u64, on: bool) -> Vec<Entry> {
		self.inbox.muted.retain(|&t| t != tab);
		if !on {
			self.version += 1;
			return Vec::new();
		}
		self.inbox.muted.push(tab);
		let seqs: Vec<u64> = self
			.inbox
			.entries()
			.iter()
			.filter(|e| self.pane_tab(e.pane).is_some_and(|t| t.id == tab))
			.map(|e| e.seq)
			.collect();
		self.take_entries(&seqs)
	}

	/// Marks `panes` with their newest entry left.
	fn remark(&mut self, panes: impl Iterator<Item = u64>) {
		for pane in panes {
			let latest = self.inbox.latest(pane);
			if let Some(p) = self.pane_mut(pane) {
				p.signals.alert = latest;
			}
		}
		self.version += 1;
	}

	/// Clears the inbox and every pane's unseen mark (Clear all).
	pub fn clear_inbox(&mut self) {
		self.inbox.clear();
		for pane in &mut self.panes {
			pane.signals.alert = None;
		}
		self.version += 1;
	}

	/// Clears pane `pane`'s alert (its inbox entries and its tab's unseen
	/// mark) where it stands, without moving the focus: the user dealt with
	/// it elsewhere (a plugin's card for it). True when it had either.
	pub fn clear_alert(&mut self, pane: u64) -> bool {
		let marked = self.pane(pane).is_some_and(|p| p.signals.alert.is_some());
		let listed = self.inbox.entries().iter().any(|e| e.pane == pane);
		if !(marked || listed) {
			return false;
		}
		self.mark_read(pane);
		self.version += 1;
		true
	}

	/// The tab holding pane `pane`.
	pub fn pane_tab(&self, pane: u64) -> Option<&Tab> {
		self.tabs.iter().find(|t| t.holds(pane))
	}
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use super::*;

	fn seqs(inbox: &Inbox) -> Vec<(u64, Alert, u32)> {
		inbox
			.entries()
			.iter()
			.map(|e| (e.pane, e.alert, e.count))
			.collect()
	}

	#[test]
	fn newest_first_and_repeats_coalesce_to_the_top() {
		let mut inbox = Inbox::default();
		inbox.push(1, Alert::Bell, Kind::Bell, String::from("vim"));
		inbox.push(2, Alert::Done(0), Kind::Done, String::from("make"));
		inbox.push(1, Alert::Done(1), Kind::Done, String::from("cargo test"));
		assert_eq!(seqs(&inbox), [
			(1, Alert::Done(1), 1),
			(2, Alert::Done(0), 1),
			(1, Alert::Bell, 1)
		]);
		// A second bell in pane 1 replaces the first and rises to the top.
		inbox.push(1, Alert::Bell, Kind::Bell, String::from("vim"));
		assert_eq!(seqs(&inbox), [
			(1, Alert::Bell, 2),
			(1, Alert::Done(1), 1),
			(2, Alert::Done(0), 1)
		]);
		// A later finish replaces the earlier one's status.
		inbox.push(2, Alert::Done(2), Kind::Done, String::from("make check"));
		assert_eq!(inbox.entries()[0].alert, Alert::Done(2));
		assert_eq!(inbox.entries()[0].count, 2);
		let order: Vec<u64> = inbox.entries().iter().map(|e| e.seq).collect();
		assert!(order.is_sorted_by(|a, b| a > b), "{order:?}");
		assert_eq!(inbox.latest(1), Some(Alert::Bell));
	}

	#[test]
	fn a_notification_leaves_out_nerd_fonts_icons_and_keeps_emoji() {
		let shown = |text: &str| without_icons(String::from(text));
		assert_eq!(shown("\u{f0e7} BUN: Fix CPU"), "BUN: Fix CPU");
		assert_eq!(shown("🗄️ Z3: Fix \u{e0a0}\u{f1b2e} main"), "🗄️ Z3: Fix main");
		assert_eq!(shown("Deploy?\n  \u{f0e7} src/\u{e7a8}main.rs"), "Deploy?\n  src/main.rs");
		assert_eq!(shown("git\u{e0a0} status"), "git status");
		assert_eq!(shown("\u{f0e7}"), "\u{f0e7}", "nothing else names it");
	}

	/// A session whose shells never start (no wake).
	fn session() -> Session {
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/tmp"), true)
	}

	#[test]
	fn entries_across_sessions_clear_when_their_pane_is_seen() {
		let mut s = session();
		let first = s.focus_id().expect("a pane");
		s.record(first, Alert::Bell, String::from("vim"));
		let space = s.new_space(Some(String::from("api")));
		let second = s.focus_id().expect("a pane");
		s.record(second, Alert::Waiting, String::from("Allow edit?"));
		assert_eq!(s.inbox.len(), 2);
		assert_eq!(s.pane_tab(second).map(|t| t.space), Some(space));
		// The first tab still shows its mark; jumping there keeps it until
		// the pane is seen (the view's dwell), which clears it.
		assert_eq!(s.tabs.first().and_then(|t| s.tab_alert(t)), Some(Alert::Bell));
		s.focus(first);
		assert_eq!(s.space, 1);
		assert_eq!(s.inbox.len(), 2, "a jump alone reads nothing");
		s.seen();
		assert_eq!(s.pane(first).and_then(|p| p.signals.alert), None);
		assert_eq!(s.inbox.entries().iter().map(|e| e.pane).collect::<Vec<_>>(), [second]);
		// Clear all drops the rest and every mark.
		s.clear_inbox();
		assert!(s.inbox.is_empty());
		assert_eq!(s.pane(second).and_then(|p| p.signals.alert), None);
	}

	#[test]
	fn clearing_one_panes_alert_keeps_the_focus_and_the_others() {
		let mut s = session();
		let away = s.focus_id().expect("a pane");
		s.new_tab();
		let here = s.focus_id().expect("a pane");
		s.record(away, Alert::Waiting, String::from("Allow edit?"));
		s.record(here, Alert::Bell, String::new());
		assert!(s.clear_alert(away));
		assert_eq!(s.focus_id(), Some(here), "the focus stays");
		assert_eq!(s.pane(away).and_then(|p| p.signals.alert), None);
		assert_eq!(s.tabs.first().and_then(|t| s.tab_alert(t)), None, "its tab's mark goes");
		assert_eq!(s.inbox.entries().iter().map(|e| e.pane).collect::<Vec<_>>(), [here]);
		assert!(!s.clear_alert(away), "nothing left to clear");
	}

	#[test]
	fn dismissing_keeps_the_panes_other_entries_and_closing_drops_them() {
		let mut s = session();
		let id = s.focus_id().expect("a pane");
		s.new_tab();
		s.record(id, Alert::Bell, String::new());
		s.record(id, Alert::Done(1), String::from("cargo test · exit 1"));
		let top = s.inbox.entries()[0].seq;
		s.dismiss_entry(top);
		assert_eq!(s.pane(id).and_then(|p| p.signals.alert), Some(Alert::Bell));
		s.close_pane(id);
		assert!(s.inbox.is_empty());
	}

	#[test]
	fn clearing_a_pane_dismissing_and_clearing_all() {
		let mut inbox = Inbox::default();
		inbox.push(1, Alert::Bell, Kind::Bell, String::new());
		inbox.push(2, Alert::Waiting, Kind::Waiting, String::new());
		inbox.push(1, Alert::Exited(130), Kind::Exited, String::new());
		assert!(inbox.clear_pane(1));
		assert!(!inbox.clear_pane(1));
		assert_eq!(seqs(&inbox), [(2, Alert::Waiting, 1)]);
		let seq = inbox.entries()[0].seq;
		assert!(inbox.dismiss(seq));
		assert!(inbox.is_empty());
		inbox.push(3, Alert::Bell, Kind::Bell, String::new());
		inbox.push(4, Alert::Bell, Kind::Bell, String::new());
		inbox.clear();
		assert_eq!(inbox.len(), 0);
	}

	#[test]
	fn a_finished_commands_detail_reads_back() {
		let took = Some(Duration::from_secs(84));
		let detail = done_detail("cargo test · exit 1", 101, took);
		assert_eq!(done_parts(&detail), Some(("cargo test · exit 1", 101, Some("1m 24s"))));
		assert_eq!(done_parts(&done_detail("", 0, None)), Some(("", 0, None)));
		assert_eq!(done_parts("Rang the bell"), None);
	}

	#[test]
	fn taken_entries_come_back_unless_a_repeat_took_their_place() {
		let mut inbox = Inbox::default();
		inbox.push(1, Alert::Bell, Kind::Bell, String::new());
		inbox.push(2, Alert::Waiting, Kind::Waiting, String::new());
		inbox.push(3, Alert::Done(1), Kind::Done, String::new());
		let all: Vec<u64> = inbox.entries().iter().map(|e| e.seq).collect();
		let taken = inbox.take(&all[..2]);
		assert_eq!(seqs(&inbox), [(1, Alert::Bell, 1)]);
		// Pane 3 failed again meanwhile: its newer entry stays, the old one
		// doesn't come back beside it.
		inbox.push(3, Alert::Done(2), Kind::Done, String::new());
		inbox.restore(taken);
		assert_eq!(seqs(&inbox), [
			(3, Alert::Done(2), 1),
			(2, Alert::Waiting, 1),
			(1, Alert::Bell, 1)
		]);
	}

	#[test]
	fn a_muted_tab_records_nothing_and_undo_brings_its_entries_back() {
		let mut s = session();
		let id = s.focus_id().expect("a pane");
		let tab = s.pane_tab(id).map(|t| t.id).expect("its tab");
		s.new_tab();
		s.record(id, Alert::Done(1), String::from("make · exit 1"));
		let taken = s.mute_tab(tab, true);
		assert_eq!(taken.len(), 1);
		assert!(s.inbox.is_empty());
		assert_eq!(s.pane(id).and_then(|p| p.signals.alert), None);
		s.record(id, Alert::Bell, String::new());
		assert!(s.inbox.is_empty(), "muted");
		s.mute_tab(tab, false);
		s.restore_entries(taken);
		assert_eq!(s.pane(id).and_then(|p| p.signals.alert), Some(Alert::Done(1)));
		s.record(id, Alert::Bell, String::new());
		assert_eq!(s.inbox.len(), 2);
	}

	#[test]
	fn a_tab_past_the_chatty_count_is_asked_about_until_kept_or_muted() {
		let mut s = session();
		let id = s.focus_id().expect("a pane");
		let tab = s.pane_tab(id).map(|t| t.id).expect("its tab");
		for _ in 1..CHATTY {
			s.record(id, Alert::Bell, String::new());
		}
		s.record(id, Alert::Done(0), String::from("make"));
		assert_eq!(s.inbox.chatty().count(), 0, "a finish is no bell");
		s.record(id, Alert::Bell, String::new());
		assert_eq!(s.inbox.chatty().collect::<Vec<_>>(), [(tab, CHATTY)]);
		s.inbox.keep(tab);
		assert_eq!(s.inbox.chatty().count(), 0, "kept");
		s.inbox.kept.clear();
		s.mute_tab(tab, true);
		s.record(id, Alert::Bell, String::new());
		assert_eq!(s.inbox.bells(tab), CHATTY, "a muted tab's bells go uncounted");
		assert_eq!(s.inbox.chatty().count(), 0, "muted");
	}

	#[test]
	fn waits_and_failed_turns_need_you_failed_commands_do_not() {
		for (alert, needs, completes, failed) in [
			(Alert::Waiting, true, false, false),
			(Alert::Failed, true, false, false),
			(Alert::Exited(130), false, false, true),
			(Alert::Done(1), false, false, true),
			(Alert::Done(0), false, true, false),
			(Alert::Finished, false, true, false),
			(Alert::Bell, false, false, false),
		] {
			assert_eq!(needs_you(alert), needs, "{alert:?}");
			assert_eq!(super::completes(alert), completes, "{alert:?}");
			assert_eq!(command_failed(alert), failed, "{alert:?}");
		}
	}
}
