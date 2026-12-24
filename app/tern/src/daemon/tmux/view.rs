//! What the daemon knows of a watched tmux session, from the queries its
//! control client runs ([`Session`]), and what a tmux client showing it
//! looks like to a window ([`view`]).

use std::collections::BTreeMap;

use crate::daemon::wire::{TmuxOverlay, TmuxView, TmuxWindow};

/// What sets the fields of a query's answer apart. tmux writes control
/// characters, a tab too, as `_` to a client whose locale is not UTF-8; no
/// field but a name or a path has a comma, and those come last.
pub(in crate::daemon) const SEP: char = ',';

/// What `list-clients -F` says of each client for [`super::ask`]: its
/// process, session and the directory of the pane it shows.
pub(super) const CLIENT_DIRS: &str = "#{client_pid},#{session_id},#{pane_current_path}";

/// Every client of the server: pid, session, size (the control client's
/// own height is empty).
pub(in crate::daemon) const CLIENTS: &str =
	"list-clients -F '#{client_pid},#{session_id},#{client_width},#{client_height}'";

/// Session `$session`'s name and status line options.
pub(in crate::daemon) fn session_query(session: u32) -> String {
	format!(
		"display -p -t '${session}' \
		 '#{{session_id}},#{{status}},#{{status-position}},#{{session_name}}'"
	)
}

/// What [`Session::set_windows`] reads of each window.
const WINDOW_FIELDS: &str = "'#{window_id},#{window_index},#{window_active},#{window_flags},#\
                             {window_width},#{window_height},#{window_zoomed_flag},#{window_name}'";

/// What [`Session::set_panes`] reads of each pane.
const PANE_FIELDS: &str = "'#{window_id},#{pane_id},#{pane_left},#{pane_top},#{pane_width},#\
                           {pane_height},#{pane_active},#{pane_in_mode}'";

/// Session `$session`'s windows.
pub(in crate::daemon) fn windows_query(session: u32) -> String {
	format!("list-windows -t '${session}' -F {WINDOW_FIELDS}")
}

/// Every pane of session `$session`'s windows.
pub(in crate::daemon) fn panes_query(session: u32) -> String {
	format!("list-panes -s -t '${session}' -F {PANE_FIELDS}")
}

/// The windows of the session a control client shows.
pub(in crate::daemon) fn own_windows_query() -> String {
	format!("list-windows -F {WINDOW_FIELDS}")
}

/// Every pane of the session a control client shows.
pub(in crate::daemon) fn own_panes_query() -> String {
	format!("list-panes -s -F {PANE_FIELDS}")
}

/// Where the cursor of pane `%pane` is.
pub(in crate::daemon) fn cursor_query(pane: u32) -> String {
	format!("display -p -t %{pane} '#{{cursor_x}},#{{cursor_y}}'")
}

/// The number of a tmux id with `sigil` (`$0`, `@1`, `%3`).
pub(in crate::daemon) fn id(text: &str, sigil: char) -> Option<u32> {
	text.strip_prefix(sigil)?.parse().ok()
}

/// A tmux client of the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::daemon) struct Client {
	/// Its process id.
	pub pid:     u32,
	/// The session it shows.
	pub session: u32,
	/// Its width in cells.
	pub cols:    u16,
	/// Its height in cells, the status line included.
	pub rows:    u16,
}

/// A window of the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::daemon) struct Window {
	/// Its `@` number.
	pub id:     u32,
	/// Its index.
	pub index:  u32,
	/// Its name.
	pub name:   String,
	/// The session's current window.
	pub active: bool,
	/// `window_flags`.
	pub flags:  String,
	/// Its width in cells.
	pub width:  u16,
	/// Its height in cells.
	pub height: u16,
	/// One pane is zoomed to the whole window.
	pub zoomed: bool,
}

/// A pane of the session's windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::daemon) struct Pane {
	/// Its window's `@` number.
	pub window:  u32,
	/// Its `%` number.
	pub id:      u32,
	/// Its first column in the window.
	pub left:    u16,
	/// Its first row in the window.
	pub top:     u16,
	/// Its width in cells.
	pub width:   u16,
	/// Its height in cells.
	pub height:  u16,
	/// Its window's active pane.
	pub active:  bool,
	/// In a mode (copy mode, a chooser): tmux draws over its program.
	pub in_mode: bool,
}

/// What the daemon knows of a session, as its last queries answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::daemon) struct Session {
	/// Its name.
	pub name:        String,
	/// Rows its status line takes.
	pub status_rows: u16,
	/// The status line is at the top.
	pub status_top:  bool,
	/// Its windows, in index order.
	pub windows:     Vec<Window>,
	/// Its windows' panes.
	pub panes:       Vec<Pane>,
	/// Every client of the server.
	pub clients:     Vec<Client>,
}

impl Session {
	/// Takes the session query's answer
	/// (`$id,status,position,name`).
	pub(in crate::daemon) fn set_session(&mut self, lines: &[String]) {
		let Some(line) = lines.first() else {
			return;
		};
		let fields: Vec<&str> = line.splitn(4, SEP).collect();
		let [_, status, position, name] = fields[..] else {
			return;
		};
		name.clone_into(&mut self.name);
		self.status_rows = match status {
			"off" => 0,
			"2" => 2,
			"3" => 3,
			"4" => 4,
			"5" => 5,
			_ => 1,
		};
		self.status_top = position == "top";
	}

	/// Takes the windows query's answer.
	pub(in crate::daemon) fn set_windows(&mut self, lines: &[String]) {
		let mut windows: Vec<Window> = lines
			.iter()
			.filter_map(|line| {
				let fields: Vec<&str> = line.splitn(8, SEP).collect();
				let [id, index, active, flags, width, height, zoomed, name] = fields[..] else {
					return None;
				};
				Some(Window {
					id:     self::id(id, '@')?,
					index:  index.parse().ok()?,
					name:   name.to_owned(),
					active: active == "1",
					flags:  flags.to_owned(),
					width:  width.parse().ok()?,
					height: height.parse().ok()?,
					zoomed: zoomed == "1",
				})
			})
			.collect();
		windows.sort_by_key(|w| w.index);
		self.windows = windows;
	}

	/// Takes the panes query's answer.
	pub(in crate::daemon) fn set_panes(&mut self, lines: &[String]) {
		self.panes = lines
			.iter()
			.filter_map(|line| {
				let fields: Vec<&str> = line.split(SEP).collect();
				let [window, pane, left, top, width, height, active, mode] = fields[..] else {
					return None;
				};
				Some(Pane {
					window:  id(window, '@')?,
					id:      id(pane, '%')?,
					left:    left.parse().ok()?,
					top:     top.parse().ok()?,
					width:   width.parse().ok()?,
					height:  height.parse().ok()?,
					active:  active == "1",
					in_mode: mode == "1",
				})
			})
			.collect();
	}

	/// Takes the clients query's answer; the control client (no height)
	/// left out.
	pub(in crate::daemon) fn set_clients(&mut self, lines: &[String]) {
		self.clients = lines
			.iter()
			.filter_map(|line| {
				let fields: Vec<&str> = line.split(SEP).collect();
				let [pid, session, cols, rows] = fields[..] else {
					return None;
				};
				Some(Client {
					pid:     pid.parse().ok()?,
					session: id(session, '$')?,
					cols:    cols.parse().ok()?,
					rows:    rows.parse().ok()?,
				})
			})
			.collect();
	}

	/// Its pane `%pane`.
	pub(in crate::daemon) fn pane(&self, pane: u32) -> Option<&Pane> {
		self.panes.iter().find(|p| p.id == pane)
	}
}

/// What `client` shows of `session` to a window.
///
/// The session's windows, the client's size and status line, every
/// mirrored pane (`shadows`: tmux pane to daemon pane) and where those of
/// the current window that tmux draws whole sit in the client. None does
/// while the window does not fit the client (a smaller client sizes it;
/// tmux shows part of it).
pub(in crate::daemon) fn view(
	session: &Session,
	client: &Client,
	shadows: &BTreeMap<u32, u64>,
) -> TmuxView {
	let mut mirrors: Vec<u64> = shadows.values().copied().collect();
	mirrors.sort_unstable();
	let windows = session
		.windows
		.iter()
		.map(|w| TmuxWindow {
			id:     w.id,
			index:  w.index,
			name:   w.name.clone(),
			active: w.active,
			flags:  w.flags.clone(),
		})
		.collect();
	let mut overlays = Vec::new();
	let room = client.rows.saturating_sub(session.status_rows);
	if let Some(current) = session.windows.iter().find(|w| w.active)
		&& current.width <= client.cols
		&& current.height <= room
	{
		let offset = if session.status_top {
			session.status_rows
		} else {
			0
		};
		for pane in &session.panes {
			if pane.window != current.id || pane.in_mode || (current.zoomed && !pane.active) {
				continue;
			}
			let Some(&mirror) = shadows.get(&pane.id) else {
				continue;
			};
			overlays.push(TmuxOverlay {
				pane:   mirror,
				col:    pane.left,
				row:    pane.top.saturating_add(offset),
				cols:   pane.width,
				rows:   pane.height,
				active: pane.active,
			});
		}
	}
	TmuxView {
		session: session.name.clone(),
		windows,
		cols: client.cols,
		rows: client.rows,
		status_rows: session.status_rows,
		status_top: session.status_top,
		overlays,
		mirrors,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn lines(text: &str) -> Vec<String> {
		text.lines().map(str::to_owned).collect()
	}

	/// Session `work` with window @1 (index 0, two panes side by side) and
	/// the current window @2 (index 1): pane %3 left, %4 right (active).
	fn session(status: &str, position: &str, zoomed: bool) -> Session {
		let mut s = Session::default();
		s.set_session(&lines(&format!("$0,{status},{position},work")));
		let z = u8::from(zoomed);
		s.set_windows(&lines(&format!(
			"@2,1,1,*{},80,23,{z},logs, all\n@1,0,0,-,80,23,0,sh",
			if zoomed { "Z" } else { "" }
		)));
		s.set_panes(&lines("@1,%1,0,0,80,23,1,0\n@2,%3,0,0,40,23,0,0\n@2,%4,41,0,39,23,1,0"));
		s.set_clients(&lines("17,$0,80,24\n99,$0,80,\n18,$1,100,30"));
		s
	}

	fn shadows(pairs: &[(u32, u64)]) -> BTreeMap<u32, u64> {
		pairs.iter().copied().collect()
	}

	#[test]
	fn the_queries_read_into_the_session() {
		let s = session("2", "top", false);
		assert_eq!((s.name.as_str(), s.status_rows, s.status_top), ("work", 2, true));
		assert_eq!(s.windows.iter().map(|w| w.id).collect::<Vec<_>>(), vec![1, 2], "index order");
		assert_eq!(s.windows[1].name, "logs, all", "a name keeps its commas");
		assert_eq!(s.clients.len(), 2, "the control client has no height");
		assert_eq!(s.clients[1], Client { pid: 18, session: 1, cols: 100, rows: 30 });
		assert_eq!(s.pane(4).map(|p| (p.left, p.active)), Some((41, true)));
		let mut t = Session::default();
		t.set_session(&lines("$0,off,bottom,x"));
		assert_eq!((t.status_rows, t.status_top), (0, false));
	}

	#[test]
	fn no_query_asks_for_what_a_client_without_utf8_gets_rewritten() {
		let queries = [
			CLIENTS.to_owned(),
			CLIENT_DIRS.to_owned(),
			session_query(1),
			windows_query(1),
			panes_query(1),
			own_windows_query(),
			own_panes_query(),
			cursor_query(1),
		];
		for query in queries {
			assert!(!query.contains(char::is_control), "{query:?}");
		}
	}

	#[test]
	fn overlays_sit_where_the_current_windows_mirrored_panes_are() {
		let client = Client { pid: 17, session: 0, cols: 80, rows: 24 };
		let map = shadows(&[(4, 900), (1, 901)]);
		let bottom = view(&session("on", "bottom", false), &client, &map);
		assert_eq!(bottom.session, "work");
		assert_eq!(bottom.mirrors, vec![900, 901], "every mirror, the hidden window's too");
		assert_eq!(bottom.windows.iter().map(|w| w.index).collect::<Vec<_>>(), vec![0, 1]);
		assert_eq!(bottom.overlays, vec![TmuxOverlay {
			pane:   900,
			col:    41,
			row:    0,
			cols:   39,
			rows:   23,
			active: true,
		}]);
		let top = view(&session("on", "top", false), &client, &map);
		assert_eq!(top.overlays[0].row, 1, "below a status line on top");
	}

	#[test]
	fn hidden_panes_get_no_overlay() {
		let client = Client { pid: 17, session: 0, cols: 80, rows: 24 };
		let map = shadows(&[(3, 900), (4, 901)]);
		let zoomed = view(&session("on", "bottom", true), &client, &map);
		assert_eq!(zoomed.overlays.iter().map(|o| o.pane).collect::<Vec<_>>(), vec![901]);
		let mut moded = session("on", "bottom", false);
		moded.panes[1].in_mode = true;
		let shown = view(&moded, &client, &map);
		assert_eq!(shown.overlays.iter().map(|o| o.pane).collect::<Vec<_>>(), vec![901]);
		let narrow = Client { cols: 79, ..client };
		assert!(
			view(&session("on", "bottom", false), &narrow, &map)
				.overlays
				.is_empty()
		);
		let short = Client { rows: 23, ..client };
		assert!(
			view(&session("on", "bottom", false), &short, &map)
				.overlays
				.is_empty(),
			"the window does not fit above the status line"
		);
		assert_eq!(
			view(&session("off", "bottom", false), &short, &map)
				.overlays
				.len(),
			2,
			"without a status line it does"
		);
	}
}
