//! Plugins on the session daemon end to end: a real `tern daemon` whose
//! config directory holds the `hello` fixture runs its lens on a pane's
//! command and hands the view to the windows mirroring it, runs its
//! `counter` block as a pane that survives a restart, relays a CLI's open
//! to a window, and runs its hooks and spawn filter on shell panes; beside
//! the plugins' claims, a built-in lens a window turns off reads nothing. In
//! a window, the fixture's window half offers a widget to the widget bar.
#![cfg(unix)]

use std::{
	os::unix::net::UnixStream,
	path::{Path, PathBuf},
	process::{Child, Command},
	thread,
	time::{Duration, Instant},
};

use bytes::Bytes;
use serde_json::{Value, json};
use stencil_term::{
	CaptureFormat, Config, SurfaceEnv, Terminal, Theme,
	surface::{Surface, SurfaceId, SurfaceMode},
};
use tern::daemon::{
	client::{Client, Update, Welcome},
	wire::{self, ClientKind, PluginLaunch, Reply, Request, Spawn},
};
use tern_plugins::{
	catalog::Catalog,
	lens::{Lenses, Rules},
};

use crate::checkout;

/// What windows tell the daemon: native surfaces and command lenses on.
const SURFACES: SurfaceEnv = SurfaceEnv {
	enabled:       true,
	dark:          true,
	reduce_motion: false,
	hour12:        false,
	lenses:        true,
	complete:      false,
	fold_lines:    None,
	no_tray:       false,
	keep_commands: false,
};

/// A shell command the `hello` lens claims (`tern-hello x`), with two
/// output lines, then a pause so the pane stays.
const GREET: &str =
	r"printf '\033]133;C;cmdline=tern-hello\\ x\007a b c\nd e f\n\033]133;D;0\007'; sleep 30";

/// The block role of the `hello` lens.
const GREET_ROLE: &str = "lens.plugin.hello.greet";

/// A shell command the built-in `sys.env` lens reads (`env`), with two
/// output lines, then a pause so the pane stays.
const ENV: &str =
	r"printf '\033]133;C;cmdline=env\007HOME=/home/me\nSHELL=/bin/zsh\n\033]133;D;0\007'; sleep 30";

/// Copies directory `from` (the `hello` fixture with its `icons/`) to `to`.
fn copy_dir(from: &Path, to: &Path) {
	std::fs::create_dir_all(to).expect("the plugin directory");
	for entry in std::fs::read_dir(from).expect("the fixture") {
		let entry = entry.expect("a fixture file");
		let target = to.join(entry.file_name());
		if entry.file_type().expect("a fixture file type").is_dir() {
			copy_dir(&entry.path(), &target);
		} else {
			std::fs::copy(entry.path(), target).expect("copied");
		}
	}
}

/// A config directory holding the `hello` fixture (and `extra` plugins:
/// id and `host.luau`), with `settings` as its `settings.json`.
fn config_dir(settings: Option<&str>, extra: &[(&str, &str)]) -> tempfile::TempDir {
	let dir = tempfile::tempdir().expect("a config directory");
	let fixture = checkout::crate_dir().join("../tern-plugins/fixtures/hello");
	copy_dir(&fixture, &dir.path().join("plugins/hello"));
	for (id, host) in extra {
		let plugin = dir.path().join("plugins").join(id);
		std::fs::create_dir_all(&plugin).expect("the plugin directory");
		let manifest = format!(
			"schema = 1\nid = \"{id}\"\nname = \"{id}\"\nversion = \"1\"\nhost = \"host.luau\"\n"
		);
		std::fs::write(plugin.join("plugin.toml"), manifest).expect("a manifest");
		std::fs::write(plugin.join("host.luau"), host).expect("a host entry");
	}
	if let Some(settings) = settings {
		std::fs::write(dir.path().join("settings.json"), settings).expect("settings");
	}
	dir
}

/// A daemon on its own socket and config directory, killed when dropped.
struct Daemon {
	/// The process.
	child:  Child,
	/// Its socket.
	socket: PathBuf,
	/// Its config directory (plugins, settings, plugin data).
	config: tempfile::TempDir,
}

impl Daemon {
	/// Starts `tern daemon` on a fresh socket with `config` as its config
	/// directory.
	fn start(name: &str, config: tempfile::TempDir) -> Self {
		let socket =
			std::env::temp_dir().join(format!("tern-plugins-{name}-{}.sock", std::process::id()));
		let _ = std::fs::remove_file(&socket);
		let _ = std::fs::remove_file(state_of(&socket));
		let child = spawn_daemon(&socket, config.path());
		Self { child, socket, config }
	}

	/// Stops it as `tern daemon` stops on SIGTERM (its state saved) and
	/// starts another on the same socket, which restores it.
	fn stop_and_restart(&mut self) {
		let _ = stencil_os::process::signal(self.child.id(), stencil_os::process::Signal::Terminate);
		let _ = self.child.wait();
		assert!(state_of(&self.socket).exists(), "the stopped daemon saved its state");
		self.child = spawn_daemon(&self.socket, self.config.path());
	}
}

impl Drop for Daemon {
	fn drop(&mut self) {
		let _ = self.child.kill();
		let _ = self.child.wait();
		let _ = std::fs::remove_file(&self.socket);
		let _ = std::fs::remove_file(state_of(&self.socket));
	}
}

/// The state file of the daemon on `socket` (beside it).
fn state_of(socket: &Path) -> PathBuf {
	socket.with_added_extension("state")
}

/// Starts `tern daemon` on `socket` with `config` as its config directory.
fn spawn_daemon(socket: &Path, config: &Path) -> Child {
	Command::new(checkout::tern())
		.args(["daemon", "--socket"])
		.arg(socket)
		.env("TERN_CONFIG_DIR", config)
		.spawn()
		.expect("the daemon starts")
}

/// Connects as `kind`, waiting for the daemon to listen.
fn connect_as(socket: &Path, kind: ClientKind) -> (Client, Welcome) {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		match Client::connect_as(socket, kind, "") {
			Ok(attached) => return attached,
			Err(error) if Instant::now() >= deadline => {
				panic!("no daemon on {}: {error}", socket.display())
			},
			Err(_) => thread::sleep(Duration::from_millis(20)),
		}
	}
}

/// Connects a window, waiting for the daemon to listen; it shows native
/// surfaces and command lenses, and takes the screens of the panes it
/// finds in the daemon's order, as a window does.
fn connect(socket: &Path) -> (Client, Welcome) {
	let (client, welcome) = connect_as(socket, ClientKind::Window);
	client.surfaces(SURFACES);
	client.prioritize(&[], 0);
	(client, welcome)
}

/// Asks `probe` until it has an answer.
fn eventually<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		if let Some(found) = probe() {
			return found;
		}
		assert!(Instant::now() < deadline, "waited for {what}");
		thread::sleep(Duration::from_millis(20));
	}
}

/// Pane `pane` running `program args…` in the temporary directory, 60×12.
fn pane(pane: u64, program: &str, args: &[&str]) -> Spawn {
	Spawn {
		pane,
		cwd: std::env::temp_dir().to_string_lossy().into_owned(),
		program: program.to_owned(),
		args: args.iter().map(|a| (*a).to_owned()).collect(),
		cols: 60,
		rows: 12,
		theme: None,
		keep_open: false,
		prompt: None,
		plugin: None,
		limits: None,
		reopens: None,
	}
}

/// Pane `pane` running plugin block `kind`.
fn block(pane_id: u64, kind: &str) -> Spawn {
	let launch = PluginLaunch { kind: kind.to_owned(), args: Vec::new(), state: None };
	Spawn { plugin: Some(launch), ..pane(pane_id, "", &[]) }
}

/// A window's screen settings with the lens claims of the catalog
/// `welcome` carried.
fn mirror_config(welcome: &Welcome) -> Config {
	let json = welcome
		.plugins
		.as_deref()
		.expect("the daemon's plugin catalog");
	let catalog = Catalog::from_json(json).expect("the catalog reads");
	tern::profile::config(
		Theme::default(),
		1000,
		Lenses::mirror(Rules::new(catalog), tern_lens::Registry::default()),
	)
}

/// A window's mirror of one daemon pane, with what the daemon told it.
struct Mirror {
	/// The pane.
	pane:     u64,
	/// Its terminal.
	term:     Terminal,
	/// Lens views that arrived, by block.
	views:    Vec<(u32, Option<String>)>,
	/// Effects that arrived (JSON lists).
	effects:  Vec<String>,
	/// Panes that could not start, with why.
	failures: Vec<(u64, String)>,
}

impl Mirror {
	/// The mirror of pane `pane` in `term`.
	const fn new(pane: u64, term: Terminal) -> Self {
		Self { pane, term, views: Vec::new(), effects: Vec::new(), failures: Vec::new() }
	}

	/// Takes `client`'s updates in: output (pumped after the updates, so
	/// a lens view finds its block), scrollback, lens views and effects.
	fn follow(&mut self, client: &Client) {
		let updates = client.updates();
		self.term.pump();
		for update in updates {
			match update {
				Update::History { pane, bytes, .. } if pane == self.pane => {
					self
						.term
						.screen_mut()
						.restore_history(&bytes)
						.expect("a scrollback snapshot");
				},
				Update::LensView { pane, block, view } if pane == self.pane => {
					let value = view
						.as_deref()
						.map(|v| serde_json::from_str::<Value>(v).expect("a JSON view"));
					let key = SurfaceId::new(block).expect("a block id");
					assert!(self.term.screen_mut().set_lens_view(key, value), "block {block} is here");
					self.views.push((block, view));
				},
				Update::Effects(effects) => self.effects.push(effects),
				Update::Failed { pane, error, .. } => self.failures.push((pane, error)),
				_ => {},
			}
		}
	}

	/// Follows `client` until `probe` has an answer.
	fn until<T>(
		&mut self,
		client: &Client,
		what: &str,
		mut probe: impl FnMut(&Self) -> Option<T>,
	) -> T {
		eventually(what, || {
			self.follow(client);
			probe(self)
		})
	}

	/// The lens block of the `hello` lens on its screen.
	fn greet(&self) -> Option<&Surface> {
		self
			.term
			.screen()
			.surfaces()
			.iter()
			.find(|s| s.mode() == SurfaceMode::Block && s.role() == Some(GREET_ROLE))
	}
}

/// Lens block `surface`'s `state` prop.
fn block_state(surface: &Surface) -> Option<&str> {
	surface.doc().get("b")?.prop("state")?.as_str()
}

/// Lens block `surface`'s native view (wire JSON).
fn native(surface: &Surface) -> Option<String> {
	surface.doc().subtree_wire("native").map(|n| n.to_string())
}

/// The block event of a click on the `hello` lens's badge in block `key`.
fn flip(key: u32) -> String {
	json!({"ev": "action", "id": "native.0", "act": "flip", "sf": format!("lens{key}")}).to_string()
}

#[test]
fn a_plugin_lens_reads_a_command_on_the_daemon_and_its_mirrors_and_hears_clicks() {
	let mut d = Daemon::start("lens", config_dir(None, &[]));
	let (client, welcome) = connect(&d.socket);
	let id = welcome.ids + 1;
	let term = client.spawn(pane(id, "/bin/sh", &["-c", GREET]), mirror_config(&welcome));
	let mut mirror = Mirror::new(id, term);
	let (key, view) = mirror.until(&client, "the done lens block with its table", |m| {
		let surface = m.greet()?;
		let native = native(surface)?;
		(block_state(surface) == Some("done") && native.contains("\"k\":\"table\""))
			.then(|| (surface.key().get(), native))
	});
	assert!(view.contains("Hello"), "the badge greets: {view}");
	assert!(view.contains("\"a\"") && view.contains("\"f\""), "a row per line: {view}");

	// A click on the badge flips it and toasts.
	client.block_event(id, key, flip(key));
	mirror.until(&client, "the flipped badge", |m| {
		m.greet().and_then(native).filter(|v| v.contains("Goodbye"))
	});
	let effects = mirror.until(&client, "the toast", |m| m.effects.first().cloned());
	let effects: Value = serde_json::from_str(&effects).expect("effects are JSON");
	assert_eq!(effects.as_array().map(Vec::len), Some(1), "{effects}");
	assert_eq!(effects[0]["toast"]["text"], "Goodbye", "{effects}");

	// After a restart the block's lens has no state anywhere: the click
	// re-runs it from what the block keeps, and still flips.
	client.publish(json!({"panes": [{"id": id}]}).to_string());
	let state = state_of(&d.socket);
	eventually("the state file", || state.exists().then_some(()));
	client.detach();
	d.stop_and_restart();
	let (client, welcome) = connect(&d.socket);
	let term = eventually("the restored pane", || client.take_terminal(id, mirror_config(&welcome)));
	let mut mirror = Mirror::new(id, term);
	let key = mirror.until(&client, "the restored lens block", |m| m.greet().map(|s| s.key().get()));
	client.block_event(id, key, flip(key));
	let (block, view) = mirror.until(&client, "the flipped badge after the restart", |m| {
		m.views
			.iter()
			.find(|(_, v)| v.as_deref().is_some_and(|v| v.contains("Goodbye")))
			.cloned()
	});
	assert_eq!(block, key);
	assert!(view.is_some_and(|v| v.contains("\"table\"")), "the rows came back too");
}

#[test]
fn a_disabled_plugin_leaves_its_commands_to_the_grid() {
	let d = Daemon::start("disabled", config_dir(Some(r#"{"plugins_disabled":["hello"]}"#), &[]));
	let (client, welcome) = connect(&d.socket);
	let catalog = welcome.plugins.as_deref().expect("a catalog");
	assert!(catalog.contains("\"disabled\""), "hello is listed, disabled: {catalog}");
	let id = welcome.ids + 1;
	let term = client.spawn(pane(id, "/bin/sh", &["-c", GREET]), mirror_config(&welcome));
	let mut mirror = Mirror::new(id, term);
	mirror.until(&client, "the rows on the mirror's grid", |m| {
		let text = m.term.screen().scrollback_text();
		(text.contains("a b c") && text.contains("d e f")).then_some(())
	});
	assert!(mirror.greet().is_none(), "no lens block on the mirror");
	eventually("the rows on the daemon's grid", || {
		let text = client
			.capture(id, CaptureFormat::Text, stencil_term::Capture {
				scrollback: true,
				surfaces:   false,
			})
			.expect("a capture");
		(text.contains("a b c") && text.contains("d e f")).then_some(())
	});
}

/// Runs [`ENV`] in pane `pane_id` and waits until the daemon's screen shows
/// its output; the window's mirror of it.
fn run_env(client: &Client, welcome: &Welcome, pane_id: u64) -> Terminal {
	let term = client.spawn(pane(pane_id, "/bin/sh", &["-c", ENV]), mirror_config(welcome));
	let capture = stencil_term::Capture { scrollback: true, surfaces: false };
	eventually("the variables on the daemon's screen", || {
		let text = client
			.capture(pane_id, CaptureFormat::Text, capture)
			.expect("a capture");
		text.contains("SHELL").then_some(())
	});
	term
}

/// Whether the daemon's screen of pane `pane` holds a `sys.env` lens block,
/// as a window taking the pane from it sees.
fn env_block(socket: &Path, pane: u64) -> bool {
	let (window, welcome) = connect(socket);
	let term = eventually("the pane's screen from the daemon", || {
		window.take_terminal(pane, mirror_config(&welcome))
	});
	term
		.screen()
		.surfaces()
		.iter()
		.any(|s| s.mode() == SurfaceMode::Block && s.role() == Some("lens.sys.env"))
}

#[test]
fn a_builtin_lens_a_window_turns_off_leaves_its_commands_on_the_daemons_grid() {
	let d = Daemon::start("builtin-off", config_dir(None, &[]));
	let (client, welcome) = connect(&d.socket);
	let (on, off) = (welcome.ids + 1, welcome.ids + 2);
	let _on = run_env(&client, &welcome, on);
	client.lenses(vec![String::from("sys.env")]);
	let _off = run_env(&client, &welcome, off);
	assert!(env_block(&d.socket, on), "the lens read the first run");
	assert!(!env_block(&d.socket, off), "the second run stayed on the grid");
}

#[test]
fn a_plugin_block_is_a_pane_that_counts_and_survives_a_restart() {
	let mut d = Daemon::start("block", config_dir(None, &[]));
	let (client, welcome) = connect(&d.socket);
	let id = welcome.ids + 1;
	let term = client.spawn(block(id, "hello.counter"), mirror_config(&welcome));
	let mut mirror = Mirror::new(id, term);
	mirror.until(&client, "the counter's screen surface", |m| {
		let screen = m.term.screen();
		let shown = screen.surfaces().iter().any(|s| {
			s.is_open() && s.mode() == SurfaceMode::Screen && s.role() == Some("plugin.hello.counter")
		});
		(shown && screen.title() == "Counter 0").then_some(())
	});
	client.input(id, b"+");
	mirror.until(&client, "the count after +", |m| {
		(m.term.screen().title() == "Counter 1").then_some(())
	});

	// A block type no plugin here defines fails at once.
	let _nope = client.spawn(block(id + 1, "hello.nope"), mirror_config(&welcome));
	let error = mirror.until(&client, "the failed block", |m| {
		m.failures
			.iter()
			.find(|(pane, _)| *pane == id + 1)
			.map(|(_, error)| error.clone())
	});
	assert_eq!(error, "no block type hello.nope on this host");

	// Stopped and started again, the block resumes from its saved count, as
	// a block (no shell).
	client.publish(json!({"panes": [{"id": id}]}).to_string());
	let state = state_of(&d.socket);
	eventually("the state file", || state.exists().then_some(()));
	client.detach();
	d.stop_and_restart();
	let (client, welcome) = connect(&d.socket);
	let inspect = client.inspect().expect("inspect");
	let restored = inspect
		.panes
		.iter()
		.find(|p| p.pane == id)
		.expect("the block was restored");
	assert_eq!(restored.program, "hello.counter");
	assert!(client.process(id).expect("its process").child.is_none(), "no login shell");
	let term =
		eventually("the restored block", || client.take_terminal(id, mirror_config(&welcome)));
	let mut mirror = Mirror::new(id, term);
	client.input(id, b"+");
	mirror.until(&client, "the saved count, counting on", |m| {
		(m.term.screen().title() == "Counter 2").then_some(())
	});
}

#[test]
fn direct_pane_reconnect_restores_model_and_rebuilds_browser_without_vt_replay() {
	use tern_plugins::replica::{Frame, UiEvent, UiInput, UiOp};
	let config = config_dir(None, &[]);
	let pkg = config.path().join("plugins/count");
	std::fs::create_dir_all(&pkg).unwrap();
	std::fs::write(
		pkg.join("plugin.toml"),
		"schema=1\nid='count'\nname='Count'\nversion='1'\nservice='service.luau'\n[ui.main]\nentry='\
		 ui.luau'\n[[blocks]]\nid='pane'\ntitle='Count'\n",
	)
	.unwrap();
	std::fs::write(pkg.join("service.luau"),r#"tern.block.define("pane",{init=function()return {n=0} end, model=function(s)return s.n end, event=function(s,e) if e.key=="plus" then s.n+=1 end end})"#).unwrap();
	std::fs::write(pkg.join("ui.luau"),r#"return {mount=function(ui,n)ui.el("plus","","button");ui.text("plus",tostring(n));ui.bind("plus","click")end,update=function(ui,n)ui.text("plus",tostring(n))end}"#).unwrap();
	let d = Daemon::start("direct-ui", config);
	let (client, welcome) = connect(&d.socket);
	let pane = welcome.ids + 1;
	let _term = client.spawn(block(pane, "count.pane"), mirror_config(&welcome));
	let next = |client: &Client, headless: bool, number: u64| {
		eventually("plugin UI frame", || {
			client.updates().into_iter().find_map(|u| {
				let Update::UiFrame { pane: p, packet } = u else {
					return None;
				};
				let frame = Frame::decode(&packet).unwrap();
				(p == pane && frame.headless == headless && frame.data.as_u64() == Some(number))
					.then_some(frame)
			})
		})
	};
	let start = next(&client, false, 0);
	assert!(start.ops.is_empty(), "a native window runs the bundled UI locally");
	client
		.plugin_ui_input(pane, UiInput::new(start.epoch, false, UiEvent::named("plus", "click", "")));
	next(&client, false, 1);
	let (browser, _) = connect(&d.socket);
	let checkpoint = next(&browser, false, 1);
	assert_eq!(checkpoint.base, 0);
	browser.plugin_ui_sync(pane, true);
	let image = next(&browser, true, 1);
	assert!(image.ops.contains(&UiOp::Text("plus".into(), "1".into())));
	browser
		.plugin_ui_input(pane, UiInput::new(start.epoch, true, UiEvent::named("plus", "click", "")));
	let delta = next(&browser, true, 2);
	assert_eq!(delta.base, image.revision);
	browser.detach();
	let (again, _) = connect(&d.socket);
	next(&again, false, 2);
	again.plugin_ui_sync(pane, true);
	let replay = next(&again, true, 2);
	assert_eq!(replay.base, 0);
	assert!(
		replay
			.ops
			.contains(&UiOp::El("plus".into(), String::new(), "button".into()))
	);
	assert!(replay.ops.contains(&UiOp::Text("plus".into(), "2".into())));
}

/// A raw connection, for requests [`Client`] has no call for.
struct Raw(UnixStream);

impl Raw {
	/// Connects to `socket` as a CLI of the first window's key, waiting for
	/// the daemon to listen.
	fn cli(socket: &Path) -> Self {
		let mut stream = eventually("the daemon's socket", || UnixStream::connect(socket).ok());
		stream
			.set_read_timeout(Some(Duration::from_secs(10)))
			.expect("a timeout");
		let hello = Request::Hello {
			version:  wire::VERSION,
			identity: None,
			kind:     ClientKind::Cli,
			window:   String::new(),
			fresh:    false,
			every:    false,
		};
		wire::write_frame(&mut stream, &hello.frame().expect("frame")).expect("hello");
		let mut raw = Self(stream);
		raw.recv(|reply| matches!(reply, Reply::Welcome { .. }).then_some(()));
		raw
	}

	/// Sends `request`.
	fn send(&mut self, request: &Request) {
		wire::write_frame(&mut self.0, &request.frame().expect("frame")).expect("sent");
	}

	/// Reads replies until `want` takes one.
	fn recv<T>(&mut self, mut want: impl FnMut(Reply) -> Option<T>) -> T {
		loop {
			let frame = wire::read_frame(&mut self.0).expect("a reply in time");
			let reply = Reply::decode(Bytes::from(frame)).expect("decodes");
			if let Some(found) = want(reply) {
				return found;
			}
		}
	}

	/// The answer to open `id`.
	fn open_reply(&mut self, id: u64) -> Value {
		self.recv(|reply| match reply {
			Reply::Open { id: answered, reply } if answered == id => {
				Some(serde_json::from_str(&reply).expect("an open reply is JSON"))
			},
			_ => None,
		})
	}
}

#[test]
fn a_clis_open_goes_through_a_window_that_takes_opens() {
	let d = Daemon::start("open", config_dir(None, &[]));
	let mut cli = Raw::cli(&d.socket);
	let request = json!({"files": [{"path": "/tmp/a.txt"}], "wait": false}).to_string();
	// No window takes opens: the CLI opens itself.
	cli.send(&Request::Open { id: 1, request: request.clone() });
	assert_eq!(cli.open_reply(1), json!({"unrouted": true}));

	let (window, _) = connect(&d.socket);
	window.take_opens();
	// Answered after `Opens`, on the same connection.
	window.inspect().expect("inspect");
	cli.send(&Request::Open { id: 2, request: request.clone() });
	let (call, asked) = eventually("the open call", || {
		window.updates().into_iter().find_map(|u| match u {
			Update::OpenCall { call, request } => Some((call, request)),
			_ => None,
		})
	});
	assert_eq!(asked, request, "the request as the CLI sent it");
	window.answer_open(call, json!({"reply": "opened", "blocks": [5]}).to_string());
	assert_eq!(cli.open_reply(2), json!({"reply": "opened", "blocks": [5]}));

	// A waiting open runs on past `opened`; the window leaving fails it.
	let waiting = json!({"files": [{"path": "/tmp/a.txt"}], "wait": true}).to_string();
	cli.send(&Request::Open { id: 3, request: waiting });
	let call = eventually("the waiting open call", || {
		window.updates().into_iter().find_map(|u| match u {
			Update::OpenCall { call, .. } => Some(call),
			_ => None,
		})
	});
	window.answer_open(call, json!({"reply": "opened", "blocks": [6]}).to_string());
	assert_eq!(cli.open_reply(3)["reply"], "opened");
	window.detach();
	assert_eq!(cli.open_reply(3), json!({"reply": "failed", "error": "the window left"}));
}

#[test]
fn host_hooks_hear_commands_and_spawn_filters_shape_shells() {
	/// A plugin whose spawn filter takes 200 ms: skipped.
	const SLOW: &str = r#"
local tern = require("tern")
tern.on("spawn", function(spec)
	local started = tern.now()
	while tern.now() - started < 200 do
	end
	spec.env.SLOW = "1"
	return spec
end)
"#;
	let d = Daemon::start("hooks", config_dir(None, &[("slow", SLOW)]));
	let (client, welcome) = connect(&d.socket);
	let id = welcome.ids + 1;
	let script = r"printf '\033]133;C;cmdline=false\007'; printf '\033]133;D;1\007'; sleep 30";
	let _hooked = client.spawn(pane(id, "/bin/sh", &["-c", script]), mirror_config(&welcome));
	let kv = d.config.path().join("plugin-data/hello/kv.json");
	let last = eventually("the command_finished hook's record", || {
		let stored: Value = serde_json::from_str(&std::fs::read_to_string(&kv).ok()?).ok()?;
		stored.get("last").cloned()
	});
	assert_eq!(last, json!({"line": "false", "status": 1}));

	let filtered = id + 1;
	let script = "echo \"HELLO=$HELLO SLOW=$SLOW.\"; sleep 30";
	let _filtered =
		client.spawn(pane(filtered, "/bin/sh", &["-c", script]), mirror_config(&welcome));
	let text = eventually("the filtered environment", || {
		let text = client
			.capture(filtered, CaptureFormat::Text, stencil_term::Capture::default())
			.expect("a capture");
		text.contains("HELLO=").then_some(text)
	});
	assert!(
		text.contains("HELLO=1 SLOW=."),
		"hello's filter applies, the slow one is skipped:\n{text}"
	);
}

#[test]
fn a_plugin_reload_answers_the_asker_and_tells_every_window() {
	let d = Daemon::start("reload", config_dir(None, &[]));
	let (window, _) = connect(&d.socket);
	let (cli, _) = connect_as(&d.socket, ClientKind::Cli);
	let catalog = cli
		.reload_plugins_and_wait("", Duration::from_secs(10))
		.expect("the catalog");
	let parsed = Catalog::from_json(&catalog).expect("the catalog reads");
	assert!(parsed.plugins.iter().any(|p| p.id == "hello"), "{catalog}");
	let told = eventually("the broadcast catalog", || {
		window.updates().into_iter().find_map(|u| match u {
			Update::Plugins { catalog, .. } => Some(catalog),
			_ => None,
		})
	});
	assert_eq!(told, catalog);
}

/// A window plugin checking `tern.chrome.widget`'s refusals, then offering
/// `trend` twice (the second replaces the first in place), `gone` (taken
/// back) and `wrong`, whose render returns a number as its text.
const PROBE_WINDOW: &str = r#"
local tern = require("tern")
local function refused(id, spec, why)
	local ok, err = pcall(tern.chrome.widget, id, spec)
	assert(not ok and string.find(tostring(err), why, 1, true), tostring(err))
end
local function none() return nil end
refused("Bad", { name = "x", render = none }, "bad id")
refused("x", { render = none }, "no name")
refused("x", { name = "x" }, "no render function")
refused("x", { name = "x", styles = { "pie" }, render = none }, "unknown style `pie`")
refused("x", { name = "x", icon = "no-such-icon", render = none }, "unknown icon")
tern.chrome.widget("trend", { name = "First", render = none })
tern.chrome.widget("gone", { name = "Gone", render = none })
tern.chrome.widget("wrong", { name = "Wrong", render = function() return { text = 42 } end })
tern.chrome.widget("gone", nil)
tern.chrome.widget("trend", {
	name = "Trend",
	styles = { "graph", "text", "graph" },
	render = function(pane)
		local series = {}
		for i = 1, 130 do
			series[i] = (i - 1) / 100
		end
		return { text = pane and pane.cwd or "idle", series = series, value = 0 / 0 }
	end,
})
"#;

#[test]
fn window_plugins_offer_widgets_that_render_for_the_bar() {
	use tern::{
		plugins::{self, WidgetDecl},
		session::Session,
		settings::Settings,
		view::Tern,
		widgets::Style,
	};

	let dir = tempfile::tempdir().expect("a plugins directory");
	let fixture = checkout::crate_dir().join("../tern-plugins/fixtures/hello");
	copy_dir(&fixture, &dir.path().join("hello"));
	let probe = dir.path().join("probe");
	std::fs::create_dir_all(&probe).expect("the probe's directory");
	let manifest = r#"
schema = 1
id = "probe"
name = "Probe"
version = "1"
window = "window.luau"
"#;
	std::fs::write(probe.join("plugin.toml"), manifest).expect("a manifest");
	std::fs::write(probe.join("window.luau"), PROBE_WINDOW).expect("a window entry");
	plugins::use_dir(dir.path().to_path_buf());
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	plugins::reload(&mut app);

	let decl = |plugin: &str, name: &str, id: &str, title: &str, styles: &[Style]| WidgetDecl {
		plugin:      plugin.to_owned(),
		plugin_name: name.to_owned(),
		id:          id.to_owned(),
		name:        title.to_owned(),
		description: String::new(),
		icon:        None,
		styles:      styles.to_vec(),
	};
	let wave = tern_surface::icons::package_key(
		"hello",
		"wave",
		include_str!("../../tern-plugins/fixtures/hello/icons/wave.svg"),
	);
	assert!(tern_surface::icons::resolve(&wave).is_some(), "the window draws the package's icon");
	assert_eq!(app.plugins.widgets(), [
		WidgetDecl {
			description: String::from("Says hello to the focused pane"),
			icon: Some(wave),
			..decl("hello", "Hello", "greeting", "Greeting", &[Style::Bar, Style::Text])
		},
		decl("probe", "Probe", "trend", "Trend", &[Style::Graph, Style::Text]),
		decl("probe", "Probe", "wrong", "Wrong", &[Style::Text]),
	]);

	let greeting = app
		.plugins
		.widget("hello", "greeting", None)
		.expect("the greeting renders");
	assert_eq!(greeting.text, "Hello, nobody", "no pane is focused");
	assert_eq!(greeting.value, Some(1.0), "1.5 clamps to a full bar");
	assert_eq!(greeting.command.as_deref(), Some("plugin.hello.say_hi"));
	assert_eq!(greeting.tone.as_deref(), Some("accent"));

	let trend = app
		.plugins
		.widget("probe", "trend", None)
		.expect("the trend renders");
	assert_eq!(trend.value, None, "NaN is no value");
	assert_eq!(trend.series.len(), 120, "the newest 120 samples stay");
	assert_eq!(trend.series[0], 0.1, "the oldest kept is the 11th");
	assert_eq!(trend.series[119], 1.0, "1.29 clamps");

	assert_eq!(app.plugins.widget("probe", "gone", None), None, "taken back");
	assert_eq!(app.plugins.widget("probe", "wrong", None), None, "a number is no text");
	assert_eq!(app.plugins.widget("probe", "wrong", None), None, "the failure is cached");
	plugins::poll(&mut app);
	let shown: Vec<String> = app
		.ui
		.query_all(".toast")
		.unwrap()
		.into_iter()
		.map(|t| app.ui.text_content(t))
		.collect();
	assert!(
		shown
			.iter()
			.any(|t| t.contains("Plugin Probe: widget wrong failed")),
		"the failure toasts: {shown:?}"
	);
}
