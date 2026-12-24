use stencil_term::Layout;

use super::*;
/// The daemon's frames and remoting's (`stencil_net::frame`) are two
/// copies by design (this one also serves wasm); their bytes agree.
#[cfg(native)]
#[test]
fn daemon_and_remoting_frames_share_their_length_prefix() {
	for len in [0, 1, 65_536, u32::MAX as usize] {
		assert_eq!(
			frame_prefix(len).expect("fits"),
			stencil_net::frame::prefix(len).expect("fits"),
			"{len}"
		);
	}
	#[cfg(target_pointer_width = "64")]
	assert!(frame_prefix(u32::MAX as usize + 1).is_err());
}

#[cfg(native)]
#[tokio::test]
async fn asynchronous_frames_match_the_synchronous_format() {
	let payload = b"\0binary payload\n";
	let encoded = frame(payload).expect("frame");
	let (mut writer, mut reader) = tokio::io::duplex(1);
	let (written, read) =
		tokio::join!(write_frame_async(&mut writer, &encoded), read_frame_async(&mut reader),);
	written.expect("write");
	assert_eq!(read.expect("read"), payload);
	assert_eq!(read_frame(&mut encoded.as_ref()).expect("sync read"), payload);
}

#[cfg(native)]
#[tokio::test]
async fn asynchronous_frames_reject_oversized_and_truncated_payloads() {
	let oversized = u32::try_from(MAX_FRAME + 1).expect("length").to_le_bytes();
	assert_eq!(
		read_frame_async(&mut oversized.as_slice())
			.await
			.expect_err("too large")
			.kind(),
		io::ErrorKind::InvalidData,
	);
	let truncated = b"\x03\0\0\0ab";
	assert_eq!(
		read_frame_async(&mut truncated.as_slice())
			.await
			.expect_err("truncated")
			.kind(),
		io::ErrorKind::UnexpectedEof,
	);
}

/// A chain of two hops, as the network service builds one.
fn chain() -> Identity {
	Identity::chain(
		vec![Hop::new("me", Method::Local, "", "laptop", "me")],
		Hop::new("me@github", Method::Tailscale, "100.64.0.2", "server", "root"),
	)
}

/// A theme with every optional color set or cleared.
fn theme() -> Theme {
	let mut theme = Theme::default();
	theme.palette[3] = Rgb8([1, 2, 3]);
	theme.palette[255] = Rgb8([255, 254, 253]);
	theme.background = Rgb8([9, 9, 9]);
	theme.foreground = Rgb8([0xff, 0, 0x80]);
	theme.cursor = Some(Rgb8([4, 5, 6]));
	theme.cursor_text = None;
	theme.selection_foreground = None;
	theme.selection_background = Some(Rgb8([0, 0, 0]));
	theme
}

#[test]
fn every_message_round_trips_through_a_frame() {
	let chain = chain();
	let hello = |identity, kind, window: &str| Request::Hello {
		version: VERSION,
		identity,
		kind,
		window: window.to_owned(),
		fresh: false,
		every: false,
	};
	let requests = vec![
		hello(None, ClientKind::Window, ""),
		hello(None, ClientKind::Window, "2"),
		Request::Hello {
			version:  VERSION,
			identity: None,
			kind:     ClientKind::Window,
			window:   String::new(),
			fresh:    true,
			every:    false,
		},
		Request::Hello {
			version:  VERSION,
			identity: Some(chain.clone()),
			kind:     ClientKind::Window,
			window:   String::new(),
			fresh:    false,
			every:    true,
		},
		hello(Some(chain.clone()), ClientKind::Cli, ""),
		hello(Some(chain.clone()), ClientKind::Cli, "3"),
		hello(None, ClientKind::Remote, ""),
		hello(None, ClientKind::Remote, "ü"),
		Request::Spawn(Spawn {
			pane:      7,
			cwd:       String::from("/tmp/ü"),
			program:   String::from("/bin/zsh"),
			args:      vec![String::from("-l"), String::from("-c"), String::from("claude")],
			cols:      80,
			rows:      24,
			theme:     Some(Box::new(theme())),
			keep_open: true,
			prompt:    None,
			plugin:    None,
			limits:    Some(TabLimits {
				tab:    5,
				limits: Limits { cpus: NonZeroU16::new(3), memory_mib: NonZeroU32::new(4096) },
			}),
			reopens:   None,
		}),
		Request::Spawn(Spawn {
			pane:      8,
			cwd:       String::from("~"),
			program:   String::new(),
			args:      Vec::new(),
			cols:      80,
			rows:      24,
			theme:     None,
			keep_open: false,
			prompt:    Some(PromptStyle::Imported),
			plugin:    Some(PluginLaunch {
				kind:  String::from("weather.forecast"),
				args:  vec![String::from("Oslo ü")],
				state: Some(String::from("{\"n\":1}")),
			}),
			limits:    Some(TabLimits {
				tab:    6,
				limits: Limits { cpus: None, memory_mib: NonZeroU32::new(512) },
			}),
			reopens:   None,
		}),
		Request::Spawn(Spawn {
			pane:      9,
			cwd:       String::from("~"),
			program:   String::new(),
			args:      Vec::new(),
			cols:      80,
			rows:      24,
			theme:     Some(Box::default()),
			keep_open: false,
			prompt:    Some(PromptStyle::Starship),
			plugin:    Some(PluginLaunch::default()),
			limits:    None,
			reopens:   None,
		}),
		Request::Input { pane: 7, bytes: Bytes::from_static(b"ls\r\x1b[A") },
		Request::Resize { pane: 7, cols: 120, rows: 40, width: 960, height: 640 },
		Request::Kill { pane: 7 },
		Request::Clear { pane: 7 },
		Request::Scrollback { lines: 200_000 },
		Request::Lenses { off: vec![String::from("git.log"), String::from("files.ls")] },
		Request::Lenses { off: Vec::new() },
		Request::NativePrompt(false),
		Request::NativePrompt(true),
		Request::HostSettings { patch: None },
		Request::HostSettings { patch: Some(String::new()) },
		Request::HostSettings { patch: Some(String::from("{\"shell\":\"fish\"}")) },
		Request::ViewerSettings(String::from("{\"font_size\":14}")),
		Request::CapCall {
			ticket: 3,
			plugin: String::from("k8s"),
			entry:  String::from("main"),
			pane:   9,
			query:  String::from("{\"files_list\":\"\"}"),
		},
		Request::Layout(String::from("{\"spaces\":[]}")),
		Request::SwapLayout { id: 3, base: 0, json: String::from("{\"spaces\":[]}") },
		Request::SwapLayout { id: u64::MAX, base: u64::MAX, json: String::from("{}") },
		Request::Theme(Box::new(theme())),
		Request::Theme(Box::default()),
		Request::Focus,
		Request::CloseWindow,
		Request::FollowViewers,
		Request::Viewed,
		Request::Stop,
		Request::Upgrade {
			id:       4,
			exe:      String::from("/Applications/Tern.app/Contents/MacOS/tern"),
			handover: Handover::InPlace,
		},
		Request::Upgrade {
			id:       5,
			exe:      String::from("tern"),
			handover: Handover::Successor,
		},
		Request::ListDir {
			id:        3,
			path:      String::from("~/src"),
			depth:     Depth::Tree,
			dirs_only: true,
		},
		Request::ListDir {
			id:        4,
			path:      String::from("/"),
			depth:     Depth::Children { hidden: true },
			dirs_only: false,
		},
		Request::ListDir {
			id:        5,
			path:      String::from("/"),
			depth:     Depth::Children { hidden: false },
			dirs_only: false,
		},
		Request::CancelList { id: 3 },
		Request::Whoami { pane: 7 },
		Request::Surfaces {
			enabled:       true,
			dark:          false,
			reduce_motion: true,
			lenses:        false,
			complete:      true,
			hour12:        false,
			fold_lines:    None,
			no_tray:       true,
			keep_commands: false,
		},
		Request::Surfaces {
			enabled:       false,
			dark:          true,
			reduce_motion: false,
			lenses:        true,
			complete:      false,
			hour12:        true,
			fold_lines:    NonZeroU32::new(5_000),
			no_tray:       false,
			keep_commands: true,
		},
		Request::SetKeepOpen { pane: 7, on: true },
		Request::SetKeepOpen { pane: 7, on: false },
		Request::Inspect { id: 1 },
		Request::Process { id: 2, pane: 7 },
		Request::Put {
			id:     9,
			path:   "~/cloud.bundle".into(),
			offset: 0,
			bytes:  Bytes::from_static(b"PACK"),
			done:   false,
			mode:   None,
		},
		Request::Put {
			id:     10,
			path:   "/tmp/x".into(),
			offset: 4,
			bytes:  Bytes::new(),
			done:   true,
			mode:   Some(0o755),
		},
		Request::Capture {
			id:         3,
			pane:       7,
			format:     CaptureFormat::Text,
			scrollback: false,
			surfaces:   false,
		},
		Request::Capture {
			id:         4,
			pane:       7,
			format:     CaptureFormat::Html,
			scrollback: true,
			surfaces:   true,
		},
		Request::Capture {
			id:         5,
			pane:       7,
			format:     CaptureFormat::Ansi,
			scrollback: false,
			surfaces:   true,
		},
		Request::Key { pane: 7, key: String::from("Up"), mods: Mods::CTRL | Mods::SHIFT },
		Request::Key { pane: 7, key: String::from("ü"), mods: Mods::EMPTY },
		Request::Mouse {
			pane:   7,
			action: MouseAction::Press,
			button: Some(MouseButton::Button11),
			col:    3,
			row:    500,
			mods:   Mods::ALT,
		},
		Request::Mouse {
			pane:   7,
			action: MouseAction::Motion,
			button: None,
			col:    0,
			row:    0,
			mods:   Mods::EMPTY,
		},
		Request::Mouse {
			pane:   7,
			action: MouseAction::Release,
			button: Some(MouseButton::Left),
			col:    1,
			row:    2,
			mods:   Mods::EMPTY,
		},
		Request::Paste { pane: 7, text: String::from("a\nb ü"), flavors: Vec::new() },
		Request::Paste {
			pane:    7,
			text:    String::new(),
			flavors: vec![(String::from("image/png"), Bytes::from_static(b"\x89PNG"))],
		},
		Request::Subscribe { events: Events::ALL },
		Request::Subscribe { events: Events::PANE_EXITED.with(Events::BELL) },
		Request::Subscribe { events: Events::NONE },
		Request::Wait { id: 6, pane: 7, until: Until::Exit },
		Request::Wait { id: 7, pane: 7, until: Until::Prompt },
		Request::Wait { id: 8, pane: 7, until: Until::Idle(250) },
		Request::Browser { id: u64::MAX, json: String::from("{\"op\":\"state\",\"ü\":1}") },
		Request::BrowserAnswer { call: 3, json: String::from("{\"ok\":{}}") },
		Request::Browsers,
		Request::PluginReload { id: 5, plugin: String::new() },
		Request::PluginReload { id: 6, plugin: String::from("hello") },
		Request::PluginLocale(stencil_i18n::Locale::AR_XB),
		Request::BlockEvent { pane: 7, block: u32::MAX, event: String::from("{\"click\":\"ü\"}") },
		Request::Open { id: 6, request: String::from("{\"target\":\"https://x\"}") },
		Request::OpenAnswer { call: 2, reply: String::from("{\"opened\":true}") },
		Request::Opens,
		Request::Control { id: 4, line: String::from("tree ü") },
		Request::ControlAnswer { call: 5, reply: String::from("{\"ok\":true}") },
		Request::Controls,
		Request::Restart { id: 3 },
		Request::Relaunches,
		Request::Blobs { pane: 7, ids: vec![String::from("ab12"), String::new()] },
		Request::Blobs { pane: 7, ids: Vec::new() },
		Request::TmuxWindow { pane: 7, window: 3 },
		Request::TmuxPane { pane: 9 },
		Request::HistoryPage {
			pane:       7,
			before:     1 << 40,
			max:        1 << 18,
			generation: 3,
			request:    5,
		},
		Request::Checkout { pane: 7, shown: true },
		Request::Checkout { pane: u64::MAX, shown: false },
		Request::Attention { on: true },
		Request::Attention { on: false },
		Request::Shutdown { id: 6, confirmed: false },
		Request::Shutdown { id: 6, confirmed: true },
		Request::Show { id: 7, what: Show::Front },
		Request::Show { id: 8, what: Show::Toggle },
		Request::Show { id: 9, what: Show::Pane(u64::MAX) },
		Request::Show { id: 10, what: Show::NewWindow },
		Request::Show { id: 11, what: Show::Window(String::new()) },
		Request::Show { id: 12, what: Show::Window(String::from("ü2")) },
		Request::Show { id: 13, what: Show::Settings },
		Request::Show { id: 14, what: Show::Pairing },
		Request::Show { id: 15, what: Show::Quick },
		hello(None, ClientKind::Tray, ""),
		Request::PushGrant {
			id:    u64::MAX,
			grant: PushGrant {
				gateway:  String::from("https://push.stencil.so"),
				grant:    String::from("EBESExQVFhcYGRobHB0eHw"),
				secret:   String::from("ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8"),
				key:      std::array::from_fn(|i| u8::try_from(255 - i).expect("a byte")),
				device:   String::from("Zoë’s iPhone"),
				needs:    true,
				turns:    false,
				activity: true,
			},
		},
		Request::PushRevoke { grant: String::from("EBESExQVFhcYGRobHB0eHw") },
		Request::Presence { active: true },
		Request::Presence { active: false },
		Request::SharedHosts,
		Request::WidgetAction {
			plugin: String::from("dev"),
			widget: String::from("servers"),
			row:    String::from("web ü"),
			act:    String::from("stop"),
			value:  None,
		},
		Request::WidgetAction {
			plugin: String::from("yayhii"),
			widget: String::from("now"),
			row:    String::from("volume"),
			act:    String::from("change"),
			value:  Some(0.0),
		},
		Request::WidgetAction {
			plugin: String::from("yayhii"),
			widget: String::from("now"),
			row:    String::from("volume"),
			act:    String::from("change"),
			value:  Some(0.35),
		},
		Request::PluginMessage {
			ticket: u64::MAX,
			plugin: String::from("fleet"),
			data:   String::from("{\"run\":[\"uptime\"],\"note\":\"ü\"}"),
		},
		Request::PaneSave { id: 4, pane: u64::MAX },
		Request::PaneCredit { pane: 4, bytes: 1 << 20 },
		Request::Record { pane: 4, action: RecordAction::Start { title: String::from("cargo ü") } },
		Request::Record { pane: 4, action: RecordAction::Pause },
		Request::Record { pane: 4, action: RecordAction::Resume },
		Request::Record { pane: 4, action: RecordAction::Stop },
		Request::Record { pane: 4, action: RecordAction::Discard },
		Request::LiveAudio,
		Request::LiveReply {
			pane:  4,
			call:  String::from("call-ü"),
			op:    LiveOp::Offer,
			sdp:   Some(String::from("v=0\r\n")),
			error: None,
		},
		Request::LiveReply {
			pane:  4,
			call:  String::from("c"),
			op:    LiveOp::Mute,
			sdp:   None,
			error: Some(String::from("no microphone")),
		},
		Request::LiveReply {
			pane:  4,
			call:  String::new(),
			op:    LiveOp::Close,
			sdp:   None,
			error: None,
		},
		Request::LiveEvent {
			pane:  4,
			call:  String::from("c"),
			event: LiveEvent::Levels { input: 0.25, output: 1.0 },
		},
		Request::LiveEvent {
			pane:  4,
			call:  String::from("c"),
			event: LiveEvent::Ended { error: Some(String::from("ICE failed")) },
		},
		Request::LiveEvent {
			pane:  4,
			call:  String::from("c"),
			event: LiveEvent::Ended { error: None },
		},
	];
	for message in requests {
		let mut stream = Vec::new();
		write_frame(&mut stream, &message.frame().expect("frame")).expect("write");
		let payload = read_frame(&mut stream.as_slice()).expect("read");
		assert_eq!(message.closes_screen(), None);
		assert_eq!(Request::decode(Bytes::from(payload)), Ok(message));
	}
	let replies = vec![
		Reply::Welcome {
			ids:      1 << 32,
			layout:   Some(String::from("{}")),
			panes:    3,
			identity: chain.clone(),
			conn:     u64::MAX,
			build:    Some(String::from("abcdef0123")),
			version:  VERSION,
			plugins:  Some(String::from("{\"blocks\":[]}")),
			window:   Some(String::from("2")),
			room:     Some(Room { cpus: 16, memory_mib: 131_072 }),
		},
		Reply::Welcome {
			ids:      1,
			layout:   None,
			panes:    0,
			identity: Identity::local(),
			conn:     1,
			build:    None,
			version:  0,
			plugins:  None,
			window:   None,
			room:     None,
		},
		Reply::Snapshot {
			pane:       2,
			cols:       80,
			rows:       24,
			exited:     Some(-1),
			keep_open:  true,
			screen:     Bytes::from_static(b"\x1b[1;1Hx"),
			instance:   5,
			restart_id: 9,
		},
		Reply::Snapshot {
			pane:       2,
			cols:       80,
			rows:       24,
			exited:     None,
			keep_open:  false,
			screen:     Bytes::new(),
			instance:   0,
			restart_id: 0,
		},
		Reply::History {
			pane:       2,
			cols:       80,
			bytes:      Bytes::from_static(b"old\r\n"),
			top:        1 << 40,
			more:       true,
			generation: 3,
			request:    5,
		},
		Reply::Output {
			pane:   2,
			bytes:  Bytes::from(vec![0, 255, 27]),
			seq:    u64::MAX,
			credit: 1024,
		},
		Reply::Panes { epoch: 1 << 50, panes: vec![2, 9] },
		Reply::HostSettings {
			settings: String::from("{\"shell\":\"fish\"}"),
			error:    String::new(),
		},
		Reply::HostSettings {
			settings: String::from("{}"),
			error:    String::from("`font_size` is not a host preference"),
		},
		Reply::TmuxCc { pane: 4, view: String::from("{\"windows\":[]}") },
		Reply::TmuxCc { pane: 4, view: String::new() },
		Reply::CapAnswer { ticket: 3, ok: true, value: String::from("{\"entries\":[]}") },
		Reply::CapAnswer {
			ticket: 4,
			ok:     false,
			value:  String::from("files is not approved on this host"),
		},
		Reply::PluginAnswer { ticket: 5, ok: true, value: String::from("{\"status\":0}") },
		Reply::PluginAnswer {
			ticket: 6,
			ok:     false,
			value:  String::from("plugin fleet has no `message` handler on this host"),
		},
		Reply::PushGrant { id: 9, error: None },
		Reply::PushGrant { id: 9, error: Some(String::from("only a paired phone may")) },
		Reply::PaneSaved {
			id:        4,
			cols:      80,
			rows:      24,
			exited:    Some(-1),
			keep_open: true,
			screen:    Bytes::from_static(b"\x0a\x00"),
			history:   Bytes::new(),
		},
		Reply::Recording { pane: 4, state: None },
		Reply::Recording {
			pane:  4,
			state: Some(RecordState { phase: RecordPhase::Recording, elapsed_ms: 1_500 }),
		},
		Reply::Recording {
			pane:  4,
			state: Some(RecordState { phase: RecordPhase::Paused, elapsed_ms: 9 }),
		},
		Reply::Recording {
			pane:  4,
			state: Some(RecordState { phase: RecordPhase::Full, elapsed_ms: 0 }),
		},
		Reply::Recorded { pane: 4, cast: Bytes::from_static(b"\x1f\x8b"), error: None },
		Reply::Recorded { pane: 4, cast: Bytes::new(), error: Some(String::from("no such pane")) },
		Reply::Viewers(Viewers {
			keeping: vec![String::new(), String::from("can@laptop")],
			losing:  vec![String::from("phone")],
		}),
		Reply::LiveCall { pane: 4, call: String::from("c"), ask: LiveAsk::Offer },
		Reply::LiveCall {
			pane: 4,
			call: String::from("c"),
			ask:  LiveAsk::Answer { sdp: String::from("v=0\r\n") },
		},
		Reply::LiveCall { pane: 4, call: String::from("c"), ask: LiveAsk::Mute { muted: true } },
		Reply::LiveCall { pane: 4, call: String::from("c"), ask: LiveAsk::Mute { muted: false } },
		Reply::LiveCall { pane: 4, call: String::from("c"), ask: LiveAsk::Close },
		Reply::SharedHosts(Vec::new()),
		Reply::SharedHosts(vec![
			SharedHost { address: String::from("me@devbox:8376"), name: None },
			SharedHost {
				address: String::from("root@ci.lan:9000"),
				name:    Some(String::from("Build box")),
			},
		]),
		Reply::Attention(Summary::default()),
		Reply::Attention(Summary {
			panes:    vec![
				PaneSummary {
					pane:     2,
					window:   String::new(),
					label:    String::from("omp"),
					program:  String::from("/bin/zsh"),
					cwd:      String::from("/home/a/ü"),
					state:    AttentionState::Waiting,
					message:  String::from("Allow edit?"),
					state_ms: 1 << 40,
					approval: Some(Approval {
						surface: String::from("main"),
						node:    String::from("tool-7"),
						scopes:  true,
					}),
					shown:    true,
				},
				PaneSummary {
					pane:     9,
					window:   String::from("2"),
					label:    String::new(),
					program:  String::new(),
					cwd:      String::new(),
					state:    AttentionState::Idle,
					message:  String::new(),
					state_ms: 0,
					approval: None,
					shown:    false,
				},
				PaneSummary {
					pane:     10,
					window:   String::from("2"),
					label:    String::from("build"),
					program:  String::from("make"),
					cwd:      String::from("/src"),
					state:    AttentionState::Failed,
					message:  String::new(),
					state_ms: 12,
					approval: Some(Approval {
						surface: String::new(),
						node:    String::new(),
						scopes:  false,
					}),
					shown:    false,
				},
			],
			running:  3,
			working:  1,
			waiting:  u32::MAX,
			attached: vec![String::new(), String::from("2")],
			kept:     vec![String::from("3")],
			clients:  vec![
				ClientSummary {
					conn:    1,
					kind:    ClientKind::Window,
					window:  String::new(),
					focused: true,
					label:   None,
				},
				ClientSummary {
					conn:    u64::MAX,
					kind:    ClientKind::Remote,
					window:  String::from("2"),
					focused: false,
					label:   Some(String::from("alice@github via tailscale from laptop")),
				},
			],
			outdated: true,
		}),
		Reply::Attention(Summary {
			panes: [AttentionState::Working, AttentionState::Finished]
				.into_iter()
				.map(|state| PaneSummary {
					pane: 1,
					window: String::new(),
					label: String::new(),
					program: String::new(),
					cwd: String::new(),
					state,
					message: String::new(),
					state_ms: 0,
					approval: None,
					shown: false,
				})
				.collect(),
			..Summary::default()
		}),
		Reply::Synced {
			pane:       2,
			seq:        7,
			lines:      1 << 33,
			replayed:   false,
			gone:       false,
			generation: 1 << 45,
			child_pid:  Some(12345),
		},
		Reply::Synced {
			pane:       9,
			seq:        0,
			lines:      0,
			replayed:   true,
			gone:       true,
			generation: 0,
			child_pid:  None,
		},
		Reply::Blob {
			pane:  2,
			id:    String::from("ab").repeat(32),
			mime:  String::from("image/png"),
			bytes: Bytes::from(vec![0x89, b'P', b'N', b'G', 0, 255]),
		},
		Reply::Image {
			pane:    2,
			serial:  u64::MAX,
			command: Bytes::from_static(b"a=T,f=24,s=2,v=1,i=7,m=1"),
			width:   2,
			height:  1,
			opaque:  true,
			pixels:  Bytes::from(vec![255, 0, 0, 255, 0, 0, 255, 255]),
		},
		Reply::Image {
			pane:    2,
			serial:  0,
			command: Bytes::new(),
			width:   0,
			height:  0,
			opaque:  false,
			pixels:  Bytes::new(),
		},
		Reply::Exited { pane: 2, status: 130 },
		Reply::Layout { json: String::from("{}"), revision: 0 },
		Reply::Layout { json: String::from("{\"spaces\":[]}"), revision: 7 },
		Reply::Failed {
			pane:       2,
			error:      String::from("no such file"),
			terminal:   false,
			restart_id: 0,
		},
		Reply::Failed {
			pane:       2,
			error:      String::from("block removed"),
			terminal:   true,
			restart_id: 11,
		},
		Reply::Dir {
			id:      3,
			root:    String::from("/home/me/src"),
			entries: vec![Entry { rel: String::from("a/b"), dir: true }, Entry {
				rel: String::from("ü.txt"),
				dir: false,
			}],
			done:    false,
			error:   None,
		},
		Reply::Dir {
			id:      4,
			root:    String::from("/nope"),
			entries: Vec::new(),
			done:    true,
			error:   Some(String::from("not a directory")),
		},
		Reply::Identity(chain.clone()),
		Reply::KeepOpen { pane: 2, on: true },
		Reply::PasswordInput { pane: 2, on: true },
		Reply::PasswordInput { pane: 2, on: false },
		Reply::Tmux { pane: 2, view: None },
		Reply::Tmux {
			pane: 2,
			view: Some(TmuxView {
				session:     String::from("main"),
				windows:     vec![TmuxWindow {
					id:     4,
					index:  1,
					name:   String::from("omp"),
					active: true,
					flags:  String::from("*Z"),
				}],
				cols:        120,
				rows:        40,
				status_rows: 1,
				status_top:  false,
				overlays:    vec![TmuxOverlay {
					pane:   9,
					col:    61,
					row:    0,
					cols:   59,
					rows:   39,
					active: true,
				}],
				mirrors:     vec![9, 12],
			}),
		},
		Reply::Inspect {
			id:      1,
			inspect: Inspect {
				layout:   Some(String::from("{\"spaces\":[]}")),
				panes:    vec![PaneInfo {
					pane:             2,
					program:          String::from("/bin/zsh"),
					args:             vec![String::from("-l")],
					cwd:              String::from("/tmp/ü"),
					cols:             80,
					rows:             24,
					width:            640,
					height:           480,
					exited:           Some(3),
					identity:         chain.clone(),
					keep_open:        true,
					title:            String::from("vim ü"),
					followed:         true,
					omp_session_file: Some(String::from("/tmp/s ü.jsonl")),
					quiet_ms:         1_500,
					working:          true,
					hibernated:       true,
					keep_awake:       true,
					can_sleep:        true,
					settled:          true,
				}],
				clients:  vec![
					ClientInfo {
						conn:     1,
						identity: Identity::local(),
						kind:     ClientKind::Window,
						since:    1_700_000_000_000,
						window:   Some(String::new()),
						controls: true,
					},
					ClientInfo {
						conn:     2,
						identity: chain.clone(),
						kind:     ClientKind::Remote,
						since:    0,
						window:   Some(String::from("2")),
						controls: false,
					},
				],
				revision: 41,
			},
		},
		Reply::Inspect {
			id:      2,
			inspect: Inspect { layout: None, panes: vec![], clients: vec![], revision: 0 },
		},
		Reply::LayoutSwapped { id: 3, swapped: true, revision: 42 },
		Reply::LayoutSwapped { id: 4, swapped: false, revision: u64::MAX },
		Reply::Put { id: 9 },
		Reply::Process {
			id:      3,
			process: ProcessInfo {
				pane:       2,
				child:      Some(Proc {
					pid:  100,
					name: String::from("zsh"),
					argv: vec![String::from("-zsh")],
					cwd:  Some(String::from("/home/me")),
				}),
				group:      Some(200),
				foreground: Some(Proc {
					pid:  200,
					name: String::from("sleep"),
					argv: vec![String::from("sleep"), String::from("30")],
					cwd:  None,
				}),
			},
		},
		Reply::Process {
			id:      4,
			process: ProcessInfo {
				pane:       2,
				child:      None,
				group:      None,
				foreground: None,
			},
		},
		Reply::Capture { id: 5, text: String::from("<pre>ü</pre>\n") },
		Reply::Waited { id: 6, status: Some(-9) },
		Reply::Waited { id: 7, status: None },
		Reply::Error { id: 8, error: String::from("no such pane") },
		Reply::Event(Event::ClientConnected(ClientInfo {
			conn:     3,
			identity: chain.clone(),
			kind:     ClientKind::Cli,
			since:    9,
			window:   Some(String::from("2")),
			controls: false,
		})),
		Reply::Event(Event::ClientLeft(ClientInfo {
			conn:     3,
			identity: chain,
			kind:     ClientKind::Cli,
			since:    9,
			window:   None,
			controls: false,
		})),
		Reply::Event(Event::PaneSpawned { pane: 2, by: 3 }),
		Reply::Event(Event::PaneResized { pane: 2, cols: 100, rows: 30 }),
		Reply::Event(Event::PaneClosed { pane: 2, by: 3 }),
		Reply::Event(Event::PaneExited { pane: 2, status: 1 }),
		Reply::Event(Event::LayoutChanged { by: 3 }),
		Reply::Event(Event::TitleChanged { pane: 2, title: String::from("ü") }),
		Reply::Event(Event::CwdChanged { pane: 2, cwd: String::new(), followed: false }),
		Reply::Event(Event::CwdChanged {
			pane:     2,
			cwd:      String::from("/srv"),
			followed: true,
		}),
		Reply::Event(Event::Bell { pane: 2 }),
		Reply::Browser { id: 9, json: String::from("{\"ok\":{}}") },
		Reply::BrowserCall { call: 1, json: String::new() },
		Reply::Plugins {
			id:      0,
			catalog: String::from("{\"blocks\":[\"ü\"]}"),
			plugin:  String::new(),
		},
		Reply::Plugins { id: 4, catalog: String::new(), plugin: String::from("hello") },
		Reply::LensView { pane: 2, block: 3, view: Some(String::from("{\"kind\":\"text\"}")) },
		Reply::LensView { pane: 2, block: 0, view: None },
		Reply::Effects { effects: String::from("[{\"copy\":\"ü\"}]") },
		Reply::Widgets { widgets: String::from("[{\"plugin\":\"ü\"}]") },
		Reply::OpenCall { call: 7, request: String::from("{\"target\":\"a\"}") },
		Reply::Open { id: 6, reply: String::from("{\"unrouted\":true}") },
		Reply::ControlCall { call: 8, line: String::from("click #ü") },
		Reply::Control { id: 4, reply: String::from("{\"ok\":false,\"error\":\"x\"}") },
		Reply::Relaunch,
		Reply::Restart { id: 5, windows: 2, failed: 1, kept: None },
		Reply::Restart { id: 5, windows: 0, failed: 0, kept: Some(String::from("ü")) },
		Reply::RestartFailed { error: String::from("cannot start ü") },
		Reply::Shutdown { id: 6, outcome: Stop::Stopping { programs: 4, working: 2 } },
		Reply::Shutdown { id: 6, outcome: Stop::Stopping { programs: 0, working: 0 } },
		Reply::Shutdown { id: 6, outcome: Stop::Confirm { programs: u32::MAX, working: 1 } },
		Reply::Shutdown { id: 6, outcome: Stop::Refused { reason: String::from("ü") } },
		Reply::Quit,
		Reply::Show(Show::Front),
		Reply::Show(Show::Toggle),
		Reply::Show(Show::Pane(7)),
		Reply::Show(Show::NewWindow),
		Reply::Show(Show::Window(String::from("ü2"))),
		Reply::Show(Show::Settings),
		Reply::Show(Show::Pairing),
		Reply::Show(Show::Quick),
		Reply::Shown { id: 7, window: true },
		Reply::Shown { id: 8, window: false },
		Reply::Attention(Summary { outdated: true, ..Summary::default() }),
	];
	for message in replies {
		let route = match &message {
			Reply::History { pane, .. } => Some(Route::History(*pane)),
			Reply::Snapshot { pane, .. }
			| Reply::Blob { pane, .. }
			| Reply::Image { pane, .. }
			| Reply::Output { pane, .. }
			| Reply::Exited { pane, .. }
			| Reply::Failed { pane, .. }
			| Reply::KeepOpen { pane, .. }
			| Reply::PasswordInput { pane, .. }
			| Reply::Tmux { pane, .. }
			| Reply::LensView { pane, .. }
			| Reply::Synced { pane, .. } => Some(Route::Pane(*pane)),
			_ => None,
		};
		assert_eq!(message.route(), route, "routing {message:?}");
		assert_eq!(Reply::decode(Bytes::from(message.encode())), Ok(message));
	}
}

#[test]
fn a_hello_written_by_hand_as_raw_protobuf_decodes() {
	// A script (omp) writes its hello without this crate: field 1 (the
	// hello message) holding version 12 (field 1) and kind CLI (field 3).
	let hello = Bytes::from_static(&[0x0a, 0x04, 0x08, 0x0c, 0x18, 0x02]);
	assert_eq!(
		Request::decode(hello),
		Ok(Request::Hello {
			version:  12,
			identity: None,
			kind:     ClientKind::Cli,
			window:   String::new(),
			fresh:    false,
			every:    false,
		})
	);
}

#[test]
fn files_tree_messages_round_trip_with_their_session_and_are_not_pane_scoped() {
	use std::path::PathBuf;

	use stencil_files::{
		listing::{Flags, Kind, Listing},
		ops::{Op, Outcome, UndoRecord},
		proto::{self as fs, Change, Opts, Prio},
	};
	let requests = [
		fs::Request::Open {
			root: PathBuf::from("/srv/ü"),
			opts: Opts { hidden: false, search_ignored: true, metadata: true },
		},
		fs::Request::List { dir: b"src/a b".to_vec(), prio: Prio::Prefetch },
		fs::Request::Filter { generation: 7, query: String::from("mod rs") },
		fs::Request::Op {
			id:     3,
			change: Change::Run(Op::Rename {
				from: PathBuf::from("/a/x"),
				to:   PathBuf::from("/a/y"),
			}),
		},
		fs::Request::Shown(false),
		fs::Request::Close,
	];
	for (id, request) in (u64::MAX - 10..).zip(requests) {
		let message = Request::Fs { id, request };
		assert_eq!(Request::decode(Bytes::from(message.encode())), Ok(message));
	}
	let mut listing = Listing::with_capacity(2);
	listing.push(b"src", Kind::Dir, Flags::default());
	listing.push(b".env", Kind::File, Flags(Flags::HIDDEN | Flags::IGNORED));
	let events = [
		fs::Event::Opened {
			root:  PathBuf::from("/home/me"),
			repo:  Some(PathBuf::from("/home/me")),
			error: None,
		},
		fs::Event::Opened {
			root:  PathBuf::from("/x"),
			repo:  None,
			error: Some(String::from("gone")),
		},
		fs::Event::Listed { dir: Vec::new(), listing: listing.clone() },
		fs::Event::Delta {
			dir:     b"src".to_vec(),
			added:   listing,
			removed: vec![(b"old".to_vec(), true)],
		},
		fs::Event::OpDone {
			id:      3,
			outcome: Outcome {
				record:  Some(UndoRecord::Renamed {
					from: PathBuf::from("/a/x"),
					to:   PathBuf::from("/a/y"),
				}),
				done:    vec![PathBuf::from("/a/y")],
				errors:  Vec::new(),
				touched: vec![PathBuf::from("/a")],
			},
		},
		fs::Event::Live(false),
	];
	for (id, event) in (1..).zip(events) {
		let message = Reply::Fs { id, event };
		assert_eq!(message.route(), None, "control traffic: {message:?}");
		assert_eq!(Reply::decode(Bytes::from(message.encode())), Ok(message));
	}
	// An inner message that doesn't decode spoils the frame.
	let spoiled = pb::Reply {
		kind: Some(reply::Kind::Fs(reply::Fs { id: 1, event: Bytes::from_static(&[0xff]) })),
	};
	assert_eq!(Reply::decode(spoiled.encode_to_vec().into()), Err(DecodeError::Malformed));
}

#[test]
fn git_and_process_messages_round_trip_as_control_traffic() {
	let jsons = [String::new(), String::from("{\"Close\":null,\"ü\":1}")];
	for (id, json) in [0, u64::MAX].into_iter().zip(jsons) {
		let message = Request::Git { id, json: json.clone() };
		assert_eq!(Request::decode(Bytes::from(message.encode())), Ok(message));
		let message = Request::Procs { id, json: json.clone() };
		assert_eq!(Request::decode(Bytes::from(message.encode())), Ok(message));
		let message = Reply::Git { id, json: json.clone() };
		assert_eq!(message.route(), None);
		assert_eq!(Reply::decode(Bytes::from(message.encode())), Ok(message));
		let message = Request::Profile { id, json: json.clone() };
		assert_eq!(Request::decode(Bytes::from(message.encode())), Ok(message));
		let message = Reply::Profile { id, json: json.clone() };
		assert_eq!(message.route(), None);
		assert_eq!(Reply::decode(Bytes::from(message.encode())), Ok(message));
		let message = Reply::Procs { id, json };
		assert_eq!(message.route(), None);
		assert_eq!(Reply::decode(Bytes::from(message.encode())), Ok(message));
	}
}

#[test]
fn omp_messages_round_trip_as_control_traffic() {
	use crate::daemon::omp::{OmpFailure, OmpReply, OmpRequest};
	let requests = [
		OmpRequest::Post {
			ticket:     7,
			path:       String::from("/v1/chat/completions"),
			body:       serde_json::json!({ "model": "@smol", "messages": [] }),
			timeout_ms: 60_000,
		},
		OmpRequest::Cancel { ticket: 7 },
		OmpRequest::Agent(tern_carly::remote::Request::History),
		OmpRequest::Close,
	];
	for (id, request) in (0..).zip(requests) {
		let json = serde_json::to_string(&request).unwrap();
		assert_eq!(serde_json::from_str::<OmpRequest>(&json).unwrap(), request);
		let message = Request::Omp { id, json };
		assert_eq!(Request::decode(Bytes::from(message.encode())), Ok(message));
	}
	let results = [
		Ok(serde_json::json!({ "choices": [] })),
		Err(OmpFailure::Missing),
		Err(OmpFailure::Start(String::from("denied"))),
		Err(OmpFailure::Exited(String::from("killed"))),
		Err(OmpFailure::Failed { status: String::from("exit status: 1") }),
		Err(OmpFailure::Unread),
		Err(OmpFailure::Timeout { ms: 5 }),
		Err(OmpFailure::Status { status: 429, message: String::from("slow down") }),
		Err(OmpFailure::Lost),
		Err(OmpFailure::Refused(String::from("too many"))),
	];
	for (ticket, result) in (0..).zip(results) {
		let reply = OmpReply::Posted { ticket, result };
		let json = serde_json::to_string(&reply).unwrap();
		assert_eq!(serde_json::from_str::<OmpReply>(&json).unwrap(), reply);
		let message = Reply::Omp { id: u64::MAX, json };
		assert_eq!(message.route(), None);
		assert_eq!(Reply::decode(Bytes::from(message.encode())), Ok(message));
	}
}

#[test]
fn notebook_messages_round_trip_as_control_traffic() {
	use crate::daemon::notebook::{NotebookReply, NotebookRequest};
	let request = NotebookRequest::Attach { block: 3, nonce: 9, seq: Some(4) };
	let json = serde_json::to_string(&request).unwrap();
	let message = Request::Notebook { id: 2, json };
	assert_eq!(Request::decode(Bytes::from(message.encode())), Ok(message));
	let json = serde_json::to_string(&NotebookReply::Attached { running: None }).unwrap();
	let message = Reply::Notebook { id: u64::MAX, json };
	assert_eq!(message.route(), None);
	assert_eq!(Reply::decode(Bytes::from(message.encode())), Ok(message));
}

#[test]
fn sqlite_messages_round_trip_as_control_traffic() {
	use crate::daemon::sqlite::{SqliteReply, SqliteRequest};
	let request = SqliteRequest::Resume { nonce: 9, block: 3, seen: 4 };
	let json = serde_json::to_string(&request).unwrap();
	let message = Request::Sqlite { id: 2, json };
	assert_eq!(Request::decode(Bytes::from(message.encode())), Ok(message));
	let json = serde_json::to_string(&SqliteReply::Resumed { ticket: 5 }).unwrap();
	let message = Reply::Sqlite { id: u64::MAX, json };
	assert_eq!(message.route(), None);
	assert_eq!(Reply::decode(Bytes::from(message.encode())), Ok(message));
}

#[test]
fn screen_messages_round_trip_with_sound_on_a_separate_stream() {
	use stencil_screen::{
		Buttons, Display, Failure, FailureKind, Mods as ScreenMods, Os, Rect,
		keys::Code,
		proto::{self as screen, Cursor, Open, Tile, TileData},
	};
	let requests = [
		screen::Request::Open(Open {
			display: Some(String::from("DP-1")),
			fit:     Some([800, 600]),
			quality: screen::Quality::LOSSY,
			session: Some(std::iter::once(("WAYLAND_DISPLAY", "wayland-1")).collect()),
			audio:   NonZeroU32::new(96),
		}),
		screen::Request::Open(Open::default()),
		screen::Request::Fit(None),
		screen::Request::Audio(NonZeroU32::new(128)),
		screen::Request::Audio(None),
		screen::Request::Ack(u64::MAX),
		screen::Request::Pointer {
			x:       1.5,
			y:       -2.0,
			buttons: Buttons(5),
			mods:    ScreenMods::SHIFT,
		},
		screen::Request::Wheel {
			x:     3.0,
			y:     4.0,
			dx:    0.0,
			dy:    -1.0,
			lines: true,
			mods:  ScreenMods::NONE,
		},
		screen::Request::Key { code: Code::LEFT_META, down: true, mods: ScreenMods::META },
		screen::Request::Text(String::from("ü")),
		screen::Request::Clipboard(String::new()),
		screen::Request::Release,
		screen::Request::Close,
	];
	for (id, request) in (u64::MAX - 20..).zip(requests) {
		let closes = request == screen::Request::Close;
		let message = Request::Screen { id, request };
		assert_eq!(message.closes_screen(), closes.then_some(id), "{message:?}");
		assert_eq!(Request::decode(Bytes::from(message.encode())), Ok(message));
	}
	let display = Display {
		id:      String::from("1"),
		name:    String::from("Built-in"),
		width:   3024,
		height:  1964,
		scale:   2.0,
		primary: true,
	};
	let events = [
		screen::Event::Host {
			os:       Os::Linux,
			displays: vec![display.clone(), Display::default()],
			codecs:   vec![screen::Codec::Lossless, screen::Codec::Jpeg],
			audio:    true,
		},
		screen::Event::Started { display, width: 1512, height: 982 },
		screen::Event::Frame {
			seq:   1,
			tiles: vec![
				Tile {
					rect: Rect { x: 0, y: 0, width: 64, height: 64 },
					data: TileData::Solid(Rgb8([1, 2, 3])),
				},
				Tile {
					rect: Rect { x: 64, y: 0, width: 2, height: 1 },
					data: TileData::Lz4(vec![0, 1, 2]),
				},
				Tile {
					rect: Rect { x: 0, y: 64, width: 8, height: 8 },
					data: TileData::Jpeg(vec![0xff, 0xd8]),
				},
			],
		},
		screen::Event::Cursor(Some(Cursor {
			width:   1,
			height:  1,
			hotspot: [0, 0],
			rgba:    vec![0, 0, 0, 255],
		})),
		screen::Event::Cursor(None),
		screen::Event::CursorAt { x: 10.25, y: 0.0 },
		screen::Event::Clipboard(String::from("ü")),
		screen::Event::Input(Some(Failure::new(FailureKind::InputPermission, "Accessibility"))),
		screen::Event::Input(None),
		screen::Event::AudioStatus(Some(Failure::new(FailureKind::Unsupported, "No audio device"))),
		screen::Event::AudioStatus(None),
		screen::Event::Failed(Failure::new(FailureKind::Other, "Too many screens open")),
	];
	for (id, event) in (1..).zip(events) {
		let message = Reply::Screen { id, event };
		assert_eq!(message.route(), Some(Route::Screen(id)), "{message:?}");
		assert_eq!(Reply::decode(Bytes::from(message.encode())), Ok(message));
	}
	let audio = Reply::Screen {
		id:    1,
		event: screen::Event::Audio { seq: 42, data: vec![0xfc, 0xff, 0xfe] },
	};
	assert_eq!(audio.route(), Some(Route::Audio(1)));
	assert_eq!(Reply::decode(Bytes::from(audio.encode())), Ok(audio));
	// An inner message that doesn't decode spoils the frame.
	let mut inner = Vec::new();
	screen::Event::Cursor(None).encode(&mut inner);
	inner.push(0);
	let spoiled = pb::Reply {
		kind: Some(reply::Kind::Screen(reply::Screen { id: 1, event: Bytes::from(inner) })),
	};
	assert_eq!(Reply::decode(spoiled.encode_to_vec().into()), Err(DecodeError::Malformed));
}

#[test]
fn unknown_kinds_and_values_are_a_newer_peers_and_garbage_is_malformed() {
	let none = pb::Request { kind: None };
	assert_eq!(Request::decode(none.encode_to_vec().into()), Err(DecodeError::Unknown));
	assert_eq!(
		Reply::decode(pb::Reply { kind: None }.encode_to_vec().into()),
		Err(DecodeError::Unknown)
	);
	let newer = pb::Request {
		kind: Some(request::Kind::Hello(request::Hello {
			version:  VERSION + 1,
			identity: None,
			kind:     99,
			window:   String::new(),
			fresh:    false,
			every:    false,
		})),
	};
	assert_eq!(Request::decode(newer.encode_to_vec().into()), Err(DecodeError::Unknown));
	// Unspecified where a value is required: the sender is broken.
	let unspecified = pb::Request {
		kind: Some(request::Kind::Capture(request::Capture {
			id:         1,
			pane:       2,
			format:     0,
			scrollback: false,
			surfaces:   false,
		})),
	};
	assert_eq!(Request::decode(unspecified.encode_to_vec().into()), Err(DecodeError::Malformed));
	// A size past `u16`.
	let wide = pb::Request {
		kind: Some(request::Kind::Resize(request::Resize {
			pane:   1,
			cols:   1 << 16,
			rows:   24,
			width:  0,
			height: 0,
		})),
	};
	assert_eq!(Request::decode(wide.encode_to_vec().into()), Err(DecodeError::Malformed));
	// Not protobuf at all.
	assert_eq!(
		Request::decode(Bytes::from_static(&[0xff, 0xff, 0xff, 0xff])),
		Err(DecodeError::Malformed)
	);
	assert_eq!(
		Reply::decode(Bytes::from_static(&[0xff, 0xff, 0xff, 0xff])),
		Err(DecodeError::Malformed)
	);
	let huge = u32::try_from(MAX_FRAME + 1).expect("fits").to_le_bytes();
	assert!(read_frame(&mut huge.as_slice()).is_err());
}

#[cfg(native)]
#[test]
fn shared_image_frames_match_prost_and_their_limit_includes_both_prefixes() {
	let bytes = Bytes::from(vec![0xaa; 1 << 15]);
	for size in [0, 1, 127, 128, bytes.len()] {
		let body = bytes.slice(..size);
		for reply in [
			Reply::Image {
				pane:    7,
				serial:  u64::MAX,
				command: Bytes::from_static(b"a=T,f=32"),
				width:   256,
				height:  32,
				opaque:  true,
				pixels:  body.clone(),
			},
			Reply::Blob {
				pane:  7,
				id:    String::from("blob"),
				mime:  String::from("image/png"),
				bytes: body,
			},
		] {
			let expected = reply.frame().unwrap();
			let len = expected.len();
			assert!(reply.shared_frame(len - 1).unwrap().is_none());
			let frame = reply.shared_frame(len).unwrap().unwrap();
			assert_eq!(frame.len(), len);
			assert_eq!(frame.into_bytes(), expected);
		}
	}
}

#[test]
fn a_built_frame_is_its_length_then_the_payload_and_reads_back_whole() {
	// Larger than one socket read, as an image upload's output batch is.
	let reply =
		Reply::Output { pane: 3, bytes: Bytes::from(vec![0x5a; 3 << 20]), seq: 1, credit: 0 };
	let frame = reply.frame().expect("frame");
	let payload = reply.encode();
	assert_eq!(frame.len(), payload.len() + 4, "one exactly sized allocation");
	assert_eq!(frame[..4], u32::try_from(payload.len()).expect("fits").to_le_bytes());
	assert_eq!(frame[4..], payload[..]);
	let mut stream = frame.as_ref();
	let read = read_frame(&mut stream).expect("read");
	assert!(stream.is_empty(), "exactly one frame consumed");
	assert_eq!(Reply::decode(Bytes::from(read)), Ok(reply));
	// A frame cut short is an error, not a short payload.
	assert_eq!(
		read_frame(&mut &frame[..frame.len() - 1])
			.map(|_| ())
			.map_err(|e| e.kind()),
		Err(io::ErrorKind::UnexpectedEof)
	);
}

#[test]
fn empty_missing_or_oversized_identity_chains_are_malformed() {
	let empty = pb::Reply { kind: Some(reply::Kind::Identity(pb::Identity { hops: vec![] })) };
	assert_eq!(Reply::decode(empty.encode_to_vec().into()), Err(DecodeError::Malformed));
	let long = Identity { hops: vec![Identity::local().hops[0].clone(); MAX_HOPS + 1] };
	assert_eq!(Reply::decode(Reply::Identity(long).encode().into()), Err(DecodeError::Malformed));
	let missing = pb::Reply {
		kind: Some(reply::Kind::Welcome(reply::Welcome {
			ids:        1,
			layout:     None,
			panes:      0,
			identity:   None,
			conn:       1,
			build:      None,
			version:    VERSION,
			plugins:    None,
			window:     None,
			cpus:       None,
			memory_mib: None,
		})),
	};
	assert_eq!(Reply::decode(missing.encode_to_vec().into()), Err(DecodeError::Malformed));
}

#[test]
fn a_push_grant_without_its_grant_or_with_a_key_of_another_size_is_malformed() {
	let said = |grant: Option<pb::PushGrant>| {
		let kind = request::Kind::PushGrant(request::PushGrant { id: 1, grant });
		Request::decode(pb::Request { kind: Some(kind) }.encode_to_vec().into())
	};
	let keyed =
		|len: usize| pb::PushGrant { key: Bytes::from(vec![7; len]), ..pb::PushGrant::default() };
	assert_eq!(said(None), Err(DecodeError::Malformed));
	assert_eq!(said(Some(keyed(31))), Err(DecodeError::Malformed));
	assert_eq!(said(Some(keyed(33))), Err(DecodeError::Malformed));
	assert!(
		matches!(said(Some(keyed(32))), Ok(Request::PushGrant { grant, .. }) if grant.key == [7; 32])
	);
}

#[test]
fn a_grant_from_a_phone_before_activities_asks_for_none() {
	let asked = pb::PushGrant {
		key: Bytes::from(vec![7; 32]),
		needs: true,
		activity: true,
		..pb::PushGrant::default()
	};
	let newer = asked.encode_to_vec();
	// Field 8, a varint: what a phone before level 51 never writes.
	let older = newer
		.strip_suffix(&[0x40, 1])
		.expect("the activity field comes last");
	let read = |bytes: &[u8]| {
		PushGrant::try_from(pb::PushGrant::decode(bytes).expect("a grant")).expect("well-formed")
	};
	assert!(read(&newer).activity && read(&newer).needs);
	assert!(!read(older).activity && read(older).needs);
}

#[test]
fn themes_round_trip_and_a_spawn_without_one_takes_the_daemons() {
	let theme = theme();
	let back = Theme::try_from(pb::Theme::from(&theme)).expect("decodes");
	assert_eq!(back, theme);
	assert_eq!(Theme::try_from(pb::Theme::from(&Theme::default())), Ok(Theme::default()));
	let short = pb::Theme { palette: Bytes::from_static(b"short"), ..pb::Theme::from(&theme) };
	assert_eq!(Theme::try_from(short), Err(DecodeError::Malformed));
	let spawn = pb::Spawn { pane: 1, theme: None, ..Default::default() };
	assert_eq!(Spawn::try_from(spawn).map(|s| s.theme), Ok(None));
}

#[test]
fn prompt_messages_round_trip_and_ride_their_panes_stream() {
	let layout = Layout { left: vec![String::from("dir"), String::from("vcs")], right: vec![] };
	let mut config = PromptConfig { style: PromptStyle::Rainbow, ..PromptConfig::default() };
	config.parts.layout = Some(layout);
	config.parts.collapse = false;
	config.parts.char =
		Some(stencil_term::prompt_bar::design::PromptChar::custom("λ").expect("a glyph"));
	let ended = Request::PromptPreview(None);
	assert_eq!(Request::decode(Bytes::from(ended.encode())), Ok(ended));
	for config in [config, PromptConfig::default()] {
		let request = Request::PromptConfig(config.clone());
		assert_eq!(Request::decode(Bytes::from(request.encode())), Ok(request));
		let preview = Request::PromptPreview(Some(config.clone()));
		assert_eq!(Request::decode(Bytes::from(preview.encode())), Ok(preview));
		let reply = Reply::PromptConfig { pane: 4, config };
		assert_eq!(reply.route(), Some(Route::Pane(4)));
		assert_eq!(Reply::decode(Bytes::from(reply.encode())), Ok(reply));
	}
	let mut values = Values { cwd: String::from("/srv/ü"), ..Values::default() };
	values.extra.insert(String::from("kubecontext"), vec![
		stencil_term::prompt_bar::model::Generic {
			content: String::from("prod"),
			..Default::default()
		},
	]);
	for values in [values, Values::default()] {
		let reply = Reply::PromptValues { pane: 7, values: Arc::new(values) };
		assert_eq!(reply.route(), Some(Route::Pane(7)));
		assert_eq!(Reply::decode(Bytes::from(reply.encode())), Ok(reply));
	}
}

#[test]
fn a_newer_peers_prompt_config_reads_as_the_presets_where_unknown_and_broken_json_is_malformed() {
	// A style, a part's value and a field this build does not know; and
	// nothing said of collapsing: past bars do.
	let newer = pb::Request {
		kind: Some(request::Kind::PromptConfig(request::PromptConfig {
			json: String::from(
				r#"{"style":"future","parts":{"layout":{"left":["dir"]},"frame":"hexagon","glow":1}}"#,
			),
		})),
	};
	let Ok(Request::PromptConfig(config)) = Request::decode(newer.encode_to_vec().into()) else {
		panic!("decodes");
	};
	assert_eq!(config.style, PromptStyle::Tern, "an unknown preset is tern");
	let layout = Layout { left: vec![String::from("dir")], right: vec![] };
	assert_eq!(config.parts.layout, Some(layout));
	assert_eq!(config.parts.frame, None, "an unknown part value is the preset's");
	assert!(config.parts.collapse);
	let broken = pb::Reply {
		kind: Some(reply::Kind::PromptValues(reply::PromptValues {
			pane:   1,
			values: String::from("{not json"),
		})),
	};
	assert_eq!(Reply::decode(broken.encode_to_vec().into()), Err(DecodeError::Malformed));
}

#[test]
fn an_unknown_prompt_style_is_the_default_one() {
	let spawn = pb::Spawn { prompt: Some(String::from("nope")), ..Default::default() };
	assert_eq!(Spawn::try_from(spawn).map(|s| s.prompt), Ok(Some(PromptStyle::default())));
	let spawn = pb::Spawn { prompt: None, ..Default::default() };
	assert_eq!(Spawn::try_from(spawn).map(|s| s.prompt), Ok(None));
}

/// A saved pane with every field set.
fn pane(pane: u64, keep_open: bool, prompt: Option<PromptStyle>) -> PaneState {
	PaneState {
		pane,
		program: String::from("/bin/zsh"),
		args: vec![String::from("-l"), String::from("-c"), String::from("omp")],
		omp_session_file: (pane == 2).then(|| String::from("/tmp/a b.jsonl")),
		acp_session: (pane == 3).then(|| String::from("claude:abc")),
		command: (pane == 1).then(|| String::from("claude --model opus")),
		cut_off: pane == 1,
		resume: if pane == 2 {
			vec![ResumeRecord {
				pid:           74877,
				argv:          vec![
					String::from("nvim"),
					String::from("-S"),
					String::from("/tmp/s.vim"),
				],
				cwd:           Some(String::from("/tmp")),
				process_cwd:   Some(String::from("/tmp")),
				first_process: false,
				ancestors:     vec![1000],
				user:          String::from("uid:501"),
				started:       Some(1_700_000_000_000_000),
				exited_at_ms:  None,
			}]
		} else {
			Vec::new()
		},
		saved_at_ms: (pane == 2).then_some(1_795_543_200_000),
		hibernated: false,
		keep_awake: false,
		hibernate_snapshot: None,
		hibernate_draft: None,
		cwd: String::from("/tmp"),
		width: 640,
		height: 480,
		identity: chain(),
		cols: 80,
		rows: 24,
		exited: (pane == 3).then_some(0),
		keep_open,
		prompt,
		screen: Bytes::from_static(b"\x1b[Hx"),
		history: if pane == 1 {
			Bytes::from_static(b"old\r\n")
		} else {
			Bytes::new()
		},
		plugin: (pane == 2).then(|| PluginLaunch {
			kind:  String::from("notes.pad"),
			args:  vec![String::from("a")],
			state: Some(String::from("{\"text\":\"ü\"}")),
		}),
		limits: (pane == 1).then_some(TabLimits {
			tab:    4,
			limits: Limits { cpus: NonZeroU16::new(2), memory_mib: None },
		}),
	}
}

/// A state with two window structures and three panes.
fn state() -> State {
	State {
		next_block: 3 << 32,
		layouts:    BTreeMap::from([
			(String::new(), String::from("{\"spaces\":[1]}")),
			(String::from("2"), String::from("{\"spaces\":[2]}")),
		]),
		theme:      theme(),
		surfaces:   Some(SurfaceEnv {
			lenses: true,
			dark: true,
			// What a state file of the previous encoding reads as.
			fold_lines: NonZeroU32::new(profile::FOLD_OUTPUT_LINES),
			..SurfaceEnv::default()
		}),
		panes:      vec![
			pane(1, true, None),
			pane(2, false, Some(PromptStyle::Imported)),
			pane(3, false, Some(PromptStyle::Starship)),
		],
	}
}

/// `state` as a build before the log wrote its state file.
fn tds8(state: &State) -> Vec<u8> {
	[&STATE_MAGIC[..], &pb::State::from(state).encode_to_vec()].concat()
}

#[test]
fn hibernation_messages_round_trip_and_ride_their_streams() {
	for request in [
		Request::Hibernate { id: 1, pane: 3 },
		Request::Wake { id: 2, pane: 3 },
		Request::SetKeepAwake { id: 3, pane: 3, on: true },
		Request::SetKeepAwake { id: 4, pane: 3, on: false },
		Request::SurfaceChunk { pane: 3, snapshot: 42, chunk: 7 },
		Request::SurfaceSearch {
			id:             9,
			pane:           3,
			snapshot:       42,
			query:          String::from("error ü"),
			case_sensitive: true,
			loaded:         vec![0, 10, 11],
		},
	] {
		assert_eq!(Request::decode(Bytes::from(request.encode())), Ok(request));
	}
	let hibernated = Reply::Hibernated {
		pane:             3,
		snapshot:         42,
		title:            String::from("omp ü"),
		cwd:              String::from("/srv"),
		cols:             120,
		rows:             40,
		omp_session_file: Some(String::from("/tmp/s.jsonl")),
		keep_awake:       false,
		header:           Bytes::from_static(b"head"),
		tail_screen:      Bytes::from_static(b"screen"),
		tail_chunks:      12,
		loaded_chunks:    vec![10, 11],
		wake_error:       Some(String::from("spawn failed")),
		instance:         7,
		history_lines:    120,
	};
	assert_eq!(hibernated.route(), Some(Route::Pane(3)));
	assert_eq!(Reply::decode(Bytes::from(hibernated.encode())), Ok(hibernated));
	let waking = Reply::Waking { pane: 3, instance: 8 };
	assert_eq!(waking.route(), Some(Route::Pane(3)));
	assert_eq!(Reply::decode(Bytes::from(waking.encode())), Ok(waking));
	for answer in [
		Reply::SleepAnswer { id: 1, pane: 3, error: None, input: false },
		Reply::SleepAnswer {
			id:    2,
			pane:  3,
			error: Some(String::from("no resume recipe")),
			input: false,
		},
		Reply::SleepAnswer {
			id:    0,
			pane:  3,
			error: Some(String::from("input queue full")),
			input: true,
		},
		Reply::SleepState { pane: 3, can_sleep: true, keep_awake: false },
		Reply::SleepState { pane: 3, can_sleep: false, keep_awake: true },
	] {
		assert_eq!(Reply::decode(Bytes::from(answer.encode())), Ok(answer));
	}
	let chunk = Reply::SurfaceChunk {
		pane:     3,
		snapshot: 42,
		chunk:    4,
		bytes:    Bytes::from_static(b"\0lz4"),
	};
	assert_eq!(chunk.route(), Some(Route::History(3)));
	assert_eq!(Reply::decode(Bytes::from(chunk.encode())), Ok(chunk));
	let search = Reply::SurfaceSearch {
		id:       9,
		pane:     3,
		snapshot: 42,
		hits:     vec![SurfaceSearchHit { chunk: 2, block_id: String::from("b7"), count: 3 }],
	};
	assert_eq!(search.route(), None);
	assert_eq!(Reply::decode(Bytes::from(search.encode())), Ok(search));
	for event in
		[Event::PaneHibernated { pane: 3 }, Event::PaneWoke { pane: 3 }, Event::StatusChanged {
			pane:  3,
			state: AttentionState::Failed,
		}] {
		assert!(Events::ALL.contains(event.kind()));
		let reply = Reply::Event(event);
		assert_eq!(Reply::decode(Bytes::from(reply.encode())), Ok(reply));
	}
	assert_eq!(Events::named("pane_hibernated"), Some(Events::PANE_HIBERNATED));
	assert_eq!(Events::named("pane_woke"), Some(Events::PANE_WOKE));
}

#[test]
fn unversioned_cold_requests_and_answers_decode_as_snapshot_zero() {
	let request = |kind| Request::decode(pb::Request { kind: Some(kind) }.encode_to_vec().into());
	let reply = |kind| Reply::decode(pb::Reply { kind: Some(kind) }.encode_to_vec().into());
	assert_eq!(
		request(request::Kind::SurfaceChunk(request::SurfaceChunk {
			pane: 7,
			chunk: 4,
			..Default::default()
		})),
		Ok(Request::SurfaceChunk { pane: 7, snapshot: 0, chunk: 4 })
	);
	let search = request(request::Kind::SurfaceSearch(request::SurfaceSearch {
		id: 2,
		pane: 7,
		query: "old".into(),
		..Default::default()
	}));
	assert!(
		matches!(search, Ok(Request::SurfaceSearch { snapshot: 0, loaded, .. }) if loaded.is_empty())
	);
	assert!(matches!(
		reply(reply::Kind::Hibernated(reply::Hibernated { pane: 7, ..Default::default() })),
		Ok(Reply::Hibernated { pane: 7, snapshot: 0, .. })
	));
	assert!(matches!(
		reply(reply::Kind::SurfaceChunk(reply::SurfaceChunk {
			pane: 7,
			chunk: 4,
			..Default::default()
		})),
		Ok(Reply::SurfaceChunk { pane: 7, chunk: 4, snapshot: 0, .. })
	));
	assert!(matches!(
		reply(reply::Kind::SurfaceSearch(reply::SurfaceSearch {
			id: 2,
			pane: 7,
			..Default::default()
		})),
		Ok(Reply::SurfaceSearch { id: 2, pane: 7, snapshot: 0, .. })
	));
}

#[test]
fn hibernation_state_round_trips_and_older_panes_read_awake() {
	let mut asleep = pane(1, false, None);
	asleep.hibernated = true;
	asleep.keep_awake = true;
	asleep.hibernate_snapshot = Some(String::from("/state/1.surf"));
	asleep.hibernate_draft = Some(String::from("git st ü"));
	let pb = pb::PaneState::from(&asleep);
	assert_eq!(PaneState::try_from(pb.clone()), Ok(asleep));
	let older = pb::PaneState {
		hibernated: false,
		keep_awake: false,
		hibernate_snapshot: None,
		hibernate_draft: None,
		..pb
	};
	let older = PaneState::try_from(older).expect("an older pane");
	assert!(!older.hibernated && !older.keep_awake);
	assert_eq!((older.hibernate_snapshot, older.hibernate_draft), (None, None));
	let info = pb::PaneInfo {
		pane: 5,
		identity: Some(pb::Identity::from(&chain())),
		..pb::PaneInfo::default()
	};
	let info = PaneInfo::try_from(info).expect("an older pane");
	assert!(!info.hibernated && !info.keep_awake && !info.can_sleep);
}

#[test]
fn a_state_file_a_build_before_the_log_wrote_reads() {
	let state = state();
	let bytes = tds8(&state);
	assert!(bytes.len() <= state.size() + 64, "{} within {}", bytes.len(), state.size());
	assert_eq!(State::decode(&bytes), Ok(state));
	let bare = State {
		next_block: 1,
		layouts:    BTreeMap::new(),
		theme:      Theme::default(),
		surfaces:   None,
		panes:      Vec::new(),
	};
	assert_eq!(State::decode(&tds8(&bare)), Ok(bare));
	assert_eq!(State::decode(b"TDS6\0\0\0\0"), Err(DecodeError::Malformed));
	assert_eq!(State::decode(b"TDS8\xff\xff"), Err(DecodeError::Malformed));
	assert_eq!(State::decode(b""), Err(DecodeError::Malformed));
}

#[test]
fn a_handoff_file_round_trips() {
	let handoff = Handoff {
		state:      state(),
		panes:      vec![
			HandoffPane {
				pane:         1,
				master:       9,
				pid:          4242,
				window:       String::new(),
				resume_token: Some(String::from("dummy-token-replace-me")),
			},
			HandoffPane {
				pane:         2,
				master:       12,
				pid:          4243,
				window:       String::from("2"),
				resume_token: None,
			},
		],
		listener:   5,
		lock:       4,
		scrollback: 200_000,
		open_files: Some(256),
		children:   vec![
			HandoffChild {
				plugin:      String::from("sup"),
				pid:         4250,
				stdout:      Some(14),
				stderr:      Some(15),
				timeout_ms:  Some(1500),
				stdout_tail: Bytes::from_static(b"so far\n"),
				stderr_tail: Bytes::new(),
				status:      None,
				timed_out:   false,
			},
			HandoffChild {
				plugin:      String::from("sup"),
				pid:         4251,
				stdout:      None,
				stderr:      None,
				timeout_ms:  None,
				stdout_tail: Bytes::from_static(b"done\n"),
				stderr_tail: Bytes::from_static(b"warn\n"),
				status:      Some(-1),
				timed_out:   true,
			},
		],
	};
	let bytes = handoff.encode();
	assert_eq!(&bytes[..4], b"TDH1");
	assert_eq!(Handoff::decode(&bytes), Ok(handoff));
	// A state file is no handoff.
	assert_eq!(Handoff::decode(&tds8(&state())), Err(DecodeError::Malformed));
	assert_eq!(Handoff::decode(b"TDH1\xff\xff"), Err(DecodeError::Malformed));
}

/// The hand-rolled encoding the pre-protobuf daemon wrote its state
/// file in: little-endian integers, length-prefixed strings, presence
/// bytes.
struct V7(Vec<u8>);

impl V7 {
	fn u8(&mut self, v: u8) {
		self.0.push(v);
	}

	fn u16(&mut self, v: u16) {
		self.0.extend_from_slice(&v.to_le_bytes());
	}

	fn u32(&mut self, v: u32) {
		self.0.extend_from_slice(&v.to_le_bytes());
	}

	fn u64(&mut self, v: u64) {
		self.0.extend_from_slice(&v.to_le_bytes());
	}

	fn bytes(&mut self, v: &[u8]) {
		self.u32(u32::try_from(v.len()).expect("short"));
		self.0.extend_from_slice(v);
	}

	fn str(&mut self, v: &str) {
		self.bytes(v.as_bytes());
	}

	fn opt<T>(&mut self, v: Option<T>, put: impl FnOnce(&mut Self, T)) {
		match v {
			Some(v) => {
				self.u8(1);
				put(self, v);
			},
			None => self.u8(0),
		}
	}

	fn rgb(&mut self, c: Rgb8) {
		self.0.extend_from_slice(&c.0);
	}

	fn theme(&mut self, theme: &Theme) {
		let mut t = Self(Vec::new());
		for &c in &theme.palette {
			t.rgb(c);
		}
		t.rgb(theme.foreground);
		t.rgb(theme.background);
		for c in
			[theme.cursor, theme.cursor_text, theme.selection_foreground, theme.selection_background]
		{
			t.opt(c, Self::rgb);
		}
		self.bytes(&t.0);
	}

	fn identity(&mut self, identity: &Identity) {
		self.u32(u32::try_from(identity.hops.len()).expect("short"));
		for hop in &identity.hops {
			self.str(&hop.principal);
			self.u8(match hop.method {
				Method::Local => 0,
				Method::SshKey => 1,
				Method::Tailscale => 2,
			});
			self.str(&hop.from);
			self.str(&hop.host);
			self.str(&hop.user);
		}
	}

	fn nested(&mut self, put: impl FnOnce(&mut Self)) {
		let mut inner = Self(Vec::new());
		put(&mut inner);
		self.bytes(&inner.0);
	}

	fn state(state: &State) -> Vec<u8> {
		let mut e = Self(b"TDS7".to_vec());
		e.u64(state.next_block);
		e.u32(u32::try_from(state.layouts.len()).expect("short"));
		for (window, layout) in &state.layouts {
			e.str(window);
			e.str(layout);
		}
		e.theme(&state.theme);
		e.opt(state.surfaces, |e, s| {
			e.u8(
				u8::from(s.enabled)
					| u8::from(s.dark) << 1
					| u8::from(s.reduce_motion) << 2
					| u8::from(s.lenses) << 3
					| u8::from(s.complete) << 4,
			);
		});
		e.u32(u32::try_from(state.panes.len()).expect("short"));
		for p in &state.panes {
			e.str(&p.program);
			e.str(&p.cwd);
			e.u16(p.width);
			e.u16(p.height);
			e.identity(&p.identity);
			e.opt(p.prompt, |e, style| e.str(style.name()));
			e.u32(u32::try_from(p.args.len()).expect("short"));
			for arg in &p.args {
				e.str(arg);
			}
			e.opt(p.omp_session_file.as_deref(), Self::str);
			e.nested(|e| {
				e.u8(2);
				e.u64(p.pane);
				e.u16(p.cols);
				e.u16(p.rows);
				e.opt(p.exited, |e, status| e.0.extend_from_slice(&status.to_le_bytes()));
				e.u8(u8::from(p.keep_open));
				e.bytes(&p.screen);
			});
			e.nested(|e| {
				e.u8(3);
				e.u64(p.pane);
				e.u16(p.cols);
				e.bytes(&p.history);
			});
		}
		e.0
	}
}

#[test]
fn a_state_file_of_the_previous_encoding_still_reads() {
	// That encoding predates plugin panes, ACP chats, tab limits,
	// `--restore` and the commands shells ran or that were cut off.
	let mut state = state();
	for pane in &mut state.panes {
		pane.plugin = None;
		pane.acp_session = None;
		pane.command = None;
		pane.cut_off = false;
		pane.limits = None;
		pane.resume.clear();
		pane.saved_at_ms = None;
	}
	let v7 = V7::state(&state);
	assert_eq!(State::decode(&v7), Ok(state.clone()));
	// Without surfaces, with an empty theme (what a daemon that never
	// heard a theme wrote): the defaults.
	let bare = State { theme: Theme::default(), surfaces: None, ..state.clone() };
	let mut v7 = V7::state(&bare);
	let theme_at = 4
		+ 8
		+ 4
		+ bare
			.layouts
			.iter()
			.map(|(k, v)| 8 + k.len() + v.len())
			.sum::<usize>();
	let theme_len = 3 * 256 + 6 + 4 * 4;
	v7.splice(theme_at..theme_at + 4 + theme_len, 0u32.to_le_bytes());
	assert_eq!(State::decode(&v7), Ok(bare));
	// Truncated or trailing bytes are malformed, as they were.
	let v7 = V7::state(&state);
	assert_eq!(State::decode(&v7[..v7.len() - 1]), Err(DecodeError::Malformed));
	let mut longer = v7;
	longer.push(0);
	assert_eq!(State::decode(&longer), Err(DecodeError::Malformed));
}

#[test]
fn combos_name_the_key_and_its_modifiers() {
	let combo = |s: &str| parse_combo(s).map(|(key, mods)| (key, mods.bits()));
	assert_eq!(combo("Up"), Some((String::from("Up"), 0)));
	assert_eq!(combo("ctrl+c"), Some((String::from("c"), Mods::CTRL.bits())));
	assert_eq!(combo("A"), Some((String::from("a"), Mods::SHIFT.bits())));
	let both = (Mods::SUPER | Mods::SHIFT).bits();
	assert_eq!(combo("Meta+Shift+F12"), Some((String::from("F12"), both)));
	assert_eq!(combo("Ctrl++"), Some((String::from("+"), Mods::CTRL.bits())));
	assert_eq!(combo("Hyperdrive+x"), None);
	assert_eq!(combo("Nope"), None);
	assert_eq!(key_named("ArrowUp"), Some(Key::Up));
	assert_eq!(key_named("f35"), Some(Key::F(35)));
	assert_eq!(key_named("f36"), None);
	assert_eq!(Events::named("pane_exited"), Some(Events::PANE_EXITED));
	assert!(Events::named("all").is_some_and(|all| all.contains(Events::BELL)));
}

#[test]
fn inspect_json_embeds_the_structure_as_json() {
	let inspect = Inspect {
		layout:   Some(String::from("{\"spaces\":[1]}")),
		panes:    Vec::new(),
		clients:  Vec::new(),
		revision: 1,
	};
	let json = serde_json::to_value(&inspect).expect("serializes");
	assert_eq!(json["layout"]["spaces"][0], 1);
	let event = serde_json::to_value(Event::PaneExited { pane: 4, status: 2 }).expect("serializes");
	assert_eq!(event, serde_json::json!({"event": "pane_exited", "pane": 4, "status": 2}));
}
