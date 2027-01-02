use std::path::PathBuf;

use tern_plugins::manifest;

use super::*;
use crate::{
	attention::AttentionState,
	session::Session,
	settings::{Settings, TabOrientation},
};

#[test]
fn tab_items_keep_the_pressed_hosts_ids_and_retire_with_the_registration() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), dir.path().into(), true));
	let local = app.session.space;
	let host = app.session.stage_host("me@devbox").expect("host");
	let space = app.session.new_space_on(host, Some(String::from("remote")));
	let tab = app.session.tab().expect("remote tab");
	let (id, pane) = (tab.id, tab.focus);
	app.session.new_tab();
	let second = app.session.tab().expect("second remote tab").id;
	app.session.switch_space(local);
	let entry = r#"
		local tern = require("tern")
		heard = {}
		local function hear(info, cx)
			local tab = info.tab
			assert(cx.session:focused() ~= tab.pane)
			assert(tab == info.selection[1])
			table.insert(heard, `{info.host}|{tab.session}|{tab.id}|{tab.pane}`)
			if #info.selection > 1 then
				table.insert(heard, tostring(info.selection[2].id))
			end
		end
		local add = tern.chrome.tab_item
		assert(not pcall(add, { id = "bad id", title = "Invalid", run = hear }))
		add({ id = "test", title = "Old", run = error })
		add({ id = "hidden", title = "Broken", available = function() error("no") end, run = hear })
		add({ id = "fail", title = "Fail", run = function() error("failed") end })
		add({ id = "test", title = "New", run = hear })
	"#;
	load_entry(&mut app, dir.path(), "probe", entry);
	let items = app.plugins.tab_items(&app.session, id, &[second, id]);
	assert_eq!(items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["New", "Fail"]);
	items[1].action.run(&mut app);
	items[0].action.run(&mut app);
	let name = &app.session.host(host).expect("remote").name;
	assert_eq!(plugin_strings(&app, "heard"), [
		format!("{name}|{}|{}|{}", lua_id(space), lua_id(id), lua_id(pane)),
		lua_id(second).to_string()
	]);
	assert_eq!(app.session.space, local);

	app.plugins = Window::default();
	assert!(app.plugins.tab_items(&app.session, id, &[]).is_empty());
	items[0].action.run(&mut app);
	load_entry(&mut app, dir.path(), "probe", entry);
	items[0].action.run(&mut app);
	assert!(plugin_strings(&app, "heard").is_empty(), "old click after reload");
	let fresh = app.plugins.tab_items(&app.session, id, &[]);
	fresh[0].action.run(&mut app);
	assert_eq!(plugin_strings(&app, "heard").len(), 1);
}

#[test]
fn a_slow_tab_item_check_toasts_and_reports_its_pause_in_an_idle_window() {
	let dir = tempfile::tempdir().expect("tmp");
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("budget", function(ev) table.insert(heard, ev.hook .. ":" .. ev.state) end)
		tern.chrome.tab_item({ id = "slow", title = "Slow", run = function() end,
			available = function() while true do end end })
	"#,
	);
	let mut app = event_app(vec![probe]);
	let id = app.session.tab().expect("tab").id;
	let frame = |app: &mut Tern, now| {
		let _ = stencil_window::Doc::tick(app, now);
		stencil_window::update(app, now);
	};
	frame(&mut app, 0.0);
	frame(&mut app, 16.0);
	assert!(app.plugins.tab_items(&app.session, id, &[]).is_empty());
	frame(&mut app, 32.0);
	assert_eq!(plugin_strings(&app, "heard"), ["available chrome.tab_item slow:paused"]);
	assert!(
		app.ui
			.query_all(".toast")
			.expect("selector")
			.iter()
			.any(|&n| {
				app.ui
					.text_content(n)
					.contains("available chrome.tab_item slow")
			})
	);
}

#[test]
fn tab_items_with_the_same_id_in_different_plugins_are_independent() {
	let dir = tempfile::tempdir().expect("tmp");
	let alpha = start(
		dir.path(),
		"alpha",
		r#"
		local tern = require("tern")
		tern.chrome.tab_item({ id = "say", title = "Alpha", run = function() error("failed") end })
	"#,
	);
	let beta = start(
		dir.path(),
		"beta",
		r#"
		local tern = require("tern")
		heard = {}
		tern.chrome.tab_item({ id = "say", title = "Beta", run = function(info)
			table.insert(heard, tostring(info.tab.id))
		end })
	"#,
	);
	let mut app = event_app(vec![alpha, beta]);
	let id = app.session.tab().expect("tab").id;
	let items = app.plugins.tab_items(&app.session, id, &[]);
	assert_eq!(items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["Alpha", "Beta"]);
	items[0].action.run(&mut app);
	items[1].action.run(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[1]), [lua_id(id).to_string()]);
}

#[test]
fn tab_items_never_retarget_a_closed_selection_or_a_replaced_item() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), dir.path().into(), true));
	app.session.new_tab();
	let (a, b) = (app.session.tabs[0].id, app.session.tabs[1].id);
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		local function register(title)
			tern.chrome.tab_item({ id = "say", title = title, run = function(info)
				table.insert(heard, title .. ":" .. tostring(info.tab.id))
			end })
		end
		register("Old")
		tern.command({ id = "change", title = "Change", run = function() register("New") end })
	"#,
	);
	let items = app.plugins.tab_items(&app.session, a, &[]);
	assert!(run_action(&mut app, "plugin.probe.change"));
	items[0].action.run(&mut app);
	let one = app.plugins.tab_items(&app.session, a, &[]);
	let many = app.plugins.tab_items(&app.session, b, &[a, b]);
	app.session.move_tab_to(a, 1);
	one[0].action.run(&mut app);
	app.session.close_tab(1);
	one[0].action.run(&mut app);
	many[0].action.run(&mut app);

	let before_split = app.plugins.tab_items(&app.session, b, &[]);
	app.session.split(crate::layout::Axis::Row);
	before_split[0].action.run(&mut app);
	let before_move = app.plugins.tab_items(&app.session, b, &[]);
	let other = app.session.new_space(Some(String::from("other")));
	assert!(app.session.move_tab_to_space(b, other));
	before_move[0].action.run(&mut app);
	assert_eq!(plugin_strings(&app, "heard"), [format!("New:{}", lua_id(a))]);
}

/// A title function labels the row by what was pressed, as one toggle for
/// pinning and unpinning needs; one that fails hides only its own row.
#[test]
fn a_menu_items_title_function_reads_what_was_pressed() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), dir.path().into(), true));
	app.session.new_tab();
	let (a, b) = (app.session.tabs[0].id, app.session.tabs[1].id);
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		local pinned = {}
		local function noop() end
		assert(not pcall(tern.chrome.tab_item, { id = "none", run = noop }))
		tern.chrome.tab_item({ id = "raises", title = function() error("no") end, run = noop })
		tern.chrome.tab_item({ id = "nil", title = noop, run = noop })
		tern.chrome.tab_item({
			id = "pin",
			title = function(info) return pinned[info.tab.id] and "Unpin tab" or "Pin tab" end,
			run = function(info) pinned[info.tab.id] = not pinned[info.tab.id] end,
		})
	"#,
	);
	let titles = |app: &Tern, id| {
		let items = app.plugins.tab_items(&app.session, id, &[]);
		items.into_iter().map(|i| i.title).collect::<Vec<_>>()
	};
	assert_eq!(titles(&app, a), ["Pin tab"]);
	app.plugins.tab_items(&app.session, a, &[])[0]
		.action
		.run(&mut app);
	assert_eq!(titles(&app, a), ["Unpin tab"]);
	assert_eq!(titles(&app, b), ["Pin tab"]);
}

/// A session's item gets the session pressed, not the current one, and a
/// click after that session closed does nothing.
#[test]
fn session_items_keep_the_pressed_session_until_it_closes() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), dir.path().into(), true));
	let first = app.session.space;
	let tab = app.session.tab().expect("tab").id;
	let host = app.session.host(hosts::host_of(first)).expect("host");
	let host = host.name.clone();
	app.session.rename_space(first, "work".into());
	app.session.set_locked(first, true);
	let second = app.session.new_space(Some(String::from("other")));
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.chrome.tab_item({ id = "say", title = "Tab", run = error })
		tern.chrome.session_item({
			id = "say",
			title = function(info) return "Say " .. info.session.name end,
			available = function(info) return not info.session.current end,
			run = function(info, cx)
				local s = info.session
				assert(cx ~= nil)
				table.insert(heard, `{info.host}|{s.id}|{s.name}|{s.locked}|{table.concat(s.tabs, ",")}`)
			end,
		})
	"#,
	);
	assert!(
		app.plugins.session_items(&app.session, second).is_empty(),
		"the current session is filtered out"
	);
	let items = app.plugins.session_items(&app.session, first);
	assert_eq!(items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["Say work"]);
	items[0].action.run(&mut app);
	let expected = [format!("{host}|{}|work|true|{}", lua_id(first), lua_id(tab))];
	assert_eq!(plugin_strings(&app, "heard"), expected);
	assert_eq!(app.session.space, second);

	app.session.set_locked(first, false);
	app.session.close_space(first);
	assert!(app.session.space_of(first).is_none());
	items[0].action.run(&mut app);
	assert_eq!(plugin_strings(&app, "heard"), expected, "a click after the session closed");
}

/// A Files pane button registered again under its id keeps its place
/// with the new title and run; an unknown icon reads as `puzzle`; a
/// click hands the handler the pane's folder, host, tab and selection
/// and a `cx`, and what it registers meanwhile shows once it returns.
#[test]
fn files_buttons_replace_by_id_and_run_with_the_panes_folder_and_selection() {
	let dir = tempfile::tempdir().expect("tmp");
	let entry = r#"
		local tern = require("tern")
		local function noop() end
		local ok, err = pcall(tern.files.button, { id = "bad id", title = "x", run = noop })
		assert(not ok and string.find(tostring(err), "bad id", 1, true))
		tern.files.button({ id = "probe", title = "First", run = noop })
		tern.files.button({ id = "plain", title = "Plain", icon = "no-such-icon", run = noop })
		tern.files.button({
			id = "probe",
			title = "Probe",
			icon = "sparkle",
			run = function(files, cx)
				assert(cx ~= nil, "a cx follows the pane")
				tern.files.button({
					id = "probe",
					title = string.format("%s|%s|%s|%s", files.root, files.host, files.tab,
						table.concat(files.selection, ",")),
					icon = "sparkle",
					run = noop,
				})
			end,
		})
	"#;
	std::fs::write(dir.path().join("window.luau"), entry).expect("entry");
	let package = Package {
		dir: dir.path().to_path_buf(),
		manifest: manifest::Manifest {
			schema: 1,
			id: String::from("probe"),
			name: String::from("Probe"),
			version: String::from("0.1.0"),
			window: Some(String::from("window.luau")),
			..manifest::Manifest::default()
		},
		..Package::default()
	};
	let paths = Paths { plugins: dir.path().to_path_buf(), data: dir.path().join("data") };
	let plugin = WindowPlugin::start(
		&package,
		Sources::read(&package, "window.luau", &paths).expect("the entry reads"),
		&paths,
		"test",
		stencil_thread::Wake::Noop,
		Clock::default(),
		&Children::default(),
	)
	.expect("the entry loads");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.plugins = Window {
		registry: Registry { plugins: vec![plugin], live: true, ..Registry::default() },
		..Window::default()
	};
	app.plugins.rebuild();
	let button = |id: &str, title: &str, icon: &str| PaneButton {
		plugin: String::from("probe"),
		id:     id.to_owned(),
		title:  title.to_owned(),
		icon:   icon.to_owned(),
	};
	assert_eq!(app.plugins.files_buttons(), [
		button("probe", "Probe", "sparkle"),
		button("plain", "Plain", "puzzle"),
	]);

	let files = FilesInput {
		root:      Some(String::from("/work")),
		host:      String::from("box"),
		selection: vec![String::from("/work/a.rs"), String::from("/work/docs")],
		tab:       "files",
	};
	assert!(files_button(&mut app, "probe", "probe", &files));
	assert_eq!(
		app.plugins.files_buttons()[0].title,
		"/work|box|files|/work/a.rs,/work/docs",
		"the handler saw the pane, and its registration took effect when it returned"
	);
	assert!(!files_button(&mut app, "probe", "missing", &files), "no such button");
	assert!(!files_button(&mut app, "nobody", "probe", &files), "no such plugin");
}

/// Locale callbacks get a fresh context and can replace localized
/// registrations; the next formatter call uses the new locale even if nothing
/// re-registered.
#[test]
fn locale_change_updates_lua_and_invalidates_cached_chrome() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	let entry = r#"
		local tern = require("tern")
		tern.i18n.load({
			en = {label = "Hello"},
			ar = {label = "مرحبا"},
			fr = {label = "Bonjour"},
		})
		local function noop() end
		local function register(keys)
			local title = tern.i18n.t("label")
			tern.command({id = "probe", title = title, description = title .. "!", keys = keys, run = noop})
			tern.files.button({id = "probe", title = title, run = noop})
		end
		register({"Alt+1"})
		tern.bind("Alt+2", "plugin.probe.probe")
		local reported = ""
		tern.chrome.window_title(function() return tern.i18n.t("label") .. reported end)
		local last
		tern.on("locale", function(ev, cx)
			assert(cx ~= nil and cx ~= last)
			last = cx
			assert(ev.locale == tern.i18n.locale() and ev.dir == tern.i18n.dir())
			if ev.locale == "ar" then
				assert(ev.prev == "en" and ev.dir == "rtl")
				register({"Alt+3"})
			else
				assert(ev.prev == "ar" and ev.locale == "fr" and ev.dir == "ltr")
			end
			reported = "/" .. ev.locale
		end)
	"#;
	with_locale(Locale::EN, || {
		load_entry(&mut app, dir.path(), "probe", entry);
		let win = WinInput::of(&app.session);
		assert_eq!(app.plugins.window_title(&win).as_deref(), Some("Hello"));
		assert_eq!(app.plugins.commands()[0].title, "Hello");
		assert_eq!(app.plugins.files_buttons()[0].title, "Hello");

		let ar = Locale::parse("ar").expect("Arabic locale");
		locale_changed(&mut app, &Locale::EN, &ar);
		assert_eq!(app.plugins.window_title(&win).as_deref(), Some("مرحبا/ar"));
		assert_eq!(app.plugins.commands().len(), 1);
		assert_eq!(app.plugins.commands()[0].title, "مرحبا");
		assert_eq!(app.plugins.commands()[0].description.as_deref(), Some("مرحبا!"));
		assert_eq!(app.plugins.files_buttons().len(), 1);
		assert_eq!(app.plugins.files_buttons()[0].title, "مرحبا");
		let chords = app
			.plugins
			.keys()
			.binds
			.iter()
			.map(|(chord, _)| chord.as_str());
		assert!(chords.eq(["Alt+2", "Alt+3"]));

		let fr = Locale::parse("fr").expect("French locale");
		locale_changed(&mut app, &ar, &fr);
		assert!(app.plugins.chrome.redraw);
		assert_eq!(app.plugins.window_title(&win).as_deref(), Some("Bonjour/fr"));
	});
}

/// The vertical sidebar's rows take their titles from
/// `tern.chrome.tab_title`, as the horizontal tabs do.
#[test]
fn the_tab_title_formatter_titles_the_vertical_sidebar() {
	let dir = tempfile::tempdir().expect("tmp");
	let entry = r#"
		local tern = require("tern")
		tern.chrome.tab_title(function(tab) return "Formatted" end)
	"#;
	std::fs::write(dir.path().join("window.luau"), entry).expect("entry");
	let package = Package {
		dir: dir.path().to_path_buf(),
		manifest: manifest::Manifest {
			schema: 1,
			id: String::from("titles"),
			name: String::from("Titles"),
			version: String::from("0.1.0"),
			window: Some(String::from("window.luau")),
			..manifest::Manifest::default()
		},
		..Package::default()
	};
	let paths = Paths { plugins: dir.path().to_path_buf(), data: dir.path().join("data") };
	let plugin = WindowPlugin::start(
		&package,
		Sources::read(&package, "window.luau", &paths).expect("the entry reads"),
		&paths,
		"test",
		stencil_thread::Wake::Noop,
		Clock::default(),
		&Children::default(),
	)
	.expect("the entry loads");
	let settings =
		Settings { tabs: crate::settings::TabOrientation::Vertical, ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.plugins = Window {
		registry: Registry { plugins: vec![plugin], live: true, ..Registry::default() },
		..Window::default()
	};
	app.plugins.rebuild();
	app.render();
	let labels: Vec<String> = app
		.ui
		.query_all(".tn-vt [aria-label]")
		.expect("parses")
		.into_iter()
		.filter_map(|n| app.ui.attr(n, "aria-label")?.text().map(|t| t.into_owned()))
		.collect();
	assert!(
		labels.iter().any(|l| l.starts_with("Formatted")),
		"a sidebar row shows the formatted title: {labels:?}"
	);
}

fn start(dir: &std::path::Path, id: &str, entry: &str) -> WindowPlugin {
	let root = dir.join(id);
	std::fs::create_dir_all(&root).expect("dir");
	std::fs::write(root.join("window.luau"), entry).expect("entry");
	let package = Package {
		dir: root.clone(),
		manifest: manifest::Manifest {
			schema: 1,
			id: id.to_owned(),
			name: id.to_owned(),
			version: String::from("0.1.0"),
			window: Some(String::from("window.luau")),
			..manifest::Manifest::default()
		},
		..Package::default()
	};
	let paths = Paths { plugins: dir.to_path_buf(), data: root.join("data") };
	WindowPlugin::start(
		&package,
		Sources::read(&package, "window.luau", &paths).expect("the entry reads"),
		&paths,
		"test",
		stencil_thread::Wake::Noop,
		Clock::manual(),
		&Children::default(),
	)
	.expect("the entry loads")
}

#[test]
fn timer_bursts_yield_to_other_plugins_and_resume_in_order() {
	let dir = tempfile::tempdir().unwrap();
	let alpha = start(
		dir.path(),
		"alpha",
		&format!(
			r#"
		local tern = require("tern")
		results = {{}}
		for i = 1, {} do
			tern.timer(0, function(cx)
				table.insert(results, i)
				if i == 1 then
					tern.timer(0, function() table.insert(results, -1) end)
				end
			end)
		end
	"#,
			2 * READY_BATCH + 1
		),
	);
	let beta = start(
		dir.path(),
		"beta",
		r#"
		local tern = require("tern")
		tern.timer(0, function() fired = true end)
	"#,
	);
	let results: Table = alpha.vm.lua().globals().get("results").unwrap();
	let other = beta.vm.lua().globals();
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.plugins.registry.plugins = vec![alpha, beta];
	app.plugins.registry.live = true;

	assert!(poll(&mut app).is_some());
	assert!(results.raw_len() > 0 && results.raw_len() < 2 * READY_BATCH + 1);
	assert!(poll(&mut app).is_some());
	assert!(other.get::<bool>("fired").unwrap(), "a busy plugin must not starve its neighbour");
	for _ in 0..5 {
		if poll(&mut app).is_none() {
			break;
		}
	}
	let mut expected: Vec<i64> = (1..=2 * READY_BATCH as i64 + 1).collect();
	expected.push(-1);
	assert_eq!(
		results
			.sequence_values::<i64>()
			.collect::<mlua::Result<Vec<_>>>()
			.unwrap(),
		expected
	);
}

/// A burst of session events (busy panes retitling) is handed out a turn per
/// poll, each poll asking for the next at once, and every event reaches its
/// handler, in order.
#[test]
fn event_bursts_yield_between_polls_and_arrive_in_order() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("title", function(ev, cx) table.insert(heard, ev.title) end)
	"#,
	);
	let heard: Table = probe.vm.lua().globals().get("heard").unwrap();
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.plugins.registry.plugins = vec![probe];
	app.plugins.registry.live = true;
	let pane = app.session.focus_id().expect("a pane");
	// A new session's own events (its first pane and tab) go out first, so
	// the burst starts a turn of its own.
	for _ in 0..5 {
		if poll(&mut app).is_none() {
			break;
		}
	}
	assert_eq!(heard.raw_len(), 0);
	let titles: Vec<String> = (0..=2 * READY_BATCH).map(|n| n.to_string()).collect();
	app.session.plugin.events.extend(
		titles
			.iter()
			.map(|title| Event::Title { pane, title: title.clone() }),
	);

	assert!(poll(&mut app).is_some(), "the rest asks for the next poll at once");
	assert_eq!(heard.raw_len(), READY_BATCH, "one turn of events per poll");
	for _ in 0..5 {
		if poll(&mut app).is_none() {
			break;
		}
	}
	assert_eq!(
		heard
			.sequence_values::<String>()
			.collect::<mlua::Result<Vec<_>>>()
			.unwrap(),
		titles
	);
}

/// Start with an empty batch, without firing the plugins' first timers.
fn event_app(plugins: Vec<WindowPlugin>) -> Tern {
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.session.plugin.events.clear();
	app.plugins.registry.plugins = plugins;
	app.plugins.registry.live = true;
	app
}

fn titles(count: usize) -> impl Iterator<Item = Event> {
	(0..count).map(|n| Event::Title { pane: 1, title: n.to_string() })
}

fn heard(plugin: &WindowPlugin) -> Vec<String> {
	plugin
		.vm
		.lua()
		.globals()
		.get::<Table>("heard")
		.unwrap()
		.sequence_values::<String>()
		.collect::<mlua::Result<_>>()
		.unwrap()
}

#[test]
fn git_annotation_clicks_deliver_the_path_only_to_the_note_owner() {
	let dir = tempfile::tempdir().unwrap();
	let entry = r#"
		local tern = require("tern")
		heard = {}
		tern.on("annotation", function(ev, cx)
			table.insert(heard, `{ev.pane}:{ev.id}:{ev.act}:{ev.path or "-"}`)
			return true
		end)
		tern.on("annotation", function()
			table.insert(heard, "unexpected second handler")
		end)
	"#;
	let mut app =
		event_app(vec![start(dir.path(), "other", entry), start(dir.path(), "owner", entry)]);
	let pane = app.session.focus_id().unwrap();
	super::super::notes::git_event(&mut app, pane, "owner", "git", "src/[odd].rs");
	super::super::notes::event(
		&mut app,
		pane,
		"owner",
		"surface",
		tern_surface::notes::NoteAct::Leave,
	);
	assert!(heard(&app.plugins.registry.plugins[0]).is_empty());
	assert_eq!(heard(&app.plugins.registry.plugins[1]), [
		format!("{}:git:click:src/[odd].rs", lua_id(pane)),
		format!("{}:surface:leave:-", lua_id(pane)),
	]);
}

#[test]
fn unsubscribed_titles_do_not_delay_focus() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("focus", function(ev) table.insert(heard, tostring(ev.pane)) end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.plugin.events.extend(titles(2 * EVENT_LIMIT));
	app.session
		.plugin
		.events
		.push(Event::Focus { pane: 42, tab: 1 });
	let _ = poll(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["42"]);
}

#[test]
fn event_pressure_keeps_the_latest_state_per_pane_in_place() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("title", function(ev) table.insert(heard, ev.title) end)
		tern.on("cwd", function(ev) table.insert(heard, ev.path) end)
		tern.on("status_changed", function(ev) table.insert(heard, ev.state) end)
		tern.on("focus", function() table.insert(heard, "focus") end)
		tern.on("pane_closed", function() table.insert(heard, "closed") end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.plugin.events.extend(titles(3 * EVENT_LIMIT));
	app.session.plugin.events.extend([
		Event::Cwd { pane: 1, path: "old".into() },
		Event::Title { pane: 2, title: "other".into() },
		Event::StatusChanged { pane: 1, state: AttentionState::Working },
		Event::Focus { pane: 1, tab: 1 },
		Event::StatusChanged { pane: 1, state: AttentionState::Waiting },
		Event::Cwd { pane: 1, path: "new".into() },
		Event::Title { pane: 1, title: "last".into() },
		Event::PaneClosed { pane: 1 },
	]);
	let _ = poll(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), [
		"other",
		"focus",
		"waiting_input",
		"new",
		"last",
		"closed"
	]);
}

/// A plugin that reads the panes, then follows `status_changed`, hears
/// every state a program goes through, and the panes read the same after.
#[test]
fn a_panes_status_reads_as_status_changed_told_it() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		local function name(s) return if s then s.state .. ":" .. tostring(s.outcome) else "none" end
		tern.on("status_changed", function(ev, cx)
			table.insert(heard, name(ev) .. " " .. name(cx.session:pane(ev.pane).status))
		end)
		tern.on("focus", function(_, cx)
			for _, p in cx.session:panes() do table.insert(heard, p.kind .. " " .. name(p.status)) end
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	let pane = app.session.focus_id().expect("a pane");
	let feed = stencil_term::Inbox::new();
	let screen = stencil_term::Screen::new(80, 24);
	app.session.pane_mut(pane).expect("the pane").term =
		Some(stencil_term::Terminal::remote(screen, crate::session::tests::Played, &feed));
	let mut told = |output: &str| {
		feed.push(output.as_bytes());
		app.session.poll();
		app.session
			.plugin
			.events
			.retain(|event| matches!(event, Event::StatusChanged { .. }));
		app.session
			.plugin
			.events
			.push(Event::Focus { pane, tab: 1 });
		let _ = poll(&mut app);
		let plugin = &app.plugins.registry.plugins[0];
		let all = heard(plugin);
		plugin.vm.lua().load("heard = {}").exec().unwrap();
		all
	};
	assert_eq!(told(""), ["terminal idle:nil"]);
	assert_eq!(told("\x1b]7501;state=blocked\x07"), [
		"waiting_input:nil waiting_input:nil",
		"terminal waiting_input:nil"
	]);
	assert_eq!(told("\x1b]7501;state=working\x07\x1b]7501;state=done\x07"), [
		"working:nil idle:done",
		"idle:done idle:done",
		"terminal idle:done"
	]);
	assert_eq!(told("\x1b]7501;state=error\x07"), ["idle:error idle:error", "terminal idle:error"]);
}

#[test]
fn command_flood_is_bounded_and_yields_to_timers_and_lifecycle() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("command_started", function(ev) table.insert(heard, ev.line) end)
		tern.on("tab_closed", function() table.insert(heard, "tab") end)
		tern.on("pane_closed", function() table.insert(heard, "pane") end)
		tern.timer(0, function() fired = #heard end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session
		.plugin
		.events
		.extend((0..3 * EVENT_LIMIT).map(|n| Event::CommandStarted {
			pane: 1,
			line: n.to_string(),
			cwd:  None,
		}));
	app.session
		.plugin
		.events
		.extend([Event::TabClosed { tab: 1 }, Event::PaneClosed { pane: 1 }]);
	assert!(poll(&mut app).is_some());
	let globals = app.plugins.registry.plugins[0].vm.lua().globals();
	assert_eq!(globals.get::<usize>("fired").unwrap(), READY_BATCH);
	for _ in 1..EVENT_LIMIT / READY_BATCH {
		let _ = poll(&mut app);
	}
	let mut expected: Vec<_> = (0..EVENT_LIMIT - 2).map(|n| n.to_string()).collect();
	expected.extend([String::from("tab"), String::from("pane")]);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), expected);
}

#[test]
fn paused_listener_does_not_inherit_the_other_listeners_backlog() {
	let dir = tempfile::tempdir().unwrap();
	let entry = r#"
		local tern = require("tern")
		heard = {}
		tern.on("title", function(ev) table.insert(heard, ev.title) end)
		tern.on("focus", function() table.insert(heard, "focus") end)
	"#;
	let alpha = start(dir.path(), "alpha", entry);
	let beta = start(dir.path(), "beta", entry);
	let mut app = event_app(vec![alpha, beta]);
	let failure = app.plugins.registry.plugins[0]
		.vm
		.call("title", Duration::ZERO, |lua| lua.load("while true do end").exec())
		.unwrap_err();
	assert!(failure.tripped);
	app.session.plugin.events.extend(titles(3 * READY_BATCH));
	assert!(poll(&mut app).is_some());
	assert_eq!(heard(&app.plugins.registry.plugins[1]).len(), READY_BATCH);
	// Remove the only eligible listener. Even before the pause expires,
	// stale titles queued for alpha would cost it the next two turns.
	app.plugins.registry.plugins.remove(1);
	app.plugins.after_reload(Some("beta"), 0);
	app.session
		.plugin
		.events
		.push(Event::Focus { pane: 2, tab: 1 });
	let _ = poll(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["focus"]);
}

#[test]
fn deferred_events_belong_to_original_handlers_across_partial_reload() {
	let dir = tempfile::tempdir().unwrap();
	let entry = r#"
		local tern = require("tern")
		heard = {}
		tern.on("title", function(ev) table.insert(heard, ev.title) end)
		tern.on("pane_closed", function() table.insert(heard, "closed") end)
	"#;
	let alpha = start(dir.path(), "alpha", entry);
	let beta = start(
		dir.path(),
		"beta",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("title", function(ev)
			if ev.title == "0" then
				tern.on("title", function(next) table.insert(heard, "late " .. next.title) end)
			else
				table.insert(heard, ev.title)
			end
		end)
	"#,
	);
	let mut app = event_app(vec![alpha, beta]);
	app.session.plugin.events.extend(titles(READY_BATCH));
	app.session
		.plugin
		.events
		.push(Event::Title { pane: 1, title: "deferred".into() });
	app.session
		.plugin
		.events
		.extend(std::iter::repeat_n(Event::PaneClosed { pane: 1 }, READY_BATCH));
	assert!(poll(&mut app).is_some());
	app.session
		.plugin
		.events
		.push(Event::Title { pane: 1, title: "between".into() });
	app.plugins.registry.plugins[0] = start(dir.path(), "alpha", entry);
	app.plugins
		.after_reload(Some("alpha"), app.session.plugin.events.len());
	app.session
		.plugin
		.events
		.push(Event::Title { pane: 1, title: "after".into() });
	let _ = poll(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["after"]);
	let mut expected: Vec<_> = (1..READY_BATCH).map(|n| n.to_string()).collect();
	expected
		.extend(["deferred", "between", "late between", "after", "late after"].map(String::from));
	assert_eq!(heard(&app.plugins.registry.plugins[1]), expected);
}

/// `tern.chrome.program_icon` choices reach the session once read, the
/// first plugin's (in id order) for a program winning; nil takes one
/// back, and an unknown icon or an empty program raises.
#[test]
fn program_icons_reach_the_session_first_plugin_first() {
	let dir = tempfile::tempdir().expect("tmp");
	let alpha = start(
		dir.path(),
		"alpha",
		r#"
		local tern = require("tern")
		local ok, err = pcall(tern.chrome.program_icon, "codex", "no-such-icon")
		assert(not ok and string.find(tostring(err), "unknown icon", 1, true))
		ok, err = pcall(tern.chrome.program_icon, " ", "sparkle")
		assert(not ok and string.find(tostring(err), "empty program", 1, true))
		tern.chrome.program_icon("Codex", "provider:openai")
		tern.chrome.program_icon("vim", "sparkle")
		tern.chrome.program_icon("vim", nil)
	"#,
	);
	let beta = start(
		dir.path(),
		"beta",
		r#"
		local tern = require("tern")
		tern.chrome.program_icon("codex", "sparkle")
		tern.chrome.program_icon("npm", "box")
	"#,
	);
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.plugins = Window {
		registry: Registry { plugins: vec![alpha, beta], live: true, ..Registry::default() },
		..Window::default()
	};
	app.plugins.rebuild();
	settle(&mut app);
	assert_eq!(app.session.plugin.icons, [
		(String::from("codex"), tern_icons::Icon::ProviderOpenai),
		(String::from("npm"), tern_icons::Icon::Box),
	]);
}

#[test]
fn canvas_drag_actions_tell_the_owner_which_child_moved() {
	use serde_json::{Value as Json, json};

	let dir = tempfile::tempdir().unwrap();
	let mut app = Tern::new(Session::new(Settings::default(), dir.path().to_path_buf(), true));
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		local ui = tern.ui
		tern.command({id = "open", title = "Open", run = function(cx)
			assert(cx.canvas:open({title = "Layers", how = "tab", view = ui.col({
				ui.node("col", {key = "list", drag = "reorder"}, {
					ui.node("text", {key = "a", text = "A"}),
					ui.node("text", {key = "b", text = "B"}),
				}),
				ui.node("text", {key = "target", text = "Drop here", drop = "drop"}),
			})}))
		end})
		heard = {}
		tern.on("canvas_action", function(ev)
			table.insert(heard, tern.json.encode({node = ev.node, item = ev.item, value = ev.value}))
			return true
		end)
		"#,
	);
	assert!(run_action(&mut app, "plugin.probe.open"));
	let pane = app.session.focus_id().expect("the canvas pane");
	for action in [
		json!({"ev": "action", "id": "main.1.list", "act": "reorder", "item": "main.1.list.b", "value": 0}),
		json!({"ev": "action", "id": "main.1.target", "act": "drop", "item": "main.1.list.a", "value": "after"}),
		json!({"ev": "action", "id": "main.1.target", "act": "open"}),
	] {
		crate::plugins::canvas_event(&mut app, pane, action);
	}
	let heard: Table = app.plugins.registry.plugins[0]
		.vm
		.lua()
		.globals()
		.get("heard")
		.unwrap();
	let heard: Vec<Json> = heard
		.sequence_values::<String>()
		.map(|event| serde_json::from_str(&event.unwrap()).unwrap())
		.collect();
	assert_eq!(heard, [
		json!({"node": "main.1.list", "item": "main.1.list.b", "value": 0}),
		json!({"node": "main.1.target", "item": "main.1.list.a", "value": "after"}),
		json!({"node": "main.1.target"}),
	]);
}

/// A canvas split the user let go of keeps its shares as its `sizes`
/// (what `cx.canvas:get` reads and a recreated canvas draws), and every
/// `canvas_resized` handler of its owner hears of it with them.
#[test]
fn a_canvas_split_let_go_of_keeps_its_shares_and_tells_its_owner() {
	use serde_json::json;
	use tern_plugins::{
		block::canvas::{self, Change},
		catalog::CANVAS,
	};

	let dir = tempfile::tempdir().expect("tmp");
	let entry = r#"
		local tern = require("tern")
		local seen
		tern.on("canvas_resized", function(ev, cx)
			local kept = cx.canvas:get(ev.pane).view.p.sizes
			seen = string.format("%s %s %s %s %s", ev.owner, ev.node, ev.sizes[1],
				ev.sizes[2], kept[1])
		end)
		tern.on("canvas_resized", function(ev, cx)
			cx:toast("info", seen .. ", also heard")
		end)
	"#;
	std::fs::write(dir.path().join("window.luau"), entry).expect("entry");
	let package = Package {
		dir: dir.path().to_path_buf(),
		manifest: manifest::Manifest {
			schema: 1,
			id: String::from("probe"),
			name: String::from("Probe"),
			version: String::from("0.1.0"),
			window: Some(String::from("window.luau")),
			..manifest::Manifest::default()
		},
		..Package::default()
	};
	let paths = Paths { plugins: dir.path().to_path_buf(), data: dir.path().join("data") };
	let plugin = WindowPlugin::start(
		&package,
		Sources::read(&package, "window.luau", &paths).expect("the entry reads"),
		&paths,
		"test",
		stencil_thread::Wake::Noop,
		Clock::default(),
		&Children::default(),
	)
	.expect("the entry loads");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.plugins = Window {
		registry: Registry { plugins: vec![plugin], live: true, ..Registry::default() },
		..Window::default()
	};
	app.plugins.rebuild();
	let pane = app
		.session
		.new_plugin_block(
			crate::session::hosts::LOCAL,
			CANVAS,
			Vec::new(),
			None,
			crate::session::file::Where::Beside,
		)
		.expect("a canvas");
	let open = Change::from_value(&json!({
		"owner": "probe", "title": "Tasks",
		"view": {"k": "split", "p": {"key": "regions", "dir": "col", "sizes": [0.4, 0.6]},
			"c": [{"k": "col"}, {"k": "col"}]},
	}))
	.expect("a canvas change");
	app.session.write_canvas(pane, canvas::envelope(&open));
	// Handlers' toasts as the window shows them (rendering takes them out
	// of the session's queue).
	let shown = |app: &Tern| -> Vec<String> {
		let ui = &app.ui;
		ui.children(ui.body())
			.iter()
			.copied()
			.filter(|&node| ui.has_class(node, "toast"))
			.map(|node| ui.text_content(node))
			.collect()
	};
	let before = shown(&app).len();
	// What the split sends as the user lets go of its handle.
	let release = json!({"ev": "change", "id": "main.regions", "value": [0.55, 0.45]});
	crate::plugins::canvas_event(&mut app, pane, release);
	let kept = crate::plugins::cx::canvas::get(&app.session, pane)
		.and_then(|c| c.view)
		.expect("the canvas's view");
	assert_eq!(kept["p"]["sizes"], json!([0.55, 0.45]));
	assert_eq!(kept["p"]["dir"], "col", "the rest of the split as it was");
	assert_eq!(shown(&app)[before..], ["probe main.regions 0.55 0.45 0.55, also heard"]);
	// A `change` of a node that is no split: nothing kept, nobody told.
	let other = json!({"ev": "change", "id": "main.regions.0", "value": [1.0]});
	crate::plugins::canvas_event(&mut app, pane, other);
	assert_eq!(shown(&app).len(), before + 1);
}

#[test]
fn the_composers_review_chip_asks_overrides_before_opening_a_review() {
	use crate::view::surface::{Ask, answer};

	let repo = tempfile::tempdir().expect("repo");
	let init = std::process::Command::new("git")
		.args(["init", "-q"])
		.current_dir(repo.path())
		.status()
		.expect("git");
	assert!(init.success());
	let mut app = Tern::new(Session::new(Settings::default(), repo.path().to_path_buf(), true));
	let pane = app.session.focus_id().expect("focused pane");
	// Clicks the chip: whether a review shows then, and the toasts.
	let click = |app: &mut Tern| {
		answer(app, vec![Ask::ReviewChanges { pane }]);
		app.render();
		let ui = &app.ui;
		let toasts: Vec<String> = ui
			.children(ui.body())
			.iter()
			.copied()
			.filter(|&node| ui.has_class(node, "toast"))
			.map(|node| ui.text_content(node))
			.collect();
		(app.session.glimpse().is_some(), toasts)
	};
	assert_eq!(click(&mut app), (true, vec![]), "Tern's review opens without a plugin");
	assert_eq!(click(&mut app), (false, vec![]), "and closes again");

	let dir = tempfile::tempdir().expect("tmp");
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		local asked = 0
		tern.override("review_changes", function(cx)
			asked += 1
			cx:toast("info", "asked " .. asked)
			return asked == 1
		end)
	"#,
	);
	let (open, toasts) = click(&mut app);
	assert!(!open, "the plugin took the review over");
	assert_eq!(toasts, ["asked 1"]);
	let (open, toasts) = click(&mut app);
	assert!(open, "the plugin declined, so Tern's review opens");
	assert_eq!(toasts.last().map(String::as_str), Some("asked 2"));
}

#[test]
fn a_command_can_only_name_its_own_plugins_blocks() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		for _, block in {"other.view", "probe.", "probe.bad.id"} do
			local ok, err = pcall(tern.command, {
				id = "next", title = "Next", block = block, run = function() end,
			})
			assert(not ok and string.find(tostring(err), block, 1, true))
		end
	"#,
	);
	assert!(app.plugins.commands().is_empty());
}

#[test]
fn a_scoped_command_is_available_and_runs_only_in_its_block() {
	use stencil_ui::{Key, KeyPress, Modifiers};

	use crate::view::{keymap, keys};

	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		local ran = "idle"
		tern.chrome.window_title(function() return ran end)
		tern.command({id = "next", title = "Next", block = "probe.view", run = function()
			ran = "ran"
			tern.chrome.refresh()
		end})
		tern.bind("j", "plugin.probe.next")
	"#,
	);
	let name = "plugin.probe.next";
	assert_eq!(app.plugins.scope(name), Some("probe.view"));
	let _ = keymap::apply(&app.session.settings, app.plugins.keys());
	let j = KeyPress::new(Key::Char('j'), Modifiers::default());
	assert_eq!(keys::resolve(&app, &j), None);
	assert!(palette_commands(&mut app, None).is_empty());
	assert_eq!(palette_commands(&mut app, Some("probe.view"))[0].action, name);
	let available = |app: &mut Tern| {
		cx::actions::list(app, None)
			.into_iter()
			.find(|row| row["id"] == name)
			.expect("command")["available"]
			== true
	};
	assert!(!available(&mut app));
	assert!(!run_action(&mut app, name));
	let win = WinInput::of(&app.session);
	assert_eq!(app.plugins.window_title(&win).as_deref(), Some("idle"));

	let pane = app.session.focus_id().expect("focused pane");
	app.session.pane_mut(pane).expect("pane").plugin = Some(crate::session::PluginPane {
		kind:       "probe.view".into(),
		args:       Vec::new(),
		title:      "Probe".into(),
		icon:       "puzzle".into(),
		fullscreen: false,
	});
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	let input = app.stage.grid(&app.ui, pane).expect("pane grid").input();
	app.ui.focus(input);
	assert!(available(&mut app));
	assert_eq!(
		keys::resolve(&app, &j),
		Some(keys::Resolved::Run(keymap::Action::Plugin(name.into())))
	);
	assert!(run_action(&mut app, name));
	assert_eq!(app.plugins.window_title(&win).as_deref(), Some("ran"));

	crate::view::tabbar::focus_tabs(&mut app);
	assert_eq!(app.session.focus_id(), Some(pane));
	assert_eq!(keys::resolve(&app, &j), None);
	assert!(!run_action(&mut app, name));
	let block = focused_block(&app).map(str::to_owned);
	assert!(palette_commands(&mut app, block.as_deref()).is_empty());
	let _ = keymap::apply(&app.session.settings, &PluginKeys::default());
}

#[test]
fn a_command_scoped_to_a_built_in_block_runs_only_there() {
	use stencil_git::repos::Place;
	use stencil_ui::Tag;

	use crate::session::file::Where;

	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), dir.path().to_path_buf(), true));
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		for _, block in {"git", "file"} do
			tern.command({id = block, title = block, block = block, run = function() end})
		end
	"#,
	);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	let runs = |app: &mut Tern| {
		["git", "file"].map(|id| {
			let block = focused_block(app).map(str::to_owned);
			let listed = palette_commands(app, block.as_deref())
				.iter()
				.any(|c| c.action == format!("plugin.probe.{id}"));
			let ran = run_action(app, &format!("plugin.probe.{id}"));
			assert_eq!(listed, ran, "{id}: the palette lists what runs");
			ran
		})
	};
	app.render();
	assert_eq!(runs(&mut app), [false, false], "a terminal");

	let git = app
		.session
		.new_git(Place::local(dir.path().to_path_buf()), Where::Beside);
	app.session.focus(git);
	app.render();
	crate::view::stage::focus_grid(&mut app);
	assert_eq!(runs(&mut app), [true, false], "a git block");

	let root = app.stage.pane_root(git).expect("git root");
	let field = app.ui.create(Tag::Input);
	app.ui.append(root, field);
	app.ui.focus(field);
	assert_eq!(runs(&mut app), [false, false], "a text field in it");
}

#[test]
fn a_handler_cannot_queue_a_scoped_command_outside_its_block() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		local result = "not attempted"
		tern.chrome.window_title(function() return result end)
		tern.command({id = "next", title = "Next", block = "probe.view", run = function()
			result = "ran"
		end})
		tern.command({id = "call", title = "Call", run = function(cx)
			local ok = pcall(function() cx.actions:run("plugin.probe.next") end)
			result = tostring(ok)
		end})
	"#,
	);
	assert!(run_action(&mut app, "plugin.probe.call"));
	assert_eq!(
		app.plugins
			.window_title(&WinInput::of(&app.session))
			.as_deref(),
		Some("false")
	);
}

#[test]
fn scoped_plugin_commands_remain_discoverable_inside_a_plugin_handler() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		local result = "not queried"
		tern.chrome.window_title(function() return result end)
		tern.command({id = "next", title = "Next", block = "probe.view", run = function() end})
		tern.command({id = "inspect", title = "Inspect", run = function(cx)
			result = tostring(cx.actions:describe("plugin.probe.next").available)
			tern.chrome.refresh()
		end})
	"#,
	);
	assert!(run_action(&mut app, "plugin.probe.inspect"));
	assert_eq!(
		app.plugins
			.window_title(&WinInput::of(&app.session))
			.as_deref(),
		Some("false")
	);
}

/// A plugin handler runs plugin actions, its own included (#548): they run
/// once the handler hands the runtime back, in the order it asked for them.
#[test]
fn a_plugin_handler_runs_plugin_actions() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	let entry = r#"
		local tern = require("tern")
		local ran = ""
		tern.chrome.window_title(function() return ran end)
		tern.command({id = "own", title = "Own", run = function() ran ..= "own;" end})
		tern.command({id = "again", title = "Again", run = function() ran ..= "again;" end})
		tern.command({id = "call", title = "Call", run = function(cx)
			cx:action("plugin.probe.own")
			cx.actions:run("plugin.probe.again")
			ran ..= "call;"
			tern.chrome.refresh()
		end})
	"#;
	load_entry(&mut app, dir.path(), "probe", entry);
	assert!(run_action(&mut app, "plugin.probe.call"));
	let win = WinInput::of(&app.session);
	assert_eq!(app.plugins.window_title(&win).as_deref(), Some("call;own;again;"));
}

/// An `editor_hover` handler hears the word under the pointer with its
/// position in UTF-16 units, reads the unsaved text and answers once; after
/// an edit the hover is stale: no text to read and no reply taken.
#[test]
fn editor_hover_reports_the_word_and_takes_one_reply_until_the_text_changes() {
	let dir = tempfile::tempdir().expect("tmp");
	let entry = r#"
		local tern = require("tern")
		tern.on("editor_hover", function(ev, cx)
			local text = ev:read()
			local first = ev:reply("**" .. ev.word .. "**")
			local again = ev:reply("again")
			cx:toast("info", string.format("%s %d:%d %d-%d %s %s %s %s", ev.word, ev.position.line,
				ev.position.character, ev.range.start.character, ev.range["end"].character,
				tostring(text ~= nil and string.find(text, "crab", 1, true) ~= nil), tostring(first),
				tostring(again), ev.path))
		end)
	"#;
	std::fs::write(dir.path().join("window.luau"), entry).expect("entry");
	let package = Package {
		dir: dir.path().to_path_buf(),
		manifest: manifest::Manifest {
			schema: 1,
			id: String::from("probe"),
			name: String::from("Probe"),
			version: String::from("0.1.0"),
			window: Some(String::from("window.luau")),
			..manifest::Manifest::default()
		},
		..Package::default()
	};
	let paths = Paths { plugins: dir.path().to_path_buf(), data: dir.path().join("data") };
	let plugin = WindowPlugin::start(
		&package,
		Sources::read(&package, "window.luau", &paths).expect("the entry reads"),
		&paths,
		"test",
		stencil_thread::Wake::Noop,
		Clock::default(),
		&Children::default(),
	)
	.expect("the entry loads");
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.plugins = Window {
		registry: Registry { plugins: vec![plugin], live: true, ..Registry::default() },
		..Window::default()
	};
	app.plugins.rebuild();
	assert!(app.plugins.editor_hover(), "file editors report the pointer");
	let shown = |app: &Tern| -> Vec<String> {
		let ui = &app.ui;
		ui.children(ui.body())
			.iter()
			.copied()
			.filter(|&node| ui.has_class(node, "toast"))
			.map(|node| ui.text_content(node))
			.collect()
	};
	let before = shown(&app).len();
	// "🦀" is two UTF-16 units and four bytes: `crab` starts at character 3.
	let source = "let a = 1;\n🦀 crab = 2;\n";
	let meta = stencil_code::FileMeta::new(
		"/src/main.rs",
		stencil_code::Kind::Code,
		source.len() as u64,
		stencil_textbuf::encoding::Meta::default(),
		false,
	);
	let text = Rc::new(RefCell::new(stencil_code::Document::new(
		stencil_textbuf::Rope::from(source),
		meta,
		&stencil_thread::Wake::Noop,
	)));
	let sink = super::super::HoverSink::default();
	let hover = |seq: u64, text: &Rc<RefCell<stencil_code::Document>>| EditorHover {
		pane: 7,
		host: String::from("local"),
		path: String::from("/src/main.rs"),
		uri: String::from("file:///src/main.rs"),
		language: Some("rust".to_owned()),
		revision: text.borrow().version,
		byte: 11 + 4 + 1 + 2,
		position: (1, 5),
		range: ((1, 3), (1, 7)),
		word: String::from("crab"),
		text: Rc::clone(text),
		seq,
		sink: sink.clone(),
	};
	sink.open(1);
	let first = hover(1, &text);
	editor_hover(&mut app, &first);
	assert!(!sink.waits(1), "the reply closed the round");
	assert_eq!(shown(&app)[before..], ["crab 1:5 3-7 true true false /src/main.rs"]);
	// The text changes while the next round is open: the hover is stale.
	sink.open(2);
	let second = hover(2, &text);
	text.borrow_mut().version += 1;
	editor_hover(&mut app, &second);
	assert!(sink.waits(2), "a stale reply leaves the round open");
	// The plugin's toast replaces its last one.
	assert_eq!(
		shown(&app).last().map(String::as_str),
		Some("crab 1:5 3-7 false false false /src/main.rs")
	);
}

/// A package's `[ui.<name>] styles` reach the native window's sheet with
/// its top-level `styles`, as the web tab installs them from the catalog.
#[test]
fn ui_entry_styles_install_with_the_package_sheet() {
	let dir = tempfile::tempdir().expect("tmp");
	let scoped = "\n@scope (.plugin-mount[data-plugin=\"styled\"][data-ui=\"main\"]) {\np { color: \
	              rgb(0, 200, 0); }\n}\n";
	let package = Package {
		dir: dir.path().to_path_buf(),
		manifest: manifest::Manifest {
			schema: 1,
			id: String::from("styled"),
			name: String::from("Styled"),
			version: String::from("0.1.0"),
			..manifest::Manifest::default()
		},
		ui: vec![
			tern_plugins::catalog::UiBundle {
				name: String::from("main"),
				source: String::from("return {}"),
				styles: String::from(scoped),
				..tern_plugins::catalog::UiBundle::default()
			}
			.sealed(),
		],
		..Package::default()
	};
	let paths = Paths { plugins: dir.path().to_path_buf(), data: dir.path().join("data") };
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	let mut window = Window::default();
	let mut toasts = Vec::new();
	start_package(
		&mut app,
		&mut window,
		&package,
		Some(Half::read(&package, &paths)),
		&paths,
		&mut toasts,
	);
	let sheets = app.ui.sheets();
	let sheet = sheets
		.iter()
		.find(|s| s.name == "plugin:local:styled:styles")
		.expect("the entry's styles install without top-level styles");
	assert!(sheet.source.contains("rgb(0, 200, 0)"), "{}", sheet.source);
	assert!(sheet.rules > 0, "the scoped rule parses");
}

/// The headless window's frame clock and tick, one frame at a time.
struct HeadlessFrames(f64);

impl HeadlessFrames {
	const fn new() -> Self {
		Self(0.0)
	}

	fn frame(&mut self, app: &mut Tern) {
		self.0 += 16.0;
		let _ = stencil_window::Doc::tick(app, self.0);
		stencil_window::update(app, self.0);
	}
}

/// Run a layout change in a command or its timer. After startup only
/// the window's own scheduled work can deliver the resulting events.
fn idle_layout_events(action: &str, timer: bool) -> Vec<String> {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		&format!(
			r#"
			local tern = require("tern")
			heard = {{}}
			local a, b
			tern.on("focus", function(ev)
				if a then table.insert(heard, if ev.pane == a then "A" else "B") end
			end)
			tern.on("pane_closed", function(ev)
				if ev.pane == b then table.insert(heard, "closed B") end
			end)
			local function change(cx)
				a = cx.session:focused()
				for _, p in cx.session:panes() do
					if p.pane ~= a then b = p.pane end
				end
				{action}
				ran = true
			end
			tern.command({{id = "go", title = "Go", run = function(cx)
				if {timer} then tern.timer(0, change) else change(cx) end
			end}})
		"#
		),
	);
	let mut app = event_app(vec![probe]);
	app.session.split(crate::layout::Axis::Row);
	app.poll();
	let mut frames = HeadlessFrames::new();
	for _ in 0..3 {
		frames.frame(&mut app);
	}
	assert!(run_action(&mut app, "plugin.probe.go"));
	for _ in 0..5 {
		frames.frame(&mut app);
	}
	let plugin = &app.plugins.registry.plugins[0];
	assert!(plugin.vm.lua().globals().get::<bool>("ran").unwrap());
	assert!(app.wakes.plugin_wake.is_none(), "the window should be idle again");
	heard(plugin)
}

#[test]
fn listing_panes_does_not_stall_remote_prompt_updates() {
	use std::time::Duration;

	use bytes::Bytes;
	use stencil_term::{Config, Inbox, Screen, Terminal};
	use stencil_thread::Wake;

	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		tern.command({id = "inspect", title = "Inspect", run = function(cx)
			at_prompt = cx.session:panes()[1].at_prompt
		end})
	"#,
	);
	let mut app = event_app(vec![probe]);

	let (sent, received) = flume::bounded(1);
	let inbox = Inbox::with_on_consumed(move |bytes, _| {
		if bytes != 0 {
			let _ = sent.try_send(bytes);
		}
	});
	let screen = Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
	let mut term = Terminal::remote(screen, crate::session::tests::Played, &inbox);
	term.parse_in_background(Wake::Noop);
	let id = app.session.focus_id().unwrap();
	app.session.pane_mut(id).unwrap().term = Some(term);

	let inspect = |app: &mut Tern| {
		assert!(run_action(app, "plugin.probe.inspect"));
		app.plugins.registry.plugins[0]
			.vm
			.lua()
			.globals()
			.get::<bool>("at_prompt")
			.unwrap()
	};
	assert!(!inspect(&mut app));
	for (output, ready) in [
		(&b"$ "[..], true),
		(&b"\r"[..], false),
		(&b"\x1b[3G"[..], true),
		(&b"\x1b[?25l"[..], false),
		(&b"\x1b[?25h"[..], true),
		(&b"\x1b[2;5H"[..], false),
		(&b"\x1b_tsp;o;{\"id\":\"app\",\"mode\":\"screen\"}\x1b\\"[..], true),
		(&b"\x1b_tsp;x;{\"id\":\"app\"}\x1b\\"[..], false),
	] {
		// Don't release screens between queries: a plugin listing panes must
		// leave the parser free to consume and publish the very next update.
		inbox.push_output(Bytes::from_static(output), 1);
		assert_eq!(
			received.recv_timeout(Duration::from_secs(2)),
			Ok(1),
			"listing panes prevented the remote parser from consuming output",
		);
		assert_eq!(inspect(&mut app), ready, "after {output:?}");
	}
}

#[test]
fn a_timer_focusing_another_pane_wakes_its_listener() {
	assert_eq!(idle_layout_events("cx.layout:focus(b)", true), ["B"]);
}

#[test]
fn a_timer_returning_focus_hears_both_changes() {
	assert_eq!(idle_layout_events("cx.layout:focus(b); cx.layout:focus(a)", true), ["B", "A"]);
}

#[test]
fn a_timer_closing_another_pane_wakes_its_listener() {
	assert_eq!(idle_layout_events("cx.layout:close(b)", true), ["closed B"]);
}

#[test]
fn a_command_returning_focus_hears_both_changes() {
	assert_eq!(idle_layout_events("cx.layout:focus(b); cx.layout:focus(a)", false), ["B", "A"]);
}

/// A Carly watch refocuses a pane after the poll drained the session queue.
/// With no window plugin listening, the resulting focus must schedule its
/// own delivery, and the window must settle once the queue is drained.
#[test]
fn a_carly_watch_focus_wakes_delivery_without_window_plugins() {
	use serde_json::json;
	use tern_carly::schedule::By;

	let mut app = event_app(Vec::new());
	let first = app.session.focus_id().expect("the first pane");
	app.session.split(crate::layout::Axis::Row);
	let second = app.session.focus_id().expect("the second pane");
	app.poll();
	let check = format!(
		r#"return function(ev, cx)
			if ev.ev == "focus" and ev.pane == {} then
				cx.layout:focus({})
			end
		end"#,
		lua_id(first),
		lua_id(second),
	);
	crate::view::carly::tasks::add(
		&mut app,
		json!({"title": "Refocus", "on": "focus", "check": check}),
		By::User,
	)
	.expect("the refocus watch");
	crate::view::carly::tasks::add(
		&mut app,
		json!({
			"title": "Heard the second focus",
			"on": "focus",
			"pane": lua_id(second),
			"check": format!(
				"return function(ev) if ev.pane == {} then return 'heard ' .. ev.pane end end",
				lua_id(second),
			),
		}),
		By::User,
	)
	.expect("the focus listener");
	let heard = |app: &Tern| {
		crate::view::carly::tasks::rows(app)
			.into_iter()
			.find(|row| row.title == "Heard the second focus")
			.expect("the listener row")
			.runs
			.iter()
			.filter(|run| run.contains(&format!("heard {}", lua_id(second))))
			.count()
	};
	app.session.focus(first);
	let due = poll(&mut app).expect("a follow-up poll for the watch's focus");
	app.wake_for_plugins(due);
	assert!(
		app.session.plugin.events.iter().any(|event| {
			matches!(event, crate::plugins::Event::Focus { pane, .. } if *pane == second)
		}),
		"the callback's focus is waiting after the drain"
	);
	assert_eq!(heard(&app), 0, "the listener has not heard the waiting focus");
	let mut frames = HeadlessFrames::new();
	for _ in 0..5 {
		frames.frame(&mut app);
	}
	assert!(
		!app.session.plugin.events.iter().any(|event| {
			matches!(event, crate::plugins::Event::Focus { pane, .. } if *pane == second)
		}),
		"the callback's focus was delivered"
	);
	assert_eq!(heard(&app), 1, "the listener heard the waiting focus");
	assert!(app.wakes.plugin_wake.is_none(), "the window is idle again");
}

/// A pending session event schedules a poll even with no listener, and one
/// poll drains it without scheduling another.
#[test]
fn a_queued_event_drains_and_returns_to_idle_without_listeners() {
	for live in [false, true] {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.plugins.registry.live = live;
		let first = app.session.focus_id().expect("the first pane");
		app.session.split(crate::layout::Axis::Row);
		let _ = poll(&mut app);
		app.session.focus(first);
		assert!(!app.session.plugin.events.is_empty(), "the focus is queued");
		schedule_poll(&mut app);
		assert!(app.wakes.plugin_wake.is_some(), "a pending event schedules a poll");
		let mut frames = HeadlessFrames::new();
		frames.frame(&mut app);
		assert!(app.session.plugin.events.is_empty(), "the poll drained the focus (live={live})");
		assert!(app.wakes.plugin_wake.is_none(), "no listener is left to wake (live={live})");
		frames.frame(&mut app);
		assert!(app.wakes.plugin_wake.is_none(), "an idle window stays idle (live={live})");
	}
}

/// `window_start` may message a host half (`cx.hosts:send`), so it waits for
/// the ones this window is still loading.
#[test]
fn window_start_waits_for_the_host_halves_loading_here() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("window_start", function() table.insert(heard, "started") end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.plugins.registry.settled = false;
	let loading = app.session.hold_local_plugins();
	app.session.set_wake(stencil_thread::Wake::Noop);
	let frame = |app: &mut Tern, t| {
		app.session.waker().wake();
		let _ = stencil_window::Doc::tick(app, t);
		stencil_window::update(app, t);
	};
	frame(&mut app, 16.0);
	assert!(heard(&app.plugins.registry.plugins[0]).is_empty(), "started before the host halves");
	drop(loading);
	frame(&mut app, 32.0);
	frame(&mut app, 48.0);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["started"]);
}

/// A program that exits without a final shell integration mark.
struct Exited(i32);

impl stencil_term::Link for Exited {
	fn write(&mut self, _: &[u8]) {}

	fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

	fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}

	fn exit_status(&mut self) -> Option<i32> {
		Some(self.0)
	}

	fn clear(&mut self) {}
}

#[test]
fn pane_exited_reaches_an_idle_window_once_before_any_close() {
	use stencil_term::{Inbox, Screen, Terminal};

	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("pane_exited", function(ev)
			table.insert(heard, string.format("%d exited %d", ev.pane, ev.status))
		end)
		tern.on("pane_closed", function(ev)
			table.insert(heard, string.format("%d closed", ev.pane))
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	let kept = app.session.focus_id().unwrap();
	app.session.new_tab();
	let closed = app.session.focus_id().unwrap();
	let frame = |app: &mut Tern, t| {
		let _ = stencil_window::Doc::tick(app, t);
		stencil_window::update(app, t);
	};
	frame(&mut app, 16.0);
	let exit = |app: &mut Tern, pane, status, t| {
		app.session.pane_mut(pane).unwrap().term =
			Some(Terminal::remote(Screen::new(80, 24), Exited(status), &Inbox::new()));
		// A terminal wakes the session, not the plugin runtime.
		app.session.waker().wake();
		frame(app, t);
	};
	exit(&mut app, kept, 7, 32.0);
	assert_eq!(app.session.pane(kept).unwrap().exited, Some(7));
	assert_eq!(heard(&app.plugins.registry.plugins[0]), [format!("{kept} exited 7")]);
	exit(&mut app, closed, 0, 48.0);
	app.session.waker().wake();
	frame(&mut app, 64.0);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), [
		format!("{kept} exited 7"),
		format!("{closed} exited 0"),
		format!("{closed} closed"),
	]);
}

#[test]
fn pane_alert_changed_tells_an_idle_window_only_when_the_mark_changes() {
	use crate::session::Alert;

	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("pane_alert_changed", function(ev, cx)
			local pane = cx.session:pane(ev.pane)
			table.insert(heard, string.format("%d %s %s", ev.pane, tostring(ev.alert), tostring(pane.alert)))
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	let id = app.session.focus_id().unwrap();
	app.session.new_tab();
	let mut t = 0.0;
	let mut frame = |app: &mut Tern| {
		t += 16.0;
		let _ = stencil_window::Doc::tick(app, t);
		stencil_window::update(app, t);
		let plugin = &app.plugins.registry.plugins[0];
		let events = heard(plugin);
		plugin
			.vm
			.lua()
			.globals()
			.get::<Table>("heard")
			.unwrap()
			.clear()
			.unwrap();
		events
	};
	let on = format!("{id} true true");
	let off = format!("{id} false false");
	assert!(frame(&mut app).is_empty());
	app.session.record(id, Alert::Bell, String::new());
	assert_eq!(frame(&mut app), [on.as_str()]);
	app.session.record(id, Alert::Bell, String::new());
	app.session.record(id, Alert::Done(0), String::new());
	let done = app.session.inbox.entries()[0].seq;
	app.session.dismiss_entry(done);
	assert!(frame(&mut app).is_empty(), "the bell is still unread");

	let bell = app.session.inbox.entries()[0].seq;
	let taken = app.session.take_entries(&[bell]);
	assert_eq!(frame(&mut app), [off.as_str()]);
	app.session.restore_entries(taken);
	assert_eq!(frame(&mut app), [on.as_str()]);
	app.session.clear_inbox();
	app.session.clear_inbox();
	assert_eq!(frame(&mut app), [off.as_str()]);

	app.session.record(id, Alert::Bell, String::new());
	assert_eq!(frame(&mut app), [on]);
	assert!(app.session.clear_alert(id));
	assert_eq!(frame(&mut app), [off]);
}

/// Zoom on, then off, tells `zoom_changed` each time with the tab; a
/// toggle that leaves the zoom as it was (a tab of one block) tells
/// nothing.
#[test]
fn zoom_changed_tells_each_turn_on_and_off_and_nothing_else() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("zoom_changed", function(ev)
			table.insert(heard, string.format("%d %s", ev.tab, tostring(ev.zoomed)))
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.split(crate::layout::Axis::Row);
	let tab = app.session.tab().expect("a tab").id;
	// An idle window's frame: the plugins hear only what woke delivery.
	let mut frames = HeadlessFrames::new();
	frames.frame(&mut app);
	app.session.toggle_zoom();
	frames.frame(&mut app);
	app.session.toggle_zoom();
	frames.frame(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), [
		format!("{tab} true"),
		format!("{tab} false")
	]);
	app.session.new_tab();
	app.session.toggle_zoom();
	frames.frame(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]).len(), 2, "a lone block never zooms");
}

/// Dragging a tab's divider tells `split_resized` once, on release, with
/// the split's id and share as `cx.session:layout` reads them; the
/// plugin's own `set_ratio` and `even` that follow tell nothing.
#[test]
fn a_divider_drag_tells_split_resized_once_and_plugin_moves_never() {
	use stencil_ui::{InputEvent, Modifiers, Pointer, PointerButton};

	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("split_resized", function(ev, cx)
			local root = cx.session:layout(ev.tab).root
			table.insert(heard, string.format("%s %s %.4f",
				tostring(ev.split == root.id), tostring(ev.ratio == root.ratio), ev.ratio))
			assert(cx.layout:set_ratio(ev.tab, ev.split, 0.3))
			cx.layout:even(ev.tab)
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.settings.shell = String::from("/bin/sh");
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.session.split(crate::layout::Axis::Row);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	app.ui.update(0.0);
	app.ui.dispatch_pending();
	app.drain_deferred();
	let _ = poll(&mut app);
	assert!(heard(&app.plugins.registry.plugins[0]).is_empty(), "nothing before the drag");
	let grip = app.ui.query_all(".tn-div.row").expect("divider selector")[0];
	let r = app.ui.rect_now(grip).raw();
	let (x, y) = (r.center().x, r.center().y);
	let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
	app.ui
		.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
	app.drain_deferred();
	for step in 1..=3 {
		let x = x - 40.0 * step as f32;
		app.ui
			.handle_input(InputEvent::PointerMove { x, y, pointer, mods });
		app.drain_deferred();
		// A frame lands the move; the plugins hear nothing while it drags.
		let t = 16.0 * f64::from(step);
		let _ = stencil_window::Doc::tick(&mut app, t);
		stencil_window::update(&mut app, t);
		let _ = poll(&mut app);
		assert!(heard(&app.plugins.registry.plugins[0]).is_empty(), "heard mid-drag at step {step}");
	}
	app.ui
		.handle_input(InputEvent::PointerUp { x: x - 120.0, y, button, pointer, mods });
	app.drain_deferred();
	let tab = app.session.tab().expect("a tab").id;
	let crate::session::TabTree::Split { ratio: dragged, .. } =
		app.session.tree(tab).expect("a tree").root
	else {
		panic!("a split root");
	};
	assert!(dragged < 0.45, "the drag moved the divider: {dragged}");
	for _ in 0..3 {
		let _ = poll(&mut app);
	}
	assert_eq!(heard(&app.plugins.registry.plugins[0]), [format!("true true {dragged:.4}")]);
	let crate::session::TabTree::Split { ratio: evened, .. } =
		app.session.tree(tab).expect("a tree").root
	else {
		panic!("a split root");
	};
	assert!((evened - 0.5).abs() < 1e-4, "the plugin's moves landed: {evened}");
}

/// A resize chord and the Even command tell `split_resized` for each split
/// they moved, with its share after the move; one they left alone tells
/// nothing.
#[test]
fn resize_chords_and_even_tell_each_split_they_moved() {
	use crate::{layout::Axis, view::commands};

	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("split_resized", function(ev)
			table.insert(heard, string.format("%d %d %.4f", ev.tab, ev.split, ev.ratio))
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	// `A | (B / C)`, both splits off even.
	app.session.split(Axis::Row);
	app.session.split(Axis::Column);
	let tab = app.session.tab().expect("a tab").id;
	let floor = crate::view::stage::floor(&app);
	let [(outer, _), (inner, _)] = app.session.split_ratios(tab)[..] else {
		panic!("two splits");
	};
	assert!(app.session.set_tab_ratio(tab, outer, 0.3, floor));
	assert!(app.session.set_tab_ratio(tab, inner, 0.7, floor));
	let told = |app: &Tern, splits: &[u64]| -> Vec<String> {
		let now = app.session.split_ratios(tab);
		splits
			.iter()
			.map(|s| {
				let ratio = now.iter().find(|(id, _)| id == s).expect("split").1;
				format!("{tab} {s} {:.4}", f64::from(ratio))
			})
			.collect()
	};
	let _ = poll(&mut app);
	assert!(heard(&app.plugins.registry.plugins[0]).is_empty(), "set_ratio tells nothing");
	// The focused pane (`C`) grows up: only the inner split moves.
	commands::resize(&mut app, crate::layout::Dir::Up);
	let _ = poll(&mut app);
	let mut expected = told(&app, &[inner]);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), expected);
	commands::Command::Equalize.run(&mut app);
	let _ = poll(&mut app);
	expected.extend(told(&app, &[outer, inner]));
	assert_eq!(heard(&app.plugins.registry.plugins[0]), expected);
	// Even again: every split already even, nothing to tell.
	commands::Command::Equalize.run(&mut app);
	let _ = poll(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]).len(), expected.len());
}

/// A double click whose second press slips tells the slip's drag first,
/// with the share it dragged to, then the double click's even share.
#[test]
fn a_slipping_double_click_tells_the_drag_then_the_even_share() {
	use stencil_ui::{InputEvent, Modifiers, Pointer, PointerButton};

	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("split_resized", function(ev)
			table.insert(heard, string.format("%d %.4f", ev.split, ev.ratio))
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.settings.shell = String::from("/bin/sh");
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.session.split(crate::layout::Axis::Row);
	let tab = app.session.tab().expect("a tab").id;
	let split = app.session.split_ratios(tab)[0].0;
	let floor = crate::view::stage::floor(&app);
	assert!(app.session.set_tab_ratio(tab, split, 0.6, floor));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	app.ui.update(0.0);
	app.ui.dispatch_pending();
	app.drain_deferred();
	let grip = app.ui.query_all(".tn-div.row").expect("divider selector")[0];
	let r = app.ui.rect_now(grip).raw();
	let (x, y) = (r.center().x, r.center().y);
	let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
	let slip = x - 6.0;
	// A still first click, then a second press that slips before it lets go.
	for (clicks, to) in [(1, None), (2, Some(slip))] {
		app.ui
			.handle_input(InputEvent::PointerDown { x, y, button, clicks, pointer, mods });
		app.drain_deferred();
		if let Some(x) = to {
			app.ui
				.handle_input(InputEvent::PointerMove { x, y, pointer, mods });
			app.drain_deferred();
		}
		let to = to.unwrap_or(x);
		app.ui
			.handle_input(InputEvent::PointerUp { x: to, y, button, pointer, mods });
		app.ui.dispatch_pending();
		app.drain_deferred();
	}
	let _ = poll(&mut app);
	let heard = heard(&app.plugins.registry.plugins[0]);
	let [dragged, evened] = &heard[..] else {
		panic!("a drag then a double click: {heard:?}");
	};
	let ratio = |line: &str| -> f64 { line.rsplit(' ').next().unwrap().parse().unwrap() };
	assert!(dragged.starts_with(&format!("{split} ")) && evened.starts_with(&format!("{split} ")));
	assert!(ratio(dragged) < 0.6 && ratio(dragged) > 0.55, "the slip's share: {dragged}");
	assert_eq!(evened, &format!("{split} 0.5000"));
}

/// `A | (B / C)` with the outer divider held and moved one frame, then
/// `write` (what `cx.layout:set_ratio` does) given the tab and its outer
/// and inner split; `more` moves the pointer once more before the release.
/// The splits heard, and the tab's ratios after.
fn held_drag(
	write: impl FnOnce(&mut Tern, u64, u64, u64),
	more: bool,
) -> (Vec<String>, u64, u64, Vec<(u64, f32)>) {
	use stencil_ui::{InputEvent, Modifiers, Pointer, PointerButton};

	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("split_resized", function(ev)
			table.insert(heard, string.format("%d", ev.split))
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.settings.shell = String::from("/bin/sh");
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.session.split(crate::layout::Axis::Row);
	app.session.split(crate::layout::Axis::Column);
	let tab = app.session.tab().expect("a tab").id;
	let [(outer, _), (inner, _)] = app.session.split_ratios(tab)[..] else {
		panic!("two splits");
	};
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	app.ui.update(0.0);
	app.ui.dispatch_pending();
	app.drain_deferred();
	let grip = app.ui.query_all(".tn-div.row").expect("divider selector")[0];
	let r = app.ui.rect_now(grip).raw();
	// Above where the inner divider meets it.
	let (x, y) = (r.center().x, r.y + r.h * 0.25);
	let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
	app.ui
		.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
	app.drain_deferred();
	app.ui
		.handle_input(InputEvent::PointerMove { x: x - 40.0, y, pointer, mods });
	app.drain_deferred();
	let _ = stencil_window::Doc::tick(&mut app, 16.0);
	stencil_window::update(&mut app, 16.0);
	write(&mut app, tab, outer, inner);
	let x = if more {
		app.ui
			.handle_input(InputEvent::PointerMove { x: x - 80.0, y, pointer, mods });
		app.drain_deferred();
		x - 80.0
	} else {
		x - 40.0
	};
	app.ui
		.handle_input(InputEvent::PointerUp { x, y, button, pointer, mods });
	app.drain_deferred();
	let _ = poll(&mut app);
	let heard = heard(&app.plugins.registry.plugins[0]);
	(heard, outer, inner, app.session.split_ratios(tab))
}

/// A divider held while a plugin moves another split of the tab tells
/// only the split the drag moved.
#[test]
fn a_drag_tells_only_its_own_split_when_a_plugin_moves_another_meanwhile() {
	let set = |app: &mut Tern, tab, _, inner| {
		let floor = crate::view::stage::floor(app);
		assert!(app.session.set_tab_ratio(tab, inner, 0.3, floor));
	};
	let (heard, outer, _, ratios) = held_drag(set, true);
	assert_eq!(heard, [outer.to_string()]);
	assert!((ratios[1].1 - 0.3).abs() < 1e-4, "the plugin's move stands: {ratios:?}");
}

/// A plugin that sets the held split itself after the drag's last move
/// owns that ratio: the release tells nothing.
#[test]
fn a_drag_tells_nothing_when_a_plugin_sets_the_held_split_after_its_last_move() {
	let set = |app: &mut Tern, tab, outer, _| {
		let floor = crate::view::stage::floor(app);
		assert!(app.session.set_tab_ratio(tab, outer, 0.7, floor));
	};
	let (heard, _, _, ratios) = held_drag(set, false);
	assert_eq!(heard, Vec::<String>::new());
	assert!((ratios[0].1 - 0.7).abs() < 1e-4, "the plugin's move stands: {ratios:?}");
}

/// An edit that leaves the shown tab as it was (`{focus=false}`) unzooms
/// and rezooms it unheard; a real unzoom after it is heard once.
#[test]
fn a_non_revealing_edit_of_a_zoomed_tab_tells_no_zoom_change() {
	let dir = tempfile::tempdir().unwrap();
	let probe = start(
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		heard = {}
		tern.on("zoom_changed", function(ev) table.insert(heard, tostring(ev.zoomed)) end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	app.session.split(crate::layout::Axis::Row);
	app.session.toggle_zoom();
	let _ = poll(&mut app);
	// What `cx.layout:split(..., {focus=false})` does: the split unzooms
	// the tab, the restore zooms it back.
	let shown = crate::session::Shown::capture(&app.session);
	let target = app.session.focus_id().expect("a focused pane");
	let _ =
		app.session
			.split_at(target, crate::layout::Dir::Right, crate::session::Launch::default());
	shown.restore(&mut app.session);
	assert!(app.session.tab().is_some_and(|t| t.zoomed), "the tab is zoomed again");
	let _ = poll(&mut app);
	app.session.toggle_zoom();
	let _ = poll(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["true", "false"]);
}

/// Runs `git args` in `dir`; whether it succeeded.
fn git(dir: &std::path::Path, args: &[&str]) -> bool {
	std::process::Command::new("git")
		.args(args)
		.current_dir(dir)
		.output()
		.expect("git runs")
		.status
		.success()
}

/// Makes `dir` a repository with `a.txt` committed on `main`: its root as
/// git resolves it.
fn repository(dir: &std::path::Path) -> PathBuf {
	assert!(git(dir, &["init", "-q", "-b", "main"]));
	for (key, value) in
		[("user.name", "Test"), ("user.email", "test@example.com"), ("commit.gpgsign", "false")]
	{
		assert!(git(dir, &["config", key, value]));
	}
	std::fs::write(dir.join("a.txt"), "one\n").expect("write");
	assert!(git(dir, &["add", "-A"]));
	assert!(git(dir, &["commit", "-q", "-m", "first"]));
	dir.canonicalize().expect("a root")
}

/// Adds `count` commits that change nothing to `dir`'s `main`.
fn more_history(dir: &std::path::Path, count: usize) {
	use std::io::Write as _;

	let commit =
		"commit refs/heads/main\ncommitter Test <test@example.com> 1800000000 +0000\ndata 0\n";
	let mut import = std::process::Command::new("git")
		.args(["fast-import", "--quiet"])
		.current_dir(dir)
		.stdin(std::process::Stdio::piped())
		.spawn()
		.expect("git runs");
	let stream = format!("{commit}from refs/heads/main^0\n\n{}", commit.repeat(count - 1));
	let mut stdin = import.stdin.take().expect("a pipe");
	stdin.write_all(stream.as_bytes()).expect("write");
	drop(stdin);
	assert!(import.wait().expect("git runs").success());
}

/// Polls until `done` holds.
fn until(app: &mut Tern, done: impl Fn(&Tern) -> bool) {
	let start = Instant::now();
	while !done(app) {
		assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for the worker");
		std::thread::sleep(Duration::from_millis(10));
		app.poll();
	}
}

/// Opens the repository holding `dir`, no git block showing it (a shown one
/// is watched, and reads again on its own), and waits for its first read:
/// its place.
fn open_repo(app: &mut Tern, dir: &std::path::Path) -> Place {
	let dir = Place::local(dir.to_path_buf());
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.session.repos.open(&dir);
	until(app, |app| app.session.repos.holding(&dir).is_some_and(|r| r.ready));
	let root = app.session.repos.holding(&dir).expect("open").root.clone();
	Place::local(root)
}

/// Reads `root`'s repository again, as a poll or its watch would, and hands
/// out what that found.
fn refresh(app: &mut Tern, root: &Place) {
	let reads = |app: &Tern| {
		let repo = app.session.repos.get(root).expect("open");
		repo.status_read().count
	};
	let before = reads(app);
	app.session.repos.refresh(root);
	until(app, |app| reads(app) > before);
	app.poll();
	app.poll();
}

/// A plugin noting where the tabs are at every `settings_changed`.
const SETTINGS_PROBE: &str = r#"
	heard = {}
	tern.on("settings_changed", function(ev, cx)
		assert(next(ev) == nil)
		table.insert(heard, cx.settings:get("tabs"))
	end)
"#;

/// Renders, then hands out what that queued.
fn show(app: &mut Tern) {
	app.render();
	poll(app);
}

#[test]
fn settings_tell_plugins_once_per_batch_of_changes() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = event_app(vec![start(dir.path(), "probe", SETTINGS_PROBE)]);
	app.session.settings.tabs = TabOrientation::Horizontal;
	show(&mut app);
	show(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), [""; 0], "the start is no change");

	app.session.set_tab_orientation(TabOrientation::Vertical);
	app.session.toggle_copy_on_select();
	show(&mut app);
	show(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["Vertical"]);

	app.session.save_settings();
	show(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["Vertical"], "a save of the same");

	app.session.set_tab_orientation(TabOrientation::Horizontal);
	app.session.set_tab_orientation(TabOrientation::Vertical);
	show(&mut app);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["Vertical"], "changed and put back");
}

/// A handler that saves a preference hears of it once more, then rests.
#[test]
fn a_plugin_hears_the_settings_it_saves() {
	let dir = tempfile::tempdir().expect("tmp");
	let entry = r#"
		heard = {}
		tern.on("settings_changed", function(_, cx)
			table.insert(heard, cx.settings:get("tabs"))
			cx.settings:set("tabs", "Horizontal")
		end)
	"#;
	let mut app = event_app(vec![start(dir.path(), "probe", entry)]);
	app.session.settings.tabs = TabOrientation::Horizontal;
	show(&mut app);
	app.session.set_tab_orientation(TabOrientation::Vertical);
	for _ in 0..4 {
		show(&mut app);
	}
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["Vertical", "Horizontal"]);
}

/// Saving a preference renders without a session wake: the render itself
/// has to bring the next poll.
#[test]
fn a_render_wakes_the_plugins_for_changed_settings_only() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut app = event_app(vec![start(dir.path(), "probe", SETTINGS_PROBE)]);
	poll(&mut app);
	app.render();
	app.ui.drain_work();
	app.drain_deferred();
	let before = heard(&app.plugins.registry.plugins[0]).len();
	app.render();
	app.ui.drain_work();
	app.drain_deferred();
	assert_eq!(heard(&app.plugins.registry.plugins[0]).len(), before, "nothing changed");

	let next = match app.session.settings.tabs {
		TabOrientation::Horizontal => TabOrientation::Vertical,
		TabOrientation::Vertical => TabOrientation::Horizontal,
	};
	app.session.settings.tabs = next;
	app.render();
	app.ui.drain_work();
	app.drain_deferred();
	assert_eq!(heard(&app.plugins.registry.plugins[0]).len(), before + 1);
}

/// A plugin noting the root of every `git_changed`.
const GIT_PROBE: &str = r#"
	heard = {}
	tern.on("git_changed", function(ev) table.insert(heard, ev.repo) end)
"#;

#[test]
fn a_repository_tells_plugins_once_per_change() {
	let dir = tempfile::tempdir().expect("tmp");
	let work = tempfile::tempdir().expect("tmp");
	let root = repository(work.path()).to_string_lossy().into_owned();
	let mut app = event_app(vec![start(dir.path(), "probe", GIT_PROBE)]);
	let place = open_repo(&mut app, work.path());
	let work = work.path();
	let write = |text: &str| std::fs::write(work.join("a.txt"), text).is_ok();
	let changes: [(&str, &dyn Fn() -> bool); 9] = [
		("an edit", &|| write("feature\n")),
		("another edit of the file", &|| write("the feature\n")),
		("staging", &|| git(work, &["add", "a.txt"])),
		("a commit", &|| git(work, &["commit", "-q", "-m", "second"])),
		("a branch checked out at the same commit", &|| {
			git(work, &["checkout", "-q", "-b", "feature"])
		}),
		("an upstream", &|| git(work, &["branch", "-q", "-u", "main"])),
		("a commit on another branch", &|| {
			git(work, &["checkout", "-q", "-b", "other", "main~1"])
				&& write("other\n")
				&& git(work, &["commit", "-q", "-am", "third"])
		}),
		("a merge that stops on a conflict", &|| !git(work, &["merge", "-q", "feature"])),
		("ending the merge", &|| git(work, &["merge", "--abort"])),
	];
	for (at, (what, change)) in changes.iter().enumerate() {
		assert!(change(), "{what}");
		refresh(&mut app, &place);
		assert_eq!(heard(&app.plugins.registry.plugins[0]), vec![root.clone(); at + 1], "{what}");
	}
}

#[test]
fn a_repository_stays_silent_when_nothing_in_it_changed() {
	let dir = tempfile::tempdir().expect("tmp");
	let work = tempfile::tempdir().expect("tmp");
	repository(work.path());
	more_history(work.path(), 600);
	let mut app = event_app(vec![start(dir.path(), "probe", GIT_PROBE)]);
	app.poll();
	let place = open_repo(&mut app, work.path());
	refresh(&mut app, &place);

	let rows = |app: &Tern| {
		let repo = app.session.repos.get(&place).expect("open");
		repo.snap.commits.len()
	};
	let before = rows(&app);
	let repo = app.session.repos.get_mut(&place).expect("open");
	let commit = repo.snap.commits[1].id.clone();
	repo.select_commit(&commit, false, false);
	repo.load_more();
	until(&mut app, |app| rows(app) > before);
	app.poll();
	app.poll();
	assert!(app.plugins.repos.is_some(), "the plugin listens");
	assert_eq!(heard(&app.plugins.registry.plugins[0]), [""; 0]);
}

#[test]
fn changes_before_a_frame_are_one_event_per_repository() {
	let dir = tempfile::tempdir().expect("tmp");
	let work = tempfile::tempdir().expect("tmp");
	let other = tempfile::tempdir().expect("tmp");
	let root = repository(work.path()).to_string_lossy().into_owned();
	repository(other.path());
	let mut app = event_app(vec![start(dir.path(), "probe", GIT_PROBE)]);
	let place = open_repo(&mut app, work.path());
	let beside = open_repo(&mut app, other.path());

	std::fs::write(work.path().join("a.txt"), "two\n").expect("write");
	assert!(git(work.path(), &["commit", "-q", "-am", "second"]));
	std::fs::write(work.path().join("a.txt"), "three\n").expect("write");
	refresh(&mut app, &place);
	refresh(&mut app, &beside);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), [root]);
}

/// The repository is open through a directory in it: the event names its
/// root, the one `cx.git` answers with.
#[test]
fn git_changed_names_the_root_plugins_read() {
	let dir = tempfile::tempdir().expect("tmp");
	let work = tempfile::tempdir().expect("tmp");
	repository(work.path());
	let sub = work.path().join("sub");
	std::fs::create_dir(&sub).expect("a directory");
	let probe = start(
		dir.path(),
		"probe",
		r#"
		heard = {}
		tern.on("git_changed", function(ev, cx)
			cx.git:repo(ev.repo):next(function(repo, err, cx)
				assert(repo, err)
				cx.git:status(ev.repo):next(function(status, err)
					assert(status, err)
					table.insert(heard, tostring(repo.root == ev.repo))
					table.insert(heard, status.unstaged[1].path)
				end)
			end)
		end)
	"#,
	);
	let mut app = event_app(vec![probe]);
	let place = open_repo(&mut app, &sub);
	std::fs::write(sub.join("new.txt"), "new\n").expect("write");
	refresh(&mut app, &place);
	until(&mut app, |app| heard(&app.plugins.registry.plugins[0]).len() == 2);
	assert_eq!(heard(&app.plugins.registry.plugins[0]), ["true", "sub/new.txt"]);
}

#[test]
fn repositories_are_not_compared_while_no_plugin_listens() {
	let dir = tempfile::tempdir().expect("tmp");
	let work = tempfile::tempdir().expect("tmp");
	repository(work.path());
	let mut app = event_app(vec![start(dir.path(), "probe", "heard = {}")]);
	let place = open_repo(&mut app, work.path());
	std::fs::write(work.path().join("a.txt"), "two\n").expect("write");
	refresh(&mut app, &place);
	assert!(app.plugins.repos.is_none());
}

/// A plugin edited after the launch read it, before the window watched it.
#[test]
fn a_launch_picks_up_an_edit_made_before_its_watch() {
	let dir = tempfile::tempdir().expect("tmp");
	// SAFETY: nextest runs each test in a process of its own; nothing else
	// reads the environment here.
	unsafe { std::env::set_var(crate::settings::CONFIG_DIR_ENV, dir.path()) };
	let plugins = dir.path().join("plugins");
	let package = plugins.join("probe");
	std::fs::create_dir_all(&package).expect("a package");
	std::fs::write(
		package.join("plugin.toml"),
		"schema = 1\nid = \"probe\"\nname = \"Probe\"\nversion = \"1\"\nwindow = \
		 \"window.luau\"\nstyles = [\"probe.css\"]\n",
	)
	.expect("a manifest");
	std::fs::write(package.join("window.luau"), "").expect("an entry");
	let style = |color: &str| {
		std::fs::write(package.join("probe.css"), format!("html {{ --probe: {color} }}"))
			.expect("a sheet");
	};
	style("red");
	let read = manifest::load(&plugins);
	assert_eq!(read.packages.len(), 1, "{:?}", read.problems);
	style("blue");

	let session = Session::new(Settings::default(), dir.path().into(), false);
	let mut app = Tern::unrendered(session, Some(read));
	let blue = Some(stencil_color::Rgba::from_u32(0x0000ff));
	let deadline = Instant::now() + std::time::Duration::from_secs(5);
	loop {
		poll(&mut app);
		stencil_window::update(&mut app, 0.0);
		let root = app.ui.node(app.ui.root());
		let color = root.style().computed.var_color("--probe");
		if color == blue {
			break;
		}
		assert!(Instant::now() < deadline, "still {color:?}");
		std::thread::sleep(std::time::Duration::from_millis(5));
	}
}
