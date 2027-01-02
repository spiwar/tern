//! ACP agents (Settings › Agents).
//!
//! Whether typing an agent CLI opens it as an ACP chat in Tern
//! (`auto_acp`), which built-in agents keep their own interface, the user's
//! own agents, the MCP servers Tern hands agents' sessions, which agent
//! events post a system notification while Tern is in the background and
//! whether they play a sound while it is in front, and whether an agent
//! waiting on you comes to the middle of the window.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use stencil_settings::settings;

/// The built-in agent ids a custom agent can't take: `stencil_acp`'s built-in
/// table, which the wasm and iOS builds lack.
const BUILT_IN: &[&str] = &["claude", "codex", "copilot", "agy", "vibe", "opencode", "pi"];

/// Agent settings for the host that runs the agents and the viewer that
/// presents their prompts and notifications.
#[settings]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSettings {
	/// Typing an agent CLI (`claude`, `codex`, …) in a Tern shell opens it
	/// as an ACP chat in Tern instead of the agent's own interface. `None`
	/// until the user answers: the first agent CLI typed in a pane asks once
	/// and the answer stands (a shell started before it still wraps the
	/// CLIs, `TERN_ACP`). `Some(false)` runs one untouched.
	#[side(host)]
	pub auto_acp:               Option<bool>,
	/// Built-in agent ids that keep their own interface when typed.
	#[side(host)]
	pub keep_tui:               Vec<String>,
	/// Your own ACP agents: an id, a name and the command that starts them.
	#[side(host)]
	pub custom:                 Vec<CustomAgent>,
	/// MCP servers Tern's chat hands agents' sessions: a name, a `command`
	/// with `args` and `env` (stdio) or a `url` with `headers` and
	/// `"transport": "http"` or `"sse"`; `agents` limits one to those agent
	/// ids, `"enabled": false` turns it off. `${VAR}` and `$VAR` in values
	/// read the environment, e.g. `{"name": "linear", "transport": "http",
	/// "url": "https://mcp.linear.app/mcp", "headers": {"Authorization":
	/// "Bearer ${LINEAR_TOKEN}"}}`.
	#[side(host)]
	pub mcp:                    Vec<McpServer>,
	/// Tern's chat also hands agents' sessions Tern's own MCP server
	/// (`tern mcp`), with which an agent asked to can draft a bug report or
	/// feature request to the Tern team; the user edits the draft and sends
	/// it. `None`, off, until the user says: the alert that asks about
	/// [`Self::auto_acp`] offers it.
	#[side(host)]
	pub feedback_mcp:           Option<bool>,
	/// Claude's chat shows its (summarized) thinking.
	#[side(host)]
	pub show_claude_thinking:   bool = true,
	/// The first new ACP chat after a built-in agent was updated shows its
	/// release notes. Off, nothing is looked up or downloaded for it; the
	/// chat's `/changelog` still is.
	#[side(host)]
	pub whats_new:              bool = true,
	/// Agent ids that use their own file and terminal tools instead of
	/// Tern's.
	#[side(host)]
	pub own_tools:              Vec<String>,
	/// Show omp's yes/no asks as swipe cards in this viewer.
	pub ask_swipe_cards:        bool = true,
	/// While Tern is not the active app, a program in a pane starting to
	/// wait on you (an agent blocked or asking, OSC 7501 `blocked`, or a
	/// program that doesn't report its status sending a notification)
	/// posts a system notification; clicking it brings Tern forward on that
	/// pane.
	pub notify_needs_attention: bool = true,
	/// A program in a pane outside the tab shown starting to wait on you (as
	/// [`Self::notify_needs_attention`] has it) comes to the middle of the
	/// window over that tab with the keys until it no longer waits; Esc
	/// leaves it in the needs-attention inbox for later, and several stack
	/// (`view::summon`).
	pub summon_needs_attention: bool,
	/// While Tern is not the active app, a program in a pane saying its
	/// turn ended (OSC 7501 `done` or `error`) posts a system notification.
	pub notify_turn_finished:   bool,
	/// On macOS, badge the Dock icon with the number of panes with unread
	/// agent activity, whether or not system notifications are enabled.
	pub dock_badge:             bool,
	/// While Tern is the active app, what [`Self::notify_needs_attention`]
	/// and [`Self::notify_turn_finished`] would post plays a sound instead,
	/// unless its pane has the focus.
	pub sound_in_front:         bool,
	/// A command that stops out of sight to ask for a password waits on you
	/// as a blocked agent does (`session::password`): with a needs-you card,
	/// its tab's mark and what [`Self::notify_needs_attention`] posts. Not in
	/// a browser.
	pub notify_password:        bool = true,
	/// A phone: while agents on a connected computer are under way and
	/// Tern is not in front, the Lock Screen shows what they do (an iOS
	/// Live Activity, an Android ongoing notification), one per computer,
	/// with Allow and Deny when one asks for approval. It rides on the
	/// notifications above: with both off, no computer reaches the phone.
	pub live_activity:          bool = true,
}

/// An ACP agent the user adds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomAgent {
	/// Its id: lowercase letters, digits, `.`, `_` and `-`, up to 64, not a
	/// built-in agent's.
	pub id:      String,
	/// Its name in the agent picker.
	pub name:    String,
	/// The program that speaks ACP over stdio.
	pub command: String,
	/// The program's arguments.
	#[serde(default)]
	pub args:    Vec<String>,
	/// Environment variables set for the program.
	#[serde(default)]
	pub env:     BTreeMap<String, String>,
}

/// An MCP server agents get in their sessions (`mcpServers`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RawMcpServer", into = "RawMcpServer")]
pub struct McpServer {
	/// Its name, unique among the servers.
	pub name:      String,
	/// Whether agents get it.
	pub enabled:   bool,
	/// The agent ids that get it; empty: every agent.
	pub agents:    Vec<String>,
	/// How agents reach it.
	pub transport: McpTransport,
}

/// How an agent reaches an MCP server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpTransport {
	/// A program the agent starts and speaks to over stdio.
	Stdio {
		/// The program.
		command: String,
		/// Its arguments.
		args:    Vec<String>,
		/// Environment variables set for it.
		env:     BTreeMap<String, String>,
	},
	/// Streamable HTTP.
	Http {
		/// The endpoint, `http(s)://…`.
		url:     String,
		/// Headers sent with every request.
		headers: BTreeMap<String, String>,
	},
	/// Server-sent events (the older HTTP transport).
	Sse {
		/// The endpoint, `http(s)://…`.
		url:     String,
		/// Headers sent with every request.
		headers: BTreeMap<String, String>,
	},
}

/// The transport names `settings.json` spells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum TransportKind {
	/// [`McpTransport::Stdio`].
	Stdio,
	/// [`McpTransport::Http`].
	Http,
	/// [`McpTransport::Sse`].
	Sse,
}

/// [`McpServer`] as `settings.json` keeps it: flat, the transport named or
/// read off which of `command` and `url` is set.
#[derive(Serialize, Deserialize)]
struct RawMcpServer {
	/// [`McpServer::name`].
	name:      String,
	/// [`McpServer::enabled`].
	#[serde(default = "enabled")]
	enabled:   bool,
	/// [`McpServer::agents`].
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	agents:    Vec<String>,
	/// The transport; absent: `http` when only `url` is set, else `stdio`.
	#[serde(default)]
	transport: Option<TransportKind>,
	/// Stdio's program.
	#[serde(default, skip_serializing_if = "String::is_empty")]
	command:   String,
	/// Stdio's arguments.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	args:      Vec<String>,
	/// Stdio's environment.
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	env:       BTreeMap<String, String>,
	/// HTTP's and SSE's endpoint.
	#[serde(default, skip_serializing_if = "String::is_empty")]
	url:       String,
	/// HTTP's and SSE's headers.
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	headers:   BTreeMap<String, String>,
}

/// [`RawMcpServer::enabled`]'s default.
const fn enabled() -> bool {
	true
}

impl From<RawMcpServer> for McpServer {
	fn from(raw: RawMcpServer) -> Self {
		let kind = raw
			.transport
			.unwrap_or(if raw.command.is_empty() && !raw.url.is_empty() {
				TransportKind::Http
			} else {
				TransportKind::Stdio
			});
		let transport = match kind {
			TransportKind::Stdio => {
				McpTransport::Stdio { command: raw.command, args: raw.args, env: raw.env }
			},
			TransportKind::Http => McpTransport::Http { url: raw.url, headers: raw.headers },
			TransportKind::Sse => McpTransport::Sse { url: raw.url, headers: raw.headers },
		};
		Self { name: raw.name, enabled: raw.enabled, agents: raw.agents, transport }
	}
}

impl From<McpServer> for RawMcpServer {
	fn from(server: McpServer) -> Self {
		let mut raw = Self {
			name:      server.name,
			enabled:   server.enabled,
			agents:    server.agents,
			transport: None,
			command:   String::new(),
			args:      Vec::new(),
			env:       BTreeMap::new(),
			url:       String::new(),
			headers:   BTreeMap::new(),
		};
		match server.transport {
			McpTransport::Stdio { command, args, env } => {
				raw.transport = Some(TransportKind::Stdio);
				(raw.command, raw.args, raw.env) = (command, args, env);
			},
			McpTransport::Http { url, headers } => {
				raw.transport = Some(TransportKind::Http);
				(raw.url, raw.headers) = (url, headers);
			},
			McpTransport::Sse { url, headers } => {
				raw.transport = Some(TransportKind::Sse);
				(raw.url, raw.headers) = (url, headers);
			},
		}
		raw
	}
}

impl McpTransport {
	/// Its name in `settings.json`: `stdio`, `http` or `sse`.
	pub const fn label(&self) -> &'static str {
		match self {
			Self::Stdio { .. } => "stdio",
			Self::Http { .. } => "http",
			Self::Sse { .. } => "sse",
		}
	}
}

impl McpServer {
	/// What makes it unusable on its own, if anything: a blank name, a blank
	/// stdio command, or an HTTP/SSE URL that isn't `http(s)://…` and can't
	/// become one through its `${VAR}`s (`${MCP_URL}`, `http${S}://…`).
	pub fn problem(&self) -> Option<&'static str> {
		self.problem_with(|url| web_url(url) || placeholder_url(url))
	}

	/// What makes it unusable once [`expanded`](Self::expand), if anything:
	/// as [`problem`](Self::problem), but the URL must be `http(s)://…` as
	/// it is.
	pub fn launch_problem(&self) -> Option<&'static str> {
		self.problem_with(web_url)
	}

	/// [`problem`](Self::problem) with `url_ok` judging HTTP/SSE URLs.
	fn problem_with(&self, url_ok: fn(&str) -> bool) -> Option<&'static str> {
		if self.name.trim().is_empty() {
			return Some("blank name");
		}
		match &self.transport {
			McpTransport::Stdio { command, .. } if command.trim().is_empty() => Some("blank command"),
			McpTransport::Http { url, .. } | McpTransport::Sse { url, .. } if !url_ok(url) => {
				Some("not an http(s) URL")
			},
			_ => None,
		}
	}

	/// Whether agent `id` gets it: it is on and lists `id`, or lists none.
	pub fn serves(&self, id: &str) -> bool {
		self.enabled && (self.agents.is_empty() || self.agents.iter().any(|agent| agent == id))
	}

	/// It with `${VAR}` and `$VAR` in its command, arguments, environment
	/// values, URL and header values replaced by what `var` reads; a
	/// variable `var` lacks becomes nothing and is logged by name (never a
	/// value).
	#[must_use]
	pub fn expand(&self, var: &dyn Fn(&str) -> Option<String>) -> Self {
		let name = self.name.as_str();
		let one = |text: &str| {
			expand(text, &|key: &str| {
				let value = var(key);
				if value.is_none() {
					tracing::warn!(server = name, variable = key, "MCP server reads an unset variable");
				}
				value
			})
		};
		let values = |map: &BTreeMap<String, String>| -> BTreeMap<String, String> {
			map.iter()
				.map(|(key, value)| (key.clone(), one(value)))
				.collect()
		};
		let transport = match &self.transport {
			McpTransport::Stdio { command, args, env } => McpTransport::Stdio {
				command: one(command),
				args:    args.iter().map(|arg| one(arg)).collect(),
				env:     values(env),
			},
			McpTransport::Http { url, headers } => {
				McpTransport::Http { url: one(url), headers: values(headers) }
			},
			McpTransport::Sse { url, headers } => {
				McpTransport::Sse { url: one(url), headers: values(headers) }
			},
		};
		Self {
			name: self.name.clone(),
			enabled: self.enabled,
			agents: self.agents.clone(),
			transport,
		}
	}
}

/// Whether `url` is `http://` or `https://` with something after it.
fn web_url(url: &str) -> bool {
	let url = url.trim();
	["http://", "https://"].iter().any(|scheme| {
		url.get(..scheme.len())
			.is_some_and(|head| head.eq_ignore_ascii_case(scheme))
			&& url.len() > scheme.len()
	})
}

/// Whether `url` has a `${VAR}`/`$VAR` and what comes before the first one
/// could start `http://` or `https://`: it may become a web URL once
/// expanded.
fn placeholder_url(url: &str) -> bool {
	let url = url.trim();
	let Some(head) = url
		.match_indices('$')
		.map(|(at, _)| at)
		.find(|&at| variable(url, at).is_some())
		.map(|at| &url[..at])
	else {
		return false;
	};
	["http://", "https://"].iter().any(|scheme| {
		scheme
			.get(..head.len())
			.is_some_and(|start| start.eq_ignore_ascii_case(head))
	})
}

/// The variable named by the `$` at byte `dollar` of `text` (`${VAR}` or
/// `$VAR`; `VAR`: letters, digits and `_`, not starting with a digit) and
/// the byte after it; `None` when that `$` names none.
fn variable(text: &str, dollar: usize) -> Option<(&str, usize)> {
	let is_name = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
	let bytes = text.as_bytes();
	if bytes.get(dollar + 1) == Some(&b'{') {
		let start = dollar + 2;
		let len = bytes[start..].iter().take_while(|&&b| is_name(b)).count();
		(len > 0 && bytes.get(start + len) == Some(&b'}'))
			.then(|| (&text[start..start + len], start + len + 1))
	} else {
		let start = dollar + 1;
		let len = bytes[start..].iter().take_while(|&&b| is_name(b)).count();
		(len > 0 && !bytes[start].is_ascii_digit()).then(|| (&text[start..start + len], start + len))
	}
}

/// `text` with `${VAR}` and `$VAR` ([`variable`]) replaced by `var(VAR)`,
/// nothing when it is `None`; any other `$` stays as it is.
fn expand(text: &str, var: &dyn Fn(&str) -> Option<String>) -> String {
	let mut out = String::with_capacity(text.len());
	let mut rest = 0;
	let mut at = 0;
	while let Some(offset) = text[at..].find('$') {
		let dollar = at + offset;
		let Some((name, end)) = variable(text, dollar) else {
			at = dollar + 1;
			continue;
		};
		out.push_str(&text[rest..dollar]);
		if let Some(value) = var(name) {
			out.push_str(&value);
		}
		rest = end;
		at = end;
	}
	out.push_str(&text[rest..]);
	out
}

#[cfg(desktop)]
impl From<&CustomAgent> for stencil_acp::catalog::Custom {
	fn from(agent: &CustomAgent) -> Self {
		Self {
			id:      agent.id.clone(),
			name:    agent.name.clone(),
			command: agent.command.clone(),
			args:    agent.args.clone(),
			env:     agent
				.env
				.iter()
				.map(|(key, value)| (key.clone(), value.clone()))
				.collect(),
		}
	}
}

/// Whether `id` matches `^[a-z0-9][a-z0-9._-]{0,63}$`.
fn valid_id(id: &str) -> bool {
	let bytes = id.as_bytes();
	matches!(bytes.first(), Some(b'a'..=b'z' | b'0'..=b'9'))
		&& bytes.len() <= 64
		&& bytes
			.iter()
			.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

impl AgentSettings {
	/// Whether typed agent CLIs open as Tern's chats: the user's answer, or
	/// off while they have not made one ([`Self::auto_acp`] is `None`, so the
	/// first one typed asks once).
	pub fn opens_chats(&self) -> bool {
		self.auto_acp.unwrap_or(false)
	}

	/// Whether agents get Tern's feedback tool ([`Self::feedback_mcp`]).
	pub fn drafts_feedback(&self) -> bool {
		self.feedback_mcp.unwrap_or(false)
	}

	/// Drops custom agents with an invalid or built-in id, a blank command,
	/// or an id an earlier one already took, and MCP servers with a
	/// [`McpServer::problem`] or a name an earlier one already took.
	pub fn clamp(&mut self) {
		let mut seen = HashSet::new();
		self.custom.retain(|agent| {
			let id = agent.id.as_str();
			let reason = if !valid_id(id) {
				"invalid id"
			} else if BUILT_IN.contains(&id) {
				"built-in id"
			} else if agent.command.trim().is_empty() {
				"blank command"
			} else if !seen.insert(id.to_owned()) {
				"duplicate id"
			} else {
				return true;
			};
			tracing::warn!(id, reason, "dropping custom agent");
			false
		});
		let mut names = HashSet::new();
		self.mcp.retain(|server| {
			let name = server.name.trim();
			let reason = match server.problem() {
				Some(reason) => reason,
				None if !names.insert(name.to_owned()) => "duplicate name",
				None => return true,
			};
			tracing::warn!(name, reason, "dropping MCP server");
			false
		});
	}

	/// Whether custom agent `i` may go by `id`: a valid id no built-in agent
	/// and no other custom agent has, as [`Self::clamp`] keeps it.
	#[cfg(desktop)]
	pub fn custom_id_free(&self, i: usize, id: &str) -> bool {
		valid_id(id)
			&& !BUILT_IN.contains(&id)
			&& !self
				.custom
				.iter()
				.enumerate()
				.any(|(at, agent)| at != i && agent.id == id)
	}

	/// The MCP servers agent `id` gets ([`McpServer::serves`]).
	pub fn mcp_for<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a McpServer> + 'a {
		self.mcp.iter().filter(move |server| server.serves(id))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn stdio(name: &str, command: &str) -> McpServer {
		McpServer {
			name:      name.into(),
			enabled:   true,
			agents:    Vec::new(),
			transport: McpTransport::Stdio {
				command: command.into(),
				args:    Vec::new(),
				env:     BTreeMap::new(),
			},
		}
	}

	fn web(name: &str, url: &str) -> McpServer {
		McpServer {
			transport: McpTransport::Http { url: url.into(), headers: BTreeMap::new() },
			..stdio(name, "")
		}
	}

	#[test]
	fn mcp_servers_read_naturally_and_round_trip() {
		let settings: AgentSettings = serde_json::from_str(
			r#"{"mcp": [
				{"name": "linear", "url": "https://mcp.linear.app/mcp", "transport": "http",
				 "headers": {"Authorization": "Bearer ${LINEAR_TOKEN}"}},
				{"name": "fs", "command": "npx", "args": ["-y", "server-fs"], "env": {"A": "1"},
				 "agents": ["claude"], "enabled": false},
				{"name": "old", "url": "http://localhost:9000/sse", "transport": "sse"},
				{"name": "bare", "url": "https://example.com/mcp"}
			]}"#,
		)
		.unwrap();
		let [linear, fs, old, bare] = settings.mcp.as_slice() else {
			panic!("{:?}", settings.mcp);
		};
		assert_eq!(linear.transport, McpTransport::Http {
			url:     "https://mcp.linear.app/mcp".into(),
			headers: BTreeMap::from([("Authorization".into(), "Bearer ${LINEAR_TOKEN}".into())]),
		});
		assert!(linear.enabled && linear.agents.is_empty());
		assert_eq!(fs.transport, McpTransport::Stdio {
			command: "npx".into(),
			args:    vec!["-y".into(), "server-fs".into()],
			env:     BTreeMap::from([("A".into(), "1".into())]),
		});
		assert!(!fs.enabled);
		assert_eq!(fs.agents, ["claude"]);
		assert_eq!(old.transport.label(), "sse");
		assert_eq!(bare.transport.label(), "http");

		let json = serde_json::to_value(&settings).unwrap();
		assert_eq!(json["mcp"][0]["transport"], "http");
		assert!(json["mcp"][0].get("command").is_none());
		assert!(json["mcp"][1].get("url").is_none());
		let back: AgentSettings = serde_json::from_value(json).unwrap();
		assert_eq!(back, settings);
	}

	#[test]
	fn clamp_drops_unusable_and_duplicate_mcp_servers() {
		let mut settings = AgentSettings {
			mcp: vec![
				stdio("fs", "npx"),
				stdio(" ", "npx"),
				stdio("blank", "  "),
				web("ftp", "ftp://example.com"),
				web("scheme-only", "https://"),
				web("linear", "HTTPS://mcp.linear.app/mcp"),
				stdio("fs", "other"),
			],
			..AgentSettings::default()
		};
		settings.clamp();
		let names: Vec<&str> = settings.mcp.iter().map(|s| s.name.as_str()).collect();
		assert_eq!(names, ["fs", "linear"]);
		assert_eq!(settings.mcp[0], stdio("fs", "npx"));
	}

	#[test]
	fn thinking_and_own_tools_default_and_round_trip() {
		let empty: AgentSettings = serde_json::from_str("{}").unwrap();
		assert!(empty.show_claude_thinking);
		assert!(empty.whats_new);
		assert!(empty.own_tools.is_empty());
		assert!(empty.notify_needs_attention);
		assert!(!empty.notify_turn_finished);
		assert!(!empty.sound_in_front);
		assert!(empty.notify_password);
		assert!(empty.live_activity);
		assert_eq!(empty, AgentSettings::default());

		let settings: AgentSettings = serde_json::from_str(
			r#"{"show_claude_thinking": false, "whats_new": false, "own_tools": ["codex", "my-agent"]}"#,
		)
		.unwrap();
		assert!(!settings.show_claude_thinking);
		assert!(!settings.whats_new);
		assert_eq!(settings.own_tools, ["codex", "my-agent"]);
		let back: AgentSettings =
			serde_json::from_value(serde_json::to_value(&settings).unwrap()).unwrap();
		assert_eq!(back, settings);
	}

	#[test]
	fn placeholder_urls_pass_storage_and_are_judged_once_expanded() {
		let stored = [
			("${MCP_URL}", true),
			("$MCP_URL", true),
			("http${S}://example.com/mcp", true),
			("https://$HOST/mcp", true),
			("HTTPS://${HOST}", true),
			("ftp://$HOST", false),
			("example.com/${PATH_PART}", false),
			("$1", false),
			("${}", false),
		];
		for (url, ok) in stored {
			assert_eq!(web("p", url).problem().is_none(), ok, "{url}");
		}
		let mut settings = AgentSettings {
			mcp: vec![web("whole", "${MCP_URL}"), web("ftp", "ftp://$HOST")],
			..AgentSettings::default()
		};
		settings.clamp();
		let names: Vec<&str> = settings.mcp.iter().map(|s| s.name.as_str()).collect();
		assert_eq!(names, ["whole"]);

		let server = web("whole", "${MCP_URL}");
		let set = |key: &str| (key == "MCP_URL").then(|| String::from("https://mcp.example.com"));
		let unset = |_: &str| None::<String>;
		let wrong = |_: &str| Some(String::from("mcp.example.com"));
		assert_eq!(server.expand(&set).launch_problem(), None);
		assert_eq!(server.expand(&unset).launch_problem(), Some("not an http(s) URL"));
		assert_eq!(server.expand(&wrong).launch_problem(), Some("not an http(s) URL"));
		// Unexpanded, a placeholder is no URL yet.
		assert_eq!(server.launch_problem(), Some("not an http(s) URL"));
		assert_eq!(stdio("fs", "${FS_BIN}").expand(&unset).launch_problem(), Some("blank command"));
	}

	#[test]
	fn agents_get_the_enabled_servers_that_list_them_or_no_one() {
		let settings = AgentSettings {
			mcp: vec![
				stdio("all", "a"),
				McpServer { agents: vec!["codex".into()], ..stdio("codex-only", "b") },
				McpServer { enabled: false, ..stdio("off", "c") },
				McpServer { agents: vec!["claude".into(), "gemini".into()], ..stdio("two", "d") },
			],
			..AgentSettings::default()
		};
		let names =
			|id: &str| -> Vec<String> { settings.mcp_for(id).map(|s| s.name.clone()).collect() };
		assert_eq!(names("claude"), ["all", "two"]);
		assert_eq!(names("codex"), ["all", "codex-only"]);
		assert_eq!(names("goose"), ["all"]);
	}

	#[test]
	fn variables_expand_and_missing_ones_become_nothing() {
		let var = |key: &str| match key {
			"TOKEN" => Some(String::from("t0k")),
			"HOME" => Some(String::from("/home/me")),
			_ => None,
		};
		let cases = [
			("Bearer ${TOKEN}", "Bearer t0k"),
			("$HOME/bin", "/home/me/bin"),
			("${HOME}x$TOKEN", "/home/mext0k"),
			("${MISSING}-$NOPE.", "-."),
			("$ 5$ $1 ${} ${A-B} cost$", "$ 5$ $1 ${} ${A-B} cost$"),
			("${TOKEN", "${TOKEN"),
			("no vars", "no vars"),
			("é$TOKENé", "ét0ké"),
		];
		for (text, want) in cases {
			assert_eq!(expand(text, &var), want, "{text}");
		}

		let server = McpServer {
			transport: McpTransport::Http {
				url:     "https://$HOST/mcp".into(),
				headers: BTreeMap::from([("Authorization".into(), "Bearer ${TOKEN}".into())]),
			},
			..stdio("linear", "")
		};
		let host = |key: &str| (key == "TOKEN").then(|| String::from("t0k"));
		assert_eq!(server.expand(&host).transport, McpTransport::Http {
			url:     "https:///mcp".into(),
			headers: BTreeMap::from([("Authorization".into(), "Bearer t0k".into())]),
		});
		let fs = McpServer {
			transport: McpTransport::Stdio {
				command: "$HOME/bin/fs".into(),
				args:    vec!["--root=${HOME}".into()],
				env:     BTreeMap::from([("KEY".into(), "${TOKEN}".into())]),
			},
			..stdio("fs", "")
		};
		assert_eq!(fs.expand(&var).transport, McpTransport::Stdio {
			command: "/home/me/bin/fs".into(),
			args:    vec!["--root=/home/me".into()],
			env:     BTreeMap::from([("KEY".into(), "t0k".into())]),
		});
	}
}
