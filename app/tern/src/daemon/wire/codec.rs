//! Protobuf conversions and encoding for requests, replies and state.

use super::*;

impl From<&Request> for pb::Request {
	fn from(request: &Request) -> Self {
		use request::Kind;
		let kind = match request {
			Request::Hello { version, identity, kind, window, fresh, every } => {
				Kind::Hello(request::Hello {
					version:  *version,
					identity: identity.as_ref().map(pb::Identity::from),
					kind:     client_kind_code(*kind),
					window:   window.clone(),
					fresh:    *fresh,
					every:    *every,
				})
			},
			Request::Spawn(spawn) => Kind::Spawn(pb::Spawn::from(spawn)),
			Request::RestartPane { id, spawn } => Kind::RestartPane(request::RestartPane {
				spawn: Some(pb::Spawn::from(spawn)),
				id:    *id,
			}),
			Request::Input { pane, bytes } => {
				Kind::Input(request::Input { pane: *pane, bytes: bytes.clone() })
			},
			&Request::Resize { pane, cols, rows, width, height } => Kind::Resize(request::Resize {
				pane,
				cols: u32::from(cols),
				rows: u32::from(rows),
				width: u32::from(width),
				height: u32::from(height),
			}),
			&Request::Kill { pane } => Kind::Kill(request::Kill { pane }),
			&Request::Clear { pane } => Kind::Clear(request::Clear { pane }),
			&Request::TmuxWindow { pane, window } => {
				Kind::TmuxWindow(request::TmuxWindow { pane, window })
			},
			&Request::TmuxPane { pane } => Kind::TmuxPane(request::TmuxPane { pane }),
			Request::Layout(json) => Kind::Layout(request::Layout { json: json.clone() }),
			Request::SwapLayout { id, base, json } => {
				Kind::SwapLayout(request::SwapLayout { id: *id, base: *base, json: json.clone() })
			},
			Request::Theme(theme) => Kind::Theme(pb::Theme::from(&**theme)),
			Request::Focus => Kind::Focus(request::Focus {}),
			Request::CloseWindow => Kind::CloseWindow(request::CloseWindow {}),
			Request::FollowViewers => Kind::FollowViewers(request::FollowViewers {}),
			Request::Viewed => Kind::Viewed(request::Viewed {}),
			Request::ListDir { id, path, depth, dirs_only } => {
				let (depth, hidden) = match *depth {
					Depth::Tree => (request::Depth::Tree, false),
					Depth::Children { hidden } => (request::Depth::Children, hidden),
				};
				Kind::ListDir(request::ListDir {
					id: *id,
					path: path.clone(),
					depth: depth as i32,
					hidden,
					dirs_only: *dirs_only,
				})
			},
			&Request::CancelList { id } => Kind::CancelList(request::CancelList { id }),
			&Request::Whoami { pane } => Kind::Whoami(request::Whoami { pane }),
			&Request::Surfaces {
				enabled,
				dark,
				reduce_motion,
				lenses,
				complete,
				hour12,
				fold_lines,
				no_tray,
				keep_commands,
			} => Kind::Surfaces(
				SurfaceEnv {
					enabled,
					dark,
					reduce_motion,
					hour12,
					lenses,
					complete,
					fold_lines,
					no_tray,
					keep_commands,
				}
				.into(),
			),
			&Request::SetKeepOpen { pane, on } => Kind::SetKeepOpen(request::SetKeepOpen { pane, on }),
			&Request::Inspect { id } => Kind::Inspect(request::Inspect { id }),
			&Request::Process { id, pane } => Kind::Process(request::Process { id, pane }),
			Request::Put { id, path, offset, bytes, done, mode } => Kind::Put(request::Put {
				id:     *id,
				path:   path.clone(),
				offset: *offset,
				bytes:  bytes.clone(),
				done:   *done,
				mode:   *mode,
			}),
			&Request::Capture { id, pane, format, scrollback, surfaces } => {
				Kind::Capture(request::Capture {
					id,
					pane,
					format: match format {
						CaptureFormat::Text => request::CaptureFormat::Text,
						CaptureFormat::Html => request::CaptureFormat::Html,
						CaptureFormat::Ansi => request::CaptureFormat::Ansi,
					} as i32,
					scrollback,
					surfaces,
				})
			},
			Request::Key { pane, key, mods } => {
				Kind::Key(request::Key { pane: *pane, key: key.clone(), mods: u32::from(mods.bits()) })
			},
			&Request::Mouse { pane, action, button, col, row, mods } => Kind::Mouse(request::Mouse {
				pane,
				action: match action {
					MouseAction::Press => request::MouseAction::Press,
					MouseAction::Release => request::MouseAction::Release,
					MouseAction::Motion => request::MouseAction::Motion,
				} as i32,
				button: button_code(button),
				col: u32::from(col),
				row: u32::from(row),
				mods: u32::from(mods.bits()),
			}),
			Request::Paste { pane, text, flavors } => Kind::Paste(request::Paste {
				pane:    *pane,
				text:    text.clone(),
				flavors: flavors
					.iter()
					.map(|(mime, data)| request::Flavor { mime: mime.clone(), data: data.clone() })
					.collect(),
			}),
			Request::Subscribe { events } => Kind::Subscribe(request::Subscribe { events: events.0 }),
			&Request::Wait { id, pane, until } => {
				let (until, idle_ms) = match until {
					Until::Exit => (request::Until::Exit, 0),
					Until::Prompt => (request::Until::Prompt, 0),
					Until::Idle(ms) => (request::Until::Idle, ms),
				};
				Kind::Wait(request::Wait { id, pane, until: until as i32, idle_ms })
			},
			Request::Fs { id, request } => {
				Kind::Fs(request::Fs { id: *id, request: nested(|out| request.encode(out)) })
			},
			Request::Git { id, json } => {
				Kind::Git(request::Git { id: *id, request: json.clone() })
			},
			Request::Procs { id, json } => {
				Kind::Procs(request::Procs { id: *id, request: json.clone() })
			},
			Request::Profile { id, json } => {
				Kind::Profile(request::Profile { id: *id, request: json.clone() })
			},
			Request::Omp { id, json } => {
				Kind::Omp(request::Omp { id: *id, request: json.clone() })
			},
			Request::Notebook { id, json } => {
				Kind::Notebook(request::Notebook { id: *id, request: json.clone() })
			},
			Request::Sqlite { id, json } => {
				Kind::Sqlite(request::Sqlite { id: *id, request: json.clone() })
			},
			Request::PromptConfig(config) => {
				Kind::PromptConfig(request::PromptConfig { json: json_of(config) })
			},
			Request::PromptPreview(preview) => {
				Kind::PromptPreview(request::PromptPreview { json: preview.as_ref().map(json_of) })
			},
			Request::File(request) => Kind::File(crate::pb::files::Request::from(request)),
			Request::Canvas(request) => Kind::Canvas(crate::pb::canvas::Request::from(request)),
			Request::Browser { id, json } => {
				Kind::Browser(request::Browser { id: *id, json: json.clone() })
			},
			Request::BrowserAnswer { call, json } => {
				Kind::BrowserAnswer(request::BrowserAnswer { call: *call, json: json.clone() })
			},
			Request::Browsers => Kind::Browsers(request::Browsers {}),
			Request::Stop => Kind::Stop(request::Stop {}),
			Request::Screen { id, request } => Kind::Screen(request::Screen {
				id:      *id,
				request: nested(|out| request.encode(out)),
			}),
			&Request::Scrollback { lines } => Kind::Scrollback(request::Scrollback { lines }),
			Request::Lenses { off } => Kind::Lenses(request::Lenses { off: off.clone() }),
			&Request::NativePrompt(on) => Kind::NativePrompt(request::NativePrompt { on }),
			Request::HostSettings { patch } => {
				Kind::HostSettings(request::HostSettings { patch: patch.clone() })
			},
			Request::Upgrade { id, exe, handover } => Kind::Upgrade(request::Upgrade {
				id:        *id,
				exe:       exe.clone(),
				successor: *handover == Handover::Successor,
			}),
			Request::PluginReload { id, plugin } => {
				Kind::PluginReload(request::PluginReload { id: *id, plugin: plugin.clone() })
			},
			Request::PluginLocale(locale) => {
				Kind::PluginLocale(request::PluginLocale { tag: locale.tag().to_owned() })
			},
			Request::PluginUiInput { pane, input } => Kind::PluginUiInput(request::PluginUiInput {
				pane:     *pane,
				epoch:    input.epoch,
				headless: input.headless,
				// A bound or sent event is valid by construction; an empty
				// packet is dropped as malformed by the daemon.
				event:    input.event.encode().unwrap_or_default().into(),
			}),
			Request::PluginUiSync { pane, headless } => {
				Kind::PluginUiSync(request::PluginUiSync { pane: *pane, headless: *headless })
			},
			Request::BundledView { view, packet } => {
				Kind::BundledView(request::BundledView { view: *view, packet: packet.clone() })
			},
			Request::ViewerSettings(settings) => {
				Kind::ViewerSettings(request::ViewerSettings { settings: settings.clone() })
			},
			&Request::Hibernate { id, pane } => Kind::Hibernate(request::Hibernate { pane, id }),
			&Request::Wake { id, pane } => Kind::Wake(request::Wake { pane, id }),
			&Request::SetKeepAwake { id, pane, on } => {
				Kind::SetKeepAwake(request::SetKeepAwake { pane, on, id })
			},
			&Request::SurfaceChunk { pane, snapshot, chunk } => {
				Kind::SurfaceChunk(request::SurfaceChunk { pane, snapshot, chunk })
			},
			Request::SurfaceSearch { id, pane, snapshot, query, case_sensitive, loaded } => {
				Kind::SurfaceSearch(request::SurfaceSearch {
					id:             *id,
					pane:           *pane,
					snapshot:       *snapshot,
					query:          query.clone(),
					case_sensitive: *case_sensitive,
					loaded:         loaded.clone(),
				})
			},
			Request::CapCall { ticket, plugin, entry, pane, query } => {
				Kind::CapCall(request::CapCall {
					ticket: *ticket,
					plugin: plugin.clone(),
					entry:  entry.clone(),
					pane:   *pane,
					query:  query.clone(),
				})
			},
			Request::BlockEvent { pane, block, event } => Kind::BlockEvent(request::BlockEvent {
				pane:  *pane,
				block: *block,
				event: event.clone(),
			}),
			Request::Open { id, request } => {
				Kind::Open(request::Open { id: *id, request: request.clone() })
			},
			Request::OpenAnswer { call, reply } => {
				Kind::OpenAnswer(request::OpenAnswer { call: *call, reply: reply.clone() })
			},
			Request::Opens => Kind::Opens(request::Opens {}),
			Request::Control { id, line } => {
				Kind::Control(request::Control { id: *id, line: line.clone() })
			},
			Request::ControlAnswer { call, reply } => {
				Kind::ControlAnswer(request::ControlAnswer { call: *call, reply: reply.clone() })
			},
			Request::Controls => Kind::Controls(request::Controls {}),
			Request::Restart { id } => Kind::Restart(request::Restart { id: *id }),
			Request::Relaunches => Kind::Relaunches(request::Relaunches {}),
			Request::Blobs { pane, ids } => {
				Kind::Blobs(request::Blobs { pane: *pane, ids: ids.clone() })
			},
			&Request::Sync { pane, epoch, have } => Kind::Sync(request::Sync { pane, epoch, have }),
			&Request::HistoryPage { pane, before, max, generation, request } => {
				Kind::HistoryPage(request::HistoryPage { pane, before, max, generation, request })
			},
			Request::Shown { panes } => Kind::Shown(request::Shown { panes: panes.clone() }),
			&Request::Checkout { pane, shown } => Kind::Checkout(request::Checkout { pane, shown }),
			&Request::Attention { on } => Kind::Attention(request::Attention { on }),
			&Request::Shutdown { id, confirmed } => {
				Kind::Shutdown(request::Shutdown { id, confirmed })
			},
			Request::Show { id, what } => {
				Kind::Show(request::Show { id: *id, what: Some(pb::Show::from(what)) })
			},
			Request::PushGrant { id, grant } => Kind::PushGrant(request::PushGrant {
				id:    *id,
				grant: Some(pb::PushGrant::from(grant)),
			}),
			Request::PushRevoke { grant } => {
				Kind::PushRevoke(request::PushRevoke { grant: grant.clone() })
			},
			&Request::Presence { active } => Kind::Presence(request::Presence { active }),
			Request::SharedHosts => Kind::SharedHosts(request::SharedHosts {}),
			Request::WidgetAction { plugin, widget, row, act, value } => {
				Kind::WidgetAction(request::WidgetAction {
					plugin: plugin.clone(),
					widget: widget.clone(),
					row:    row.clone(),
					act:    act.clone(),
					value:  *value,
				})
			},
			Request::PluginMessage { ticket, plugin, data } => {
				Kind::PluginMessage(request::PluginMessage {
					ticket: *ticket,
					plugin: plugin.clone(),
					data:   data.clone(),
				})
			},
			&Request::PaneSave { id, pane } => Kind::PaneSave(request::PaneSave { id, pane }),
			&Request::PaneCredit { pane, bytes } => {
				Kind::PaneCredit(request::PaneCredit { pane, bytes })
			},
			Request::Record { pane, action } => {
				let (action, title) = match action {
					RecordAction::Start { title } => (request::RecordAction::Start, title.clone()),
					RecordAction::Pause => (request::RecordAction::Pause, String::new()),
					RecordAction::Resume => (request::RecordAction::Resume, String::new()),
					RecordAction::Stop => (request::RecordAction::Stop, String::new()),
					RecordAction::Discard => (request::RecordAction::Discard, String::new()),
				};
				Kind::Record(request::Record { pane: *pane, action: action as i32, title })
			},
			Request::LiveAudio => Kind::LiveAudio(request::LiveAudio {}),
			Request::LiveReply { pane, call, op, sdp, error } => Kind::LiveReply(request::LiveReply {
				pane:  *pane,
				call:  call.clone(),
				op:    live_op_code(*op),
				sdp:   sdp.clone(),
				error: error.clone(),
			}),
			Request::LiveEvent { pane, call, event } => {
				use request::live_event::{Ended, Event, Levels};
				Kind::LiveEvent(request::LiveEvent {
					pane:  *pane,
					call:  call.clone(),
					event: Some(match event {
						&LiveEvent::Levels { input, output } => Event::Levels(Levels { input, output }),
						LiveEvent::Ended { error } => Event::Ended(Ended { error: error.clone() }),
					}),
				})
			},
		};
		Self { kind: Some(kind) }
	}
}

impl TryFrom<pb::Request> for Request {
	type Error = DecodeError;

	fn try_from(pb: pb::Request) -> Result<Self, DecodeError> {
		use request::Kind;
		Ok(match pb.kind.ok_or(DecodeError::Unknown)? {
			Kind::Hello(m) => Self::Hello {
				version:  m.version,
				identity: m.identity.map(Identity::try_from).transpose()?,
				kind:     client_kind_of(m.kind)?,
				window:   m.window,
				fresh:    m.fresh,
				every:    m.every,
			},
			Kind::Spawn(m) => Self::Spawn(m.try_into()?),
			Kind::RestartPane(m) => Self::RestartPane {
				id:    m.id,
				spawn: m.spawn.ok_or(DecodeError::Malformed)?.try_into()?,
			},
			Kind::Input(m) => Self::Input { pane: m.pane, bytes: m.bytes },
			Kind::Resize(m) => Self::Resize {
				pane:   m.pane,
				cols:   u16_of(m.cols)?,
				rows:   u16_of(m.rows)?,
				width:  u16_of(m.width)?,
				height: u16_of(m.height)?,
			},
			Kind::Kill(m) => Self::Kill { pane: m.pane },
			Kind::Clear(m) => Self::Clear { pane: m.pane },
			Kind::TmuxWindow(m) => Self::TmuxWindow { pane: m.pane, window: m.window },
			Kind::TmuxPane(m) => Self::TmuxPane { pane: m.pane },
			Kind::Layout(m) => Self::Layout(m.json),
			Kind::SwapLayout(m) => Self::SwapLayout { id: m.id, base: m.base, json: m.json },
			Kind::Theme(m) => Self::Theme(Box::new(m.try_into()?)),
			Kind::Focus(_) => Self::Focus,
			Kind::CloseWindow(_) => Self::CloseWindow,
			Kind::FollowViewers(_) => Self::FollowViewers,
			Kind::Viewed(_) => Self::Viewed,
			Kind::ListDir(m) => Self::ListDir {
				id:        m.id,
				path:      m.path,
				depth:     match enum_of(m.depth, request::Depth::Unspecified)? {
					request::Depth::Tree => Depth::Tree,
					request::Depth::Children | request::Depth::Unspecified => {
						Depth::Children { hidden: m.hidden }
					},
				},
				dirs_only: m.dirs_only,
			},
			Kind::CancelList(m) => Self::CancelList { id: m.id },
			Kind::Whoami(m) => Self::Whoami { pane: m.pane },
			Kind::Surfaces(m) => {
				let SurfaceEnv {
					enabled,
					dark,
					reduce_motion,
					hour12,
					lenses,
					complete,
					fold_lines,
					no_tray,
					keep_commands,
				} = m.into();
				Self::Surfaces {
					enabled,
					dark,
					reduce_motion,
					lenses,
					complete,
					hour12,
					fold_lines,
					no_tray,
					keep_commands,
				}
			},
			Kind::SetKeepOpen(m) => Self::SetKeepOpen { pane: m.pane, on: m.on },
			Kind::Inspect(m) => Self::Inspect { id: m.id },
			Kind::Process(m) => Self::Process { id: m.id, pane: m.pane },
			Kind::Put(m) => Self::Put {
				id:     m.id,
				path:   m.path,
				offset: m.offset,
				bytes:  m.bytes,
				done:   m.done,
				mode:   m.mode,
			},
			Kind::Capture(m) => Self::Capture {
				id:         m.id,
				pane:       m.pane,
				format:     match enum_of(m.format, request::CaptureFormat::Unspecified)? {
					request::CaptureFormat::Text => CaptureFormat::Text,
					request::CaptureFormat::Html => CaptureFormat::Html,
					request::CaptureFormat::Ansi | request::CaptureFormat::Unspecified => {
						CaptureFormat::Ansi
					},
				},
				scrollback: m.scrollback,
				surfaces:   m.surfaces,
			},
			Kind::Key(m) => Self::Key { pane: m.pane, key: m.key, mods: mods_of(m.mods)? },
			Kind::Mouse(m) => Self::Mouse {
				pane:   m.pane,
				action: match enum_of(m.action, request::MouseAction::Unspecified)? {
					request::MouseAction::Press => MouseAction::Press,
					request::MouseAction::Release => MouseAction::Release,
					request::MouseAction::Motion | request::MouseAction::Unspecified => {
						MouseAction::Motion
					},
				},
				button: button_of(m.button)?,
				col:    u16_of(m.col)?,
				row:    u16_of(m.row)?,
				mods:   mods_of(m.mods)?,
			},
			Kind::Paste(m) => Self::Paste {
				pane:    m.pane,
				text:    m.text,
				flavors: m.flavors.into_iter().map(|f| (f.mime, f.data)).collect(),
			},
			Kind::Subscribe(m) => Self::Subscribe { events: Events(m.events & Events::ALL.0) },
			Kind::Wait(m) => Self::Wait {
				id:    m.id,
				pane:  m.pane,
				until: match enum_of(m.until, request::Until::Unspecified)? {
					request::Until::Exit => Until::Exit,
					request::Until::Prompt => Until::Prompt,
					request::Until::Idle | request::Until::Unspecified => Until::Idle(m.idle_ms),
				},
			},
			Kind::Fs(m) => Self::Fs {
				id:      m.id,
				request: stencil_files::proto::Request::decode(&m.request).map_err(files_error)?,
			},
			Kind::Git(m) => Self::Git { id: m.id, json: m.request },
			Kind::Procs(m) => Self::Procs { id: m.id, json: m.request },
			Kind::Profile(m) => Self::Profile { id: m.id, json: m.request },
			Kind::Omp(m) => Self::Omp { id: m.id, json: m.request },
			Kind::Notebook(m) => Self::Notebook { id: m.id, json: m.request },
			Kind::Sqlite(m) => Self::Sqlite { id: m.id, json: m.request },
			Kind::PromptConfig(m) => Self::PromptConfig(from_json(&m.json)?),
			Kind::PromptPreview(m) => Self::PromptPreview(match m.json {
				Some(json) => Some(from_json(&json)?),
				None => None,
			}),
			Kind::File(m) => Self::File(m.try_into()?),
			Kind::Canvas(m) => Self::Canvas(m.try_into()?),
			Kind::Browser(m) => Self::Browser { id: m.id, json: m.json },
			Kind::BrowserAnswer(m) => Self::BrowserAnswer { call: m.call, json: m.json },
			Kind::Browsers(_) => Self::Browsers,
			Kind::Stop(_) => Self::Stop,
			Kind::Screen(m) => Self::Screen {
				id:      m.id,
				request: stencil_screen::proto::Request::decode(&m.request).map_err(screen_error)?,
			},
			Kind::Scrollback(m) => Self::Scrollback { lines: m.lines },
			Kind::Lenses(m) => Self::Lenses { off: m.off },
			Kind::NativePrompt(m) => Self::NativePrompt(m.on),
			Kind::HostSettings(m) => Self::HostSettings { patch: m.patch },
			Kind::Upgrade(m) => Self::Upgrade {
				id:       m.id,
				exe:      m.exe,
				handover: if m.successor {
					Handover::Successor
				} else {
					Handover::InPlace
				},
			},
			Kind::PluginReload(m) => Self::PluginReload { id: m.id, plugin: m.plugin },
			Kind::PluginLocale(m) => Self::PluginLocale(
				stencil_i18n::Locale::parse(&m.tag).map_err(|_| DecodeError::Malformed)?,
			),
			Kind::PluginUiInput(m) => Self::PluginUiInput {
				pane:  m.pane,
				input: tern_plugins::replica::UiInput {
					epoch:    m.epoch,
					headless: m.headless,
					event:    tern_plugins::replica::UiEvent::decode(&m.event)
						.map_err(|_| DecodeError::Malformed)?,
				},
			},
			Kind::PluginUiSync(m) => Self::PluginUiSync { pane: m.pane, headless: m.headless },
			Kind::BundledView(m) => Self::BundledView { view: m.view, packet: m.packet },
			Kind::ViewerSettings(m) => Self::ViewerSettings(m.settings),
			Kind::Hibernate(m) => Self::Hibernate { id: m.id, pane: m.pane },
			Kind::Wake(m) => Self::Wake { id: m.id, pane: m.pane },
			Kind::SetKeepAwake(m) => Self::SetKeepAwake { id: m.id, pane: m.pane, on: m.on },
			Kind::SurfaceChunk(m) => {
				Self::SurfaceChunk { pane: m.pane, snapshot: m.snapshot, chunk: m.chunk }
			},
			Kind::SurfaceSearch(m) => Self::SurfaceSearch {
				id:             m.id,
				pane:           m.pane,
				snapshot:       m.snapshot,
				query:          m.query,
				case_sensitive: m.case_sensitive,
				loaded:         m.loaded,
			},
			Kind::CapCall(m) => Self::CapCall {
				ticket: m.ticket,
				plugin: m.plugin,
				entry:  m.entry,
				pane:   m.pane,
				query:  m.query,
			},
			Kind::BlockEvent(m) => Self::BlockEvent { pane: m.pane, block: m.block, event: m.event },
			Kind::Open(m) => Self::Open { id: m.id, request: m.request },
			Kind::OpenAnswer(m) => Self::OpenAnswer { call: m.call, reply: m.reply },
			Kind::Opens(_) => Self::Opens,
			Kind::Control(m) => Self::Control { id: m.id, line: m.line },
			Kind::ControlAnswer(m) => Self::ControlAnswer { call: m.call, reply: m.reply },
			Kind::Controls(_) => Self::Controls,
			Kind::Restart(m) => Self::Restart { id: m.id },
			Kind::Relaunches(_) => Self::Relaunches,
			Kind::Blobs(m) => Self::Blobs { pane: m.pane, ids: m.ids },
			Kind::Sync(m) => Self::Sync { pane: m.pane, epoch: m.epoch, have: m.have },
			Kind::HistoryPage(m) => Self::HistoryPage {
				pane:       m.pane,
				before:     m.before,
				max:        m.max,
				generation: m.generation,
				request:    m.request,
			},
			Kind::Shown(m) => Self::Shown { panes: m.panes },
			Kind::Checkout(m) => Self::Checkout { pane: m.pane, shown: m.shown },
			Kind::Attention(m) => Self::Attention { on: m.on },
			Kind::Shutdown(m) => Self::Shutdown { id: m.id, confirmed: m.confirmed },
			Kind::Show(m) => Self::Show { id: m.id, what: show_of(m.what)? },
			Kind::PushGrant(m) => Self::PushGrant {
				id:    m.id,
				grant: m.grant.ok_or(DecodeError::Malformed)?.try_into()?,
			},
			Kind::PushRevoke(m) => Self::PushRevoke { grant: m.grant },
			Kind::Presence(m) => Self::Presence { active: m.active },
			Kind::SharedHosts(_) => Self::SharedHosts,
			Kind::WidgetAction(m) => Self::WidgetAction {
				plugin: m.plugin,
				widget: m.widget,
				row:    m.row,
				act:    m.act,
				value:  m.value,
			},
			Kind::PluginMessage(m) => {
				Self::PluginMessage { ticket: m.ticket, plugin: m.plugin, data: m.data }
			},
			Kind::PaneSave(m) => Self::PaneSave { id: m.id, pane: m.pane },
			Kind::PaneCredit(m) => Self::PaneCredit { pane: m.pane, bytes: m.bytes },
			Kind::Record(m) => Self::Record {
				pane:   m.pane,
				action: match enum_of(m.action, request::RecordAction::Unspecified)? {
					request::RecordAction::Start => RecordAction::Start { title: m.title },
					request::RecordAction::Pause => RecordAction::Pause,
					request::RecordAction::Resume => RecordAction::Resume,
					request::RecordAction::Stop => RecordAction::Stop,
					request::RecordAction::Discard | request::RecordAction::Unspecified => {
						RecordAction::Discard
					},
				},
			},
			Kind::LiveAudio(_) => Self::LiveAudio,
			Kind::LiveReply(m) => Self::LiveReply {
				pane:  m.pane,
				call:  m.call,
				op:    live_op_of(m.op)?,
				sdp:   m.sdp,
				error: m.error,
			},
			Kind::LiveEvent(m) => {
				use request::live_event::Event;
				Self::LiveEvent {
					pane:  m.pane,
					call:  m.call,
					event: match m.event.ok_or(DecodeError::Unknown)? {
						Event::Levels(l) => LiveEvent::Levels { input: l.input, output: l.output },
						Event::Ended(e) => LiveEvent::Ended { error: e.error },
					},
				}
			},
		})
	}
}

impl Request {
	/// The message as a frame payload.
	pub fn encode(&self) -> Vec<u8> {
		let _span = tracing::trace_span!("daemon_wire_encode").entered();
		pb::Request::from(self).encode_to_vec()
	}

	/// The message as a whole frame (length prefix and payload), built once.
	///
	/// # Errors
	/// When the payload passes `u32::MAX` bytes.
	pub fn frame(&self) -> io::Result<Bytes> {
		let _span = tracing::trace_span!("daemon_wire_encode").entered();
		encode_frame(&pb::Request::from(self))
	}

	/// Decodes a frame payload; its byte strings are slices of `payload`,
	/// not copies.
	///
	/// # Errors
	/// [`DecodeError::Malformed`] for bytes that are not a request,
	/// [`DecodeError::Unknown`] for a request kind or value this build does
	/// not know.
	pub fn decode(payload: Bytes) -> Result<Self, DecodeError> {
		let _span = tracing::trace_span!("daemon_wire_decode", bytes = payload.len()).entered();
		pb::Request::decode(payload)
			.map_err(|_| DecodeError::Malformed)?
			.try_into()
	}

	/// The screen sharing session this request ends ([`Request::Screen`]
	/// carrying [`Close`](stencil_screen::proto::Request::Close)): the
	/// network service then finishes that session's stream.
	pub const fn closes_screen(&self) -> Option<u64> {
		match self {
			Self::Screen { id, request: stencil_screen::proto::Request::Close } => Some(*id),
			_ => None,
		}
	}
}

impl From<&Reply> for pb::Reply {
	fn from(reply: &Reply) -> Self {
		use reply::Kind;
		let kind = match reply {
			Reply::Welcome {
				ids,
				layout,
				panes,
				identity,
				conn,
				build,
				version,
				plugins,
				window,
				room,
			} => Kind::Welcome(reply::Welcome {
				ids:        *ids,
				layout:     layout.clone(),
				panes:      *panes,
				identity:   Some(pb::Identity::from(identity)),
				conn:       *conn,
				build:      build.clone(),
				version:    *version,
				plugins:    plugins.clone(),
				window:     window.clone(),
				cpus:       room.map(|r| u32::from(r.cpus)),
				memory_mib: room.map(|r| r.memory_mib),
			}),
			Reply::Snapshot { pane, cols, rows, exited, keep_open, screen, instance, restart_id } => {
				Kind::Snapshot(reply::Snapshot {
					pane:       *pane,
					cols:       u32::from(*cols),
					rows:       u32::from(*rows),
					exited:     *exited,
					keep_open:  *keep_open,
					screen:     screen.clone(),
					instance:   *instance,
					restart_id: *restart_id,
				})
			},
			Reply::History { pane, cols, bytes, top, more, generation, request } => {
				Kind::History(reply::History {
					pane:       *pane,
					cols:       u32::from(*cols),
					bytes:      bytes.clone(),
					top:        *top,
					more:       *more,
					generation: *generation,
					request:    *request,
				})
			},
			Reply::Output { pane, bytes, seq, credit } => Kind::Output(reply::Output {
				pane: *pane,
				bytes: bytes.clone(),
				seq: *seq,
				credit: *credit,
				..Default::default()
			}),
			Reply::Blob { pane, id, mime, bytes } => Kind::Blob(reply::Blob {
				pane:  *pane,
				id:    id.clone(),
				mime:  mime.clone(),
				bytes: bytes.clone(),
			}),
			Reply::Image { pane, serial, command, width, height, opaque, pixels } => {
				Kind::Image(reply::Image {
					pane:    *pane,
					serial:  *serial,
					command: command.clone(),
					width:   *width,
					height:  *height,
					opaque:  *opaque,
					pixels:  pixels.clone(),
				})
			},
			&Reply::PaneReceipt { pane, bytes } => {
				Kind::Output(reply::Output { pane, receipt: bytes, ..Default::default() })
			},
			Reply::CheckpointPart { pane, bytes } => Kind::Output(reply::Output {
				pane: *pane,
				bytes: bytes.clone(),
				checkpoint_part: true,
				..Default::default()
			}),
			&Reply::Exited { pane, status } => Kind::Exited(reply::Exited { pane, status }),
			Reply::Layout { json, revision } => {
				Kind::Layout(reply::Layout { json: json.clone(), revision: *revision })
			},
			Reply::Failed { pane, error, terminal, restart_id } => Kind::Failed(reply::Failed {
				pane:       *pane,
				error:      error.clone(),
				terminal:   *terminal,
				restart_id: *restart_id,
			}),
			Reply::Dir { id, root, entries, done, error } => Kind::Dir(reply::Dir {
				id:      *id,
				root:    root.clone(),
				entries: entries.iter().map(reply::Entry::from).collect(),
				done:    *done,
				error:   error.clone(),
			}),
			Reply::Identity(identity) => Kind::Identity(pb::Identity::from(identity)),
			&Reply::KeepOpen { pane, on } => Kind::KeepOpen(reply::KeepOpen { pane, on }),
			&Reply::PasswordInput { pane, on } => {
				Kind::PasswordInput(reply::PasswordInput { pane, on })
			},
			Reply::Tmux { pane, view } => {
				Kind::Tmux(reply::Tmux { pane: *pane, view: view.as_ref().map(reply::TmuxView::from) })
			},
			Reply::PromptValues { pane, values } => {
				Kind::PromptValues(reply::PromptValues { pane: *pane, values: json_of(&**values) })
			},
			Reply::PromptConfig { pane, config } => {
				Kind::PromptConfig(reply::PromptConfig { pane: *pane, json: json_of(config) })
			},
			Reply::Inspect { id, inspect } => Kind::Inspect(reply::Inspect::from((*id, inspect))),
			&Reply::LayoutSwapped { id, swapped, revision } => {
				Kind::LayoutSwapped(reply::LayoutSwapped { id, swapped, revision })
			},
			Reply::Process { id, process } => Kind::Process(reply::Process::from((*id, process))),
			&Reply::Put { id } => Kind::Put(reply::Put { id }),
			Reply::Capture { id, text } => {
				Kind::Capture(reply::Capture { id: *id, text: text.clone() })
			},
			&Reply::Waited { id, status } => Kind::Waited(reply::Waited { id, status }),
			Reply::Error { id, error } => {
				Kind::Error(reply::Error { id: *id, error: error.clone() })
			},
			Reply::Event(event) => Kind::Event(pb::Event::from(event)),
			Reply::Fs { id, event } => {
				Kind::Fs(reply::Fs { id: *id, event: nested(|out| event.encode(out)) })
			},
			Reply::Git { id, json } => Kind::Git(reply::Git { id: *id, reply: json.clone() }),
			Reply::Procs { id, json } => Kind::Procs(reply::Procs { id: *id, reply: json.clone() }),
			Reply::Profile { id, json } => {
				Kind::Profile(reply::Profile { id: *id, reply: json.clone() })
			},
			Reply::Omp { id, json } => Kind::Omp(reply::Omp { id: *id, reply: json.clone() }),
			Reply::Notebook { id, json } => {
				Kind::Notebook(reply::Notebook { id: *id, reply: json.clone() })
			},
			Reply::Sqlite { id, json } => {
				Kind::Sqlite(reply::Sqlite { id: *id, reply: json.clone() })
			},
			Reply::File(reply) => Kind::File(crate::pb::files::Reply::from(reply)),
			Reply::Canvas(reply) => Kind::Canvas(crate::pb::canvas::Reply::from(reply)),
			Reply::Browser { id, json } => {
				Kind::Browser(reply::Browser { id: *id, json: json.clone() })
			},
			Reply::BrowserCall { call, json } => {
				Kind::BrowserCall(reply::BrowserCall { call: *call, json: json.clone() })
			},
			Reply::Screen { id, event } => {
				Kind::Screen(reply::Screen { id: *id, event: nested(|out| event.encode(out)) })
			},
			Reply::Plugins { id, catalog, plugin } => Kind::Plugins(reply::Plugins {
				id:      *id,
				catalog: catalog.clone(),
				plugin:  plugin.clone(),
			}),
			Reply::UiFrame { pane, packet } => {
				Kind::UiFrame(reply::UiFrame { pane: *pane, packet: packet.clone() })
			},
			Reply::BundledFrame { view, packet } => {
				Kind::BundledFrame(reply::BundledFrame { view: *view, packet: packet.clone() })
			},
			Reply::Hibernated {
				pane,
				snapshot,
				title,
				cwd,
				cols,
				rows,
				omp_session_file,
				keep_awake,
				header,
				tail_screen,
				tail_chunks,
				loaded_chunks,
				wake_error,
				instance,
				history_lines,
			} => Kind::Hibernated(reply::Hibernated {
				pane:             *pane,
				snapshot:         *snapshot,
				title:            title.clone(),
				cwd:              cwd.clone(),
				cols:             u32::from(*cols),
				rows:             u32::from(*rows),
				omp_session_file: omp_session_file.clone(),
				keep_awake:       *keep_awake,
				header:           header.clone(),
				tail_screen:      tail_screen.clone(),
				tail_chunks:      *tail_chunks,
				loaded_chunks:    loaded_chunks.clone(),
				wake_error:       wake_error.clone(),
				instance:         *instance,
				history_lines:    *history_lines,
			}),
			&Reply::Waking { pane, instance } => Kind::Waking(reply::Waking { pane, instance }),
			Reply::SleepAnswer { id, pane, error, input } => Kind::SleepAnswer(reply::SleepAnswer {
				pane:  *pane,
				error: error.clone(),
				id:    *id,
				input: *input,
			}),
			&Reply::SleepState { pane, can_sleep, keep_awake } => {
				Kind::SleepState(reply::SleepState { pane, can_sleep, keep_awake })
			},
			Reply::SurfaceChunk { pane, snapshot, chunk, bytes } => {
				Kind::SurfaceChunk(reply::SurfaceChunk {
					pane:     *pane,
					snapshot: *snapshot,
					chunk:    *chunk,
					bytes:    bytes.clone(),
				})
			},
			Reply::SurfaceSearch { id, pane, snapshot, hits } => {
				Kind::SurfaceSearch(reply::SurfaceSearch {
					id:       *id,
					pane:     *pane,
					snapshot: *snapshot,
					hits:     hits
						.iter()
						.map(|h| reply::SurfaceSearchHit {
							chunk:    h.chunk,
							block_id: h.block_id.clone(),
							count:    h.count,
						})
						.collect(),
				})
			},
			Reply::CapAnswer { ticket, ok, value } => Kind::CapAnswer(reply::CapAnswer {
				ticket: *ticket,
				ok:     *ok,
				value:  value.clone(),
			}),
			Reply::PluginAnswer { ticket, ok, value } => Kind::PluginAnswer(reply::PluginAnswer {
				ticket: *ticket,
				ok:     *ok,
				value:  value.clone(),
			}),
			Reply::TmuxCc { pane, view } => {
				Kind::TmuxCc(reply::TmuxCc { pane: *pane, view: view.clone() })
			},
			Reply::LensView { pane, block, view } => {
				Kind::LensView(reply::LensView { pane: *pane, block: *block, view: view.clone() })
			},
			Reply::Effects { effects } => Kind::Effects(reply::Effects { effects: effects.clone() }),
			Reply::Widgets { widgets } => Kind::Widgets(reply::Widgets { widgets: widgets.clone() }),
			Reply::OpenCall { call, request } => {
				Kind::OpenCall(reply::OpenCall { call: *call, request: request.clone() })
			},
			Reply::Open { id, reply } => Kind::Open(reply::Open { id: *id, reply: reply.clone() }),
			Reply::ControlCall { call, line } => {
				Kind::ControlCall(reply::ControlCall { call: *call, line: line.clone() })
			},
			Reply::Control { id, reply } => {
				Kind::Control(reply::Control { id: *id, reply: reply.clone() })
			},
			Reply::Relaunch => Kind::Relaunch(reply::Relaunch {}),
			Reply::RestartFailed { error } => {
				Kind::RestartFailed(reply::RestartFailed { error: error.clone() })
			},
			Reply::Restart { id, windows, failed, kept } => Kind::Restart(reply::Restart {
				id:      *id,
				windows: *windows,
				failed:  *failed,
				kept:    kept.clone(),
			}),
			Reply::Panes { epoch, panes } => {
				Kind::Panes(reply::Panes { epoch: *epoch, panes: panes.clone() })
			},
			Reply::HostSettings { settings, error } => Kind::HostSettings(reply::HostSettings {
				settings: settings.clone(),
				error:    error.clone(),
			}),
			Reply::Attention(summary) => Kind::Attention(reply::Attention::from(summary)),
			Reply::Viewers(viewers) => Kind::Viewers(reply::Viewers {
				keeping: viewers.keeping.clone(),
				losing:  viewers.losing.clone(),
			}),
			Reply::Shutdown { id, outcome } => {
				Kind::Shutdown(reply::Shutdown { id: *id, outcome: Some(outcome.into()) })
			},
			Reply::Quit => Kind::Quit(reply::Quit {}),
			Reply::Show(what) => Kind::Show(reply::Show { what: Some(pb::Show::from(what)) }),
			&Reply::Shown { id, window } => Kind::Shown(reply::Shown { id, window }),
			Reply::PushGrant { id, error } => {
				Kind::PushGrant(reply::PushGrant { id: *id, error: error.clone() })
			},
			Reply::SharedHosts(hosts) => Kind::SharedHosts(reply::SharedHosts {
				hosts: hosts
					.iter()
					.map(|h| reply::shared_hosts::Host {
						address: h.address.clone(),
						name:    h.name.clone(),
					})
					.collect(),
			}),
			&Reply::Synced { pane, seq, lines, replayed, gone, generation, child_pid } => {
				Kind::Synced(reply::Synced { pane, seq, lines, replayed, gone, generation, child_pid })
			},
			Reply::PaneSaved { id, cols, rows, exited, keep_open, screen, history } => {
				Kind::PaneSaved(reply::PaneSaved {
					id:        *id,
					cols:      u32::from(*cols),
					rows:      u32::from(*rows),
					exited:    *exited,
					keep_open: *keep_open,
					screen:    screen.clone(),
					history:   history.clone(),
				})
			},
			&Reply::Recording { pane, state } => {
				use reply::recording::Phase;
				let (phase, elapsed_ms) = state.map_or((Phase::None, 0), |state| {
					let phase = match state.phase {
						RecordPhase::Recording => Phase::Recording,
						RecordPhase::Paused => Phase::Paused,
						RecordPhase::Full => Phase::Full,
					};
					(phase, state.elapsed_ms)
				});
				Kind::Recording(reply::Recording { pane, phase: phase as i32, elapsed_ms })
			},
			Reply::Recorded { pane, cast, error } => Kind::Recorded(reply::Recorded {
				pane:  *pane,
				cast:  cast.clone(),
				error: error.clone(),
			}),
			Reply::LiveCall { pane, call, ask } => {
				let (sdp, muted) = match ask {
					LiveAsk::Answer { sdp } => (sdp.clone(), false),
					&LiveAsk::Mute { muted } => (String::new(), muted),
					LiveAsk::Offer | LiveAsk::Close => (String::new(), false),
				};
				Kind::LiveCall(reply::LiveCall {
					pane: *pane,
					call: call.clone(),
					op: live_op_code(ask.op()),
					sdp,
					muted,
				})
			},
		};
		Self { kind: Some(kind) }
	}
}

impl TryFrom<pb::Reply> for Reply {
	type Error = DecodeError;

	fn try_from(pb: pb::Reply) -> Result<Self, DecodeError> {
		use reply::Kind;
		Ok(match pb.kind.ok_or(DecodeError::Unknown)? {
			Kind::Welcome(m) => Self::Welcome {
				ids:      m.ids,
				layout:   m.layout,
				panes:    m.panes,
				identity: identity_of(m.identity)?,
				conn:     m.conn,
				build:    m.build,
				version:  m.version,
				plugins:  m.plugins,
				window:   m.window,
				room:     match (m.cpus, m.memory_mib) {
					(Some(cpus), Some(memory_mib)) => Some(Room { cpus: u16_of(cpus)?, memory_mib }),
					_ => None,
				},
			},
			Kind::Snapshot(m) => Self::Snapshot {
				pane:       m.pane,
				cols:       u16_of(m.cols)?,
				rows:       u16_of(m.rows)?,
				exited:     m.exited,
				keep_open:  m.keep_open,
				screen:     m.screen,
				instance:   m.instance,
				restart_id: m.restart_id,
			},
			Kind::History(m) => Self::History {
				pane:       m.pane,
				cols:       u16_of(m.cols)?,
				bytes:      m.bytes,
				top:        m.top,
				more:       m.more,
				generation: m.generation,
				request:    m.request,
			},
			Kind::Output(m) if m.checkpoint_part => {
				Self::CheckpointPart { pane: m.pane, bytes: m.bytes }
			},
			Kind::Output(m) if m.receipt != 0 => Self::PaneReceipt { pane: m.pane, bytes: m.receipt },
			Kind::Output(m) => {
				Self::Output { pane: m.pane, bytes: m.bytes, seq: m.seq, credit: m.credit }
			},
			Kind::Blob(m) => Self::Blob { pane: m.pane, id: m.id, mime: m.mime, bytes: m.bytes },
			Kind::Image(m) => Self::Image {
				pane:    m.pane,
				serial:  m.serial,
				command: m.command,
				width:   m.width,
				height:  m.height,
				opaque:  m.opaque,
				pixels:  m.pixels,
			},
			Kind::Exited(m) => Self::Exited { pane: m.pane, status: m.status },
			Kind::Layout(m) => Self::Layout { json: m.json, revision: m.revision },
			Kind::Failed(m) => Self::Failed {
				pane:       m.pane,
				error:      m.error,
				terminal:   m.terminal,
				restart_id: m.restart_id,
			},
			Kind::Dir(m) => Self::Dir {
				id:      m.id,
				root:    m.root,
				entries: m.entries.into_iter().map(Entry::from).collect(),
				done:    m.done,
				error:   m.error,
			},
			Kind::Identity(m) => Self::Identity(m.try_into()?),
			Kind::KeepOpen(m) => Self::KeepOpen { pane: m.pane, on: m.on },
			Kind::PasswordInput(m) => Self::PasswordInput { pane: m.pane, on: m.on },
			Kind::Tmux(m) => {
				Self::Tmux { pane: m.pane, view: m.view.map(TmuxView::try_from).transpose()? }
			},
			Kind::PromptValues(m) => {
				Self::PromptValues { pane: m.pane, values: Arc::new(from_json(&m.values)?) }
			},
			Kind::PromptConfig(m) => {
				Self::PromptConfig { pane: m.pane, config: from_json(&m.json)? }
			},
			Kind::Inspect(m) => {
				let (id, inspect) = m.try_into()?;
				Self::Inspect { id, inspect }
			},
			Kind::LayoutSwapped(m) => {
				Self::LayoutSwapped { id: m.id, swapped: m.swapped, revision: m.revision }
			},
			Kind::Process(m) => {
				let (id, process) = m.into();
				Self::Process { id, process }
			},
			Kind::Put(m) => Self::Put { id: m.id },
			Kind::Capture(m) => Self::Capture { id: m.id, text: m.text },
			Kind::Waited(m) => Self::Waited { id: m.id, status: m.status },
			Kind::Error(m) => Self::Error { id: m.id, error: m.error },
			Kind::Event(m) => Self::Event(m.try_into()?),
			Kind::Fs(m) => Self::Fs {
				id:    m.id,
				event: stencil_files::proto::Event::decode(&m.event).map_err(files_error)?,
			},
			Kind::Git(m) => Self::Git { id: m.id, json: m.reply },
			Kind::Procs(m) => Self::Procs { id: m.id, json: m.reply },
			Kind::Profile(m) => Self::Profile { id: m.id, json: m.reply },
			Kind::Omp(m) => Self::Omp { id: m.id, json: m.reply },
			Kind::Notebook(m) => Self::Notebook { id: m.id, json: m.reply },
			Kind::Sqlite(m) => Self::Sqlite { id: m.id, json: m.reply },
			Kind::File(m) => Self::File(m.try_into()?),
			Kind::Canvas(m) => Self::Canvas(m.try_into()?),
			Kind::Browser(m) => Self::Browser { id: m.id, json: m.json },
			Kind::BrowserCall(m) => Self::BrowserCall { call: m.call, json: m.json },
			Kind::Screen(m) => Self::Screen {
				id:    m.id,
				event: stencil_screen::proto::Event::decode(&m.event).map_err(screen_error)?,
			},
			Kind::Plugins(m) => Self::Plugins { id: m.id, catalog: m.catalog, plugin: m.plugin },
			Kind::UiFrame(m) => Self::UiFrame { pane: m.pane, packet: m.packet },
			Kind::BundledFrame(m) => Self::BundledFrame { view: m.view, packet: m.packet },
			Kind::CapAnswer(m) => Self::CapAnswer { ticket: m.ticket, ok: m.ok, value: m.value },
			Kind::PluginAnswer(m) => {
				Self::PluginAnswer { ticket: m.ticket, ok: m.ok, value: m.value }
			},
			Kind::TmuxCc(m) => Self::TmuxCc { pane: m.pane, view: m.view },
			Kind::Hibernated(m) => Self::Hibernated {
				pane:             m.pane,
				snapshot:         m.snapshot,
				title:            m.title,
				cwd:              m.cwd,
				cols:             u16_of(m.cols)?,
				rows:             u16_of(m.rows)?,
				omp_session_file: m.omp_session_file,
				keep_awake:       m.keep_awake,
				header:           m.header,
				tail_screen:      m.tail_screen,
				tail_chunks:      m.tail_chunks,
				loaded_chunks:    m.loaded_chunks,
				wake_error:       m.wake_error,
				instance:         m.instance,
				history_lines:    m.history_lines,
			},
			Kind::Waking(m) => Self::Waking { pane: m.pane, instance: m.instance },
			Kind::SleepAnswer(m) => {
				Self::SleepAnswer { id: m.id, pane: m.pane, error: m.error, input: m.input }
			},
			Kind::SleepState(m) => Self::SleepState {
				pane:       m.pane,
				can_sleep:  m.can_sleep,
				keep_awake: m.keep_awake,
			},
			Kind::SurfaceChunk(m) => Self::SurfaceChunk {
				pane:     m.pane,
				snapshot: m.snapshot,
				chunk:    m.chunk,
				bytes:    m.bytes,
			},
			Kind::SurfaceSearch(m) => Self::SurfaceSearch {
				id:       m.id,
				pane:     m.pane,
				snapshot: m.snapshot,
				hits:     m
					.hits
					.into_iter()
					.map(|h| SurfaceSearchHit {
						chunk:    h.chunk,
						block_id: h.block_id,
						count:    h.count,
					})
					.collect(),
			},
			Kind::LensView(m) => Self::LensView { pane: m.pane, block: m.block, view: m.view },
			Kind::Effects(m) => Self::Effects { effects: m.effects },
			Kind::Widgets(m) => Self::Widgets { widgets: m.widgets },
			Kind::OpenCall(m) => Self::OpenCall { call: m.call, request: m.request },
			Kind::Open(m) => Self::Open { id: m.id, reply: m.reply },
			Kind::ControlCall(m) => Self::ControlCall { call: m.call, line: m.line },
			Kind::Control(m) => Self::Control { id: m.id, reply: m.reply },
			Kind::Relaunch(_) => Self::Relaunch,
			Kind::RestartFailed(m) => Self::RestartFailed { error: m.error },
			Kind::Restart(m) => {
				Self::Restart { id: m.id, windows: m.windows, failed: m.failed, kept: m.kept }
			},
			Kind::Panes(m) => Self::Panes { epoch: m.epoch, panes: m.panes },
			Kind::HostSettings(m) => Self::HostSettings { settings: m.settings, error: m.error },
			Kind::Attention(m) => Self::Attention(m.try_into()?),
			Kind::Viewers(m) => Self::Viewers(Viewers { keeping: m.keeping, losing: m.losing }),
			// An outcome this build does not know is a newer daemon's.
			Kind::Shutdown(m) => {
				Self::Shutdown { id: m.id, outcome: m.outcome.ok_or(DecodeError::Unknown)?.into() }
			},
			Kind::Quit(_) => Self::Quit,
			Kind::Show(m) => Self::Show(show_of(m.what)?),
			Kind::Shown(m) => Self::Shown { id: m.id, window: m.window },
			Kind::PushGrant(m) => Self::PushGrant { id: m.id, error: m.error },
			Kind::SharedHosts(m) => Self::SharedHosts(
				m.hosts
					.into_iter()
					.map(|h| SharedHost { address: h.address, name: h.name })
					.collect(),
			),
			Kind::Synced(m) => Self::Synced {
				pane:       m.pane,
				seq:        m.seq,
				lines:      m.lines,
				replayed:   m.replayed,
				gone:       m.gone,
				generation: m.generation,
				child_pid:  m.child_pid,
			},
			Kind::PaneSaved(m) => Self::PaneSaved {
				id:        m.id,
				cols:      u16_of(m.cols)?,
				rows:      u16_of(m.rows)?,
				exited:    m.exited,
				keep_open: m.keep_open,
				screen:    m.screen,
				history:   m.history,
			},
			Kind::Recording(m) => {
				use reply::recording::Phase;
				let phase = match Phase::try_from(m.phase).map_err(|_| DecodeError::Unknown)? {
					Phase::None => None,
					Phase::Recording => Some(RecordPhase::Recording),
					Phase::Paused => Some(RecordPhase::Paused),
					Phase::Full => Some(RecordPhase::Full),
				};
				Self::Recording {
					pane:  m.pane,
					state: phase.map(|phase| RecordState { phase, elapsed_ms: m.elapsed_ms }),
				}
			},
			Kind::Recorded(m) => Self::Recorded { pane: m.pane, cast: m.cast, error: m.error },
			Kind::LiveCall(m) => Self::LiveCall {
				pane: m.pane,
				call: m.call,
				ask:  match live_op_of(m.op)? {
					LiveOp::Offer => LiveAsk::Offer,
					LiveOp::Answer => LiveAsk::Answer { sdp: m.sdp },
					LiveOp::Mute => LiveAsk::Mute { muted: m.muted },
					LiveOp::Close => LiveAsk::Close,
				},
			},
		})
	}
}

impl Reply {
	/// A live output with a receipt, sharing the plain replay frame's payload.
	#[cfg(native)]
	pub(in crate::daemon) fn with_output_credit(&self, credit: u64) -> Option<Self> {
		let Self::Output { pane, bytes, seq, .. } = self else {
			return None;
		};
		Some(Self::Output { pane: *pane, bytes: bytes.clone(), seq: *seq, credit })
	}

	/// The message as a frame payload.
	pub fn encode(&self) -> Vec<u8> {
		let _span = tracing::trace_span!("daemon_wire_encode").entered();
		pb::Reply::from(self).encode_to_vec()
	}

	/// The message as a whole frame (length prefix and payload), built once
	/// and shared by every window it goes to.
	///
	/// # Errors
	/// When the payload passes `u32::MAX` bytes.
	pub fn frame(&self) -> io::Result<Bytes> {
		let _span = tracing::trace_span!("daemon_wire_encode").entered();
		encode_frame(&pb::Reply::from(self))
	}

	/// A pane broadcast or replay entry. Check the exact size before
	/// allocating; a disconnected viewer's replay may not admit this frame.
	#[cfg(native)]
	pub(in crate::daemon) fn shared_frame(
		&self,
		limit: usize,
	) -> io::Result<Option<super::super::outbox::SharedFrame>> {
		let _span = tracing::trace_span!("daemon_wire_encode").entered();
		let mut msg = pb::Reply::from(self);
		// Put the payload last (protobuf fields may arrive in any order).
		// Plain replay and live credited output then share the allocation.
		match msg.kind.as_mut() {
			Some(reply::Kind::Output(output)) if !output.bytes.is_empty() => {
				let bytes = std::mem::take(&mut output.bytes);
				frame_with_tail(4, output, 2, bytes, limit)
			},
			Some(reply::Kind::Image(image)) if !image.pixels.is_empty() => {
				let pixels = std::mem::take(&mut image.pixels);
				frame_with_tail(37, image, 7, pixels, limit)
			},
			Some(reply::Kind::Blob(blob)) if !blob.bytes.is_empty() => {
				let bytes = std::mem::take(&mut blob.bytes);
				frame_with_tail(36, blob, 4, bytes, limit)
			},
			_ => {
				let len = msg.encoded_len();
				if len.checked_add(4).is_none_or(|size| size > limit) {
					return Ok(None);
				}
				Ok(Some(encode_sized_frame(&msg, len)?.into()))
			},
		}
	}

	/// Decodes a frame payload; its byte strings are slices of `payload`,
	/// not copies.
	///
	/// # Errors
	/// [`DecodeError::Malformed`] for bytes that are not a reply,
	/// [`DecodeError::Unknown`] for a reply kind or value this build does
	/// not know.
	pub fn decode(payload: Bytes) -> Result<Self, DecodeError> {
		let _span = tracing::trace_span!("daemon_wire_decode", bytes = payload.len()).entered();
		pb::Reply::decode(payload)
			.map_err(|_| DecodeError::Malformed)?
			.try_into()
	}

	/// The stream the reply travels on over a network link; `None` for
	/// control traffic.
	///
	/// The network service routes each pane's replies (snapshot, blobs,
	/// images, output, exit, failure, keep-open, password input, prompt
	/// values and config, lens views), each pane's scrollback, and each screen
	/// session's frames and other events to separate streams. Sound packets have
	/// their own higher-priority stream so they never wait behind frames.
	pub const fn route(&self) -> Option<Route> {
		match self {
			Self::History { pane, .. } | Self::SurfaceChunk { pane, .. } => {
				Some(Route::History(*pane))
			},
			Self::Snapshot { pane, .. }
			| Self::Blob { pane, .. }
			| Self::Image { pane, .. }
			| Self::Output { pane, .. }
			| Self::PaneReceipt { pane, .. }
			| Self::CheckpointPart { pane, .. }
			| Self::Exited { pane, .. }
			| Self::Failed { pane, .. }
			| Self::KeepOpen { pane, .. }
			| Self::PasswordInput { pane, .. }
			| Self::Tmux { pane, .. }
			| Self::PromptValues { pane, .. }
			| Self::PromptConfig { pane, .. }
			| Self::UiFrame { pane, .. }
			| Self::Hibernated { pane, .. }
			| Self::SleepState { pane, .. }
			| Self::Waking { pane, .. }
			| Self::LensView { pane, .. }
			| Self::Synced { pane, .. } => Some(Route::Pane(*pane)),
			Self::Screen { id, event: stencil_screen::proto::Event::Audio { .. } } => {
				Some(Route::Audio(*id))
			},
			Self::Screen { id, .. } => Some(Route::Screen(*id)),
			_ => None,
		}
	}
}

impl From<&ResumeRecord> for pb::ResumeRecord {
	fn from(record: &ResumeRecord) -> Self {
		Self {
			pid:           record.pid,
			argv:          record.argv.clone(),
			cwd:           record.cwd.clone(),
			process_cwd:   record.process_cwd.clone(),
			first_process: record.first_process,
			ancestors:     record.ancestors.clone(),
			user:          record.user.clone(),
			started:       record.started,
			exited_at_ms:  record.exited_at_ms,
		}
	}
}

impl From<pb::ResumeRecord> for ResumeRecord {
	fn from(pb: pb::ResumeRecord) -> Self {
		Self {
			pid:           pb.pid,
			argv:          pb.argv,
			cwd:           pb.cwd,
			process_cwd:   pb.process_cwd,
			first_process: pb.first_process,
			ancestors:     pb.ancestors,
			user:          pb.user,
			started:       pb.started,
			exited_at_ms:  pb.exited_at_ms,
		}
	}
}

impl From<&PaneState> for pb::PaneState {
	fn from(pane: &PaneState) -> Self {
		Self {
			pane:               pane.pane,
			program:            pane.program.clone(),
			args:               pane.args.clone(),
			omp_session_file:   pane.omp_session_file.clone(),
			acp_session:        pane.acp_session.clone(),
			command:            pane.command.clone(),
			cut_off:            pane.cut_off,
			resume:             pane.resume.iter().map(pb::ResumeRecord::from).collect(),
			saved_at_ms:        pane.saved_at_ms,
			hibernated:         pane.hibernated,
			keep_awake:         pane.keep_awake,
			hibernate_snapshot: pane.hibernate_snapshot.clone(),
			hibernate_draft:    pane.hibernate_draft.clone(),
			cwd:                pane.cwd.clone(),
			width:              u32::from(pane.width),
			height:             u32::from(pane.height),
			identity:           Some(pb::Identity::from(&pane.identity)),
			cols:               u32::from(pane.cols),
			rows:               u32::from(pane.rows),
			exited:             pane.exited,
			keep_open:          pane.keep_open,
			prompt:             pane.prompt.map(prompt_code),
			screen:             pane.screen.clone(),
			history:            pane.history.clone(),
			plugin:             pane.plugin.as_ref().map(pb::PluginLaunch::from),
			limits:             pane.limits.as_ref().map(pb::TabLimits::from),
		}
	}
}

impl TryFrom<pb::PaneState> for PaneState {
	type Error = DecodeError;

	fn try_from(pb: pb::PaneState) -> Result<Self, DecodeError> {
		Ok(Self {
			pane:               pb.pane,
			program:            pb.program,
			args:               pb.args,
			omp_session_file:   pb.omp_session_file,
			acp_session:        pb.acp_session,
			command:            pb.command,
			cut_off:            pb.cut_off,
			resume:             pb.resume.into_iter().map(ResumeRecord::from).collect(),
			saved_at_ms:        pb.saved_at_ms,
			hibernated:         pb.hibernated,
			keep_awake:         pb.keep_awake,
			hibernate_snapshot: pb.hibernate_snapshot,
			hibernate_draft:    pb.hibernate_draft,
			cwd:                pb.cwd,
			width:              u16_of(pb.width)?,
			height:             u16_of(pb.height)?,
			identity:           identity_of(pb.identity)?,
			cols:               u16_of(pb.cols)?,
			rows:               u16_of(pb.rows)?,
			exited:             pb.exited,
			keep_open:          pb.keep_open,
			prompt:             pb.prompt.as_deref().map(prompt_of),
			screen:             pb.screen,
			history:            pb.history,
			plugin:             pb.plugin.map(PluginLaunch::from),
			limits:             limits_of(pb.limits)?,
		})
	}
}

impl From<&State> for pb::State {
	fn from(state: &State) -> Self {
		Self {
			next_block: state.next_block,
			layouts:    state.layouts.clone(),
			theme:      Some(pb::Theme::from(&state.theme)),
			surfaces:   state.surfaces.map(pb::SurfaceEnv::from),
			panes:      state.panes.iter().map(pb::PaneState::from).collect(),
		}
	}
}

impl TryFrom<pb::State> for State {
	type Error = DecodeError;

	fn try_from(pb: pb::State) -> Result<Self, DecodeError> {
		Ok(Self {
			next_block: pb.next_block,
			layouts:    pb.layouts,
			theme:      pb
				.theme
				.map_or_else(|| Ok(Theme::default()), Theme::try_from)?,
			surfaces:   pb.surfaces.map(SurfaceEnv::from),
			panes:      pb
				.panes
				.into_iter()
				.map(PaneState::try_from)
				.collect::<Result<_, _>>()?,
		})
	}
}
