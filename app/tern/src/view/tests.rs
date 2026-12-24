/// A `#fragment` finds its heading as GitHub anchors it: repeats
/// numbered per view, an emoji's dash kept, `user-content-` and case
/// ignored, and only under the root asked.
#[test]
fn fragments_find_their_headings_as_github_anchors_them() {
	use stencil_ui::{Document, Tag};
	let mut ui = Document::new();
	let body = ui.body();
	let view = |ui: &mut Document, parent, anchors: &[&str]| {
		let md = ui.create(Tag::Div);
		ui.add_class(md, "md");
		ui.append(parent, md);
		anchors
			.iter()
			.map(|anchor| {
				let h = ui.create(Tag::H2);
				ui.set_attr(h, "data-anchor", (*anchor).to_owned());
				ui.append(md, h);
				h
			})
			.collect::<Vec<_>>()
	};
	let pane = ui.create(Tag::Div);
	ui.append(body, pane);
	let other = ui.create(Tag::Div);
	ui.append(body, other);
	let elsewhere = view(&mut ui, other, &["setup"]);
	let first = view(&mut ui, pane, &["notes", "-rocket-launch", "notes"]);
	let second = view(&mut ui, pane, &["notes", "setup"]);
	let find = |fragment| super::heading_in(&ui, pane, fragment);
	assert_eq!(find("#notes"), Some(first[0]));
	assert_eq!(find("#notes-1"), Some(first[2]));
	assert_eq!(find("#user-content-Rocket-Launch"), None, "the emoji's dash is kept");
	assert_eq!(find("#-rocket-launch"), Some(first[1]));
	assert_eq!(find("#user-content-setup"), Some(second[1]));
	assert_ne!(find("#setup"), Some(elsewhere[0]), "another pane's heading");
	assert_eq!(find("#missing"), None);
}

#[cfg(native)]
#[test]
fn overdue_plugin_wakes_do_not_multiply_a_self_rearming_timer() {
	use crate::{plugins, session::Session, settings::Settings};

	let dir = tempfile::tempdir().unwrap();
	let mut app = super::Tern::new(Session::new(Settings::default(), dir.path().to_owned(), true));
	app.poll();
	app.ui.update(0.0);
	app.ui.run_callbacks();
	app.drain_deferred();
	plugins::load_entry(
		&mut app,
		dir.path(),
		"probe",
		r#"
		local tern = require("tern")
		local n = 0
		local function tick()
			n += 1
			tern.command({id = "tick" .. n, title = "Tick " .. n, run = function() end})
			tern.timer(0, tick)
		end
		tern.timer(0, tick)
	"#,
	);
	// Several service deliveries find the same due work before a frame.
	let now = super::Instant::now();
	for _ in 0..8 {
		app.wake_for_plugins(now);
	}
	for turn in 1..=2 {
		app.ui.update(turn as f64 * 2.0);
		app.ui.run_callbacks();
		app.drain_deferred();
		assert_eq!(app.plugins.commands().len(), turn);
	}
}

/// A headless window with a package `probe` whose `window.luau` is `entry`,
/// loaded the way world command `plugins fixtures` loads packages.
#[cfg(desktop)]
fn probe_window(entry: &str) -> (super::Tern, tempfile::TempDir) {
	use crate::{plugins, session::Session, settings::Settings};

	let dir = tempfile::tempdir().unwrap();
	let probe = dir.path().join("probe");
	std::fs::create_dir_all(&probe).unwrap();
	std::fs::write(
		probe.join("plugin.toml"),
		"schema = 1\nid = \"probe\"\nname = \"Probe\"\nversion = \"1\"\nwindow = \"window.luau\"\n",
	)
	.unwrap();
	std::fs::write(probe.join("window.luau"), entry).unwrap();
	let mut app = super::Tern::new(Session::new(Settings::default(), dir.path().to_owned(), true));
	app.poll();
	app.ui.update(0.0);
	app.ui.run_callbacks();
	app.drain_deferred();
	plugins::use_dir_here(dir.path().to_owned());
	app.session.reload_plugins();
	plugins::reload(&mut app);
	(app, dir)
}

/// What a headless frame does to the plugins at app time `ms`: moves their
/// clock, runs the document's timers and delivers what the services
/// published. It never polls the plugins itself, so only a poll the window
/// scheduled for them reaches them.
#[cfg(desktop)]
fn plugin_frame(app: &mut super::Tern, ms: f64) {
	app.tick_plugin_clock(ms);
	app.ui.update(ms);
	app.ui.run_callbacks();
	app.drain_deferred();
	app.deliver_services();
}

/// Plugin source whose `tick` counts itself as a command and re-arms.
#[cfg(desktop)]
const TICKING_WINDOW: &str = r#"
	local tern = require("tern")
	local n = 0
	local function tick()
		n += 1
		tern.command({id = "tick" .. n, title = "Tick " .. n, run = function() end})
		tern.timer(100, tick)
	end
"#;

#[cfg(desktop)]
#[test]
fn a_window_timer_armed_by_plugins_reload_fires_as_time_passes() {
	let entry = format!("{TICKING_WINDOW}\ntern.timer(100, tick)\n");
	let (mut app, _dir) = probe_window(&entry);
	assert_eq!(app.plugins.commands().len(), 0, "nothing is due at load");
	for tick in 1..=4 {
		plugin_frame(&mut app, f64::from(tick) * 150.0);
		assert_eq!(app.plugins.commands().len(), tick as usize, "one tick per 150 ms frame");
	}
	// Time standing still leaves the pending timer and its poll alone.
	let scheduled = app.wakes.plugin_wake;
	assert!(scheduled.is_some(), "the pending timer has a poll scheduled");
	for _ in 0..5 {
		plugin_frame(&mut app, 600.0);
	}
	assert_eq!(app.plugins.commands().len(), 4);
	assert_eq!(app.wakes.plugin_wake, scheduled, "frames without time passing rescheduled the poll");
}

/// `tern plugin reload <id>` reloads one package: a timer its new code
/// arms fires too.
#[cfg(desktop)]
#[test]
fn a_window_timer_armed_by_one_plugin_reload_fires_as_time_passes() {
	let (mut app, dir) = probe_window("");
	plugin_frame(&mut app, 150.0);
	assert_eq!(app.plugins.commands().len(), 0, "the plugin armed nothing");
	let entry = format!("{TICKING_WINDOW}\ntern.timer(100, tick)\n");
	std::fs::write(dir.path().join("probe").join("window.luau"), entry).unwrap();
	crate::plugins::reload_one(&mut app, "probe");
	assert_eq!(app.plugins.commands().len(), 0, "nothing is due at load");
	for tick in 1..=3 {
		plugin_frame(&mut app, 150.0 + f64::from(tick) * 150.0);
		assert_eq!(app.plugins.commands().len(), tick as usize, "one tick per 150 ms frame");
	}
}

#[cfg(desktop)]
#[test]
fn a_window_timer_armed_by_a_command_fires_as_time_passes() {
	let entry = format!(
		r#"{TICKING_WINDOW}
		tern.command({{id = "go", title = "Go", run = function() tern.timer(100, tick) end}})
		"#
	);
	let (mut app, _dir) = probe_window(&entry);
	plugin_frame(&mut app, 150.0);
	assert_eq!(app.plugins.commands().len(), 1, "only the command, no timer yet");
	assert!(crate::plugins::run_action(&mut app, "plugin.probe.go"));
	for tick in 1..=3 {
		plugin_frame(&mut app, 150.0 + f64::from(tick) * 150.0);
		assert_eq!(app.plugins.commands().len(), 1 + tick as usize, "one tick per 150 ms frame");
	}
}

/// Real time passes while the plugins' clock holds still (`tern shot`, a
/// test): a timer a handler arms then is still due before an older, longer
/// one.
#[cfg(desktop)]
#[test]
fn a_sooner_window_timer_armed_after_real_time_passed_fires_first() {
	let has = |app: &super::Tern, id: &str| {
		app.plugins
			.commands()
			.iter()
			.any(|c| c.action == format!("plugin.probe.{id}"))
	};
	let entry = r#"
		local tern = require("tern")
		tern.command({id = "go", title = "Go", run = function()
			tern.timer(100, function() tern.command({id = "short", title = "Short", run = function() end}) end)
		end})
		tern.timer(200, function() tern.command({id = "long", title = "Long", run = function() end}) end)
	"#;
	let (mut app, _dir) = probe_window(entry);
	std::thread::sleep(std::time::Duration::from_millis(400));
	assert!(crate::plugins::run_action(&mut app, "plugin.probe.go"));
	plugin_frame(&mut app, 150.0);
	assert!(has(&app, "short"), "the 100 ms timer fires once virtual time passes it");
	assert!(!has(&app, "long"), "the 200 ms timer is not due yet");
	plugin_frame(&mut app, 250.0);
	assert!(has(&app, "long"));
}

#[test]
fn plugin_scheme_links_are_never_handed_to_the_system() {
	assert!(super::plugin_scheme("tern-x://hello"));
	assert!(super::plugin_scheme("TERN-Example:thing"));
	assert!(!super::plugin_scheme("tern://open"));
	assert!(!super::plugin_scheme("https://tern-x.dev"));
	assert!(!super::plugin_scheme("mailto:tern-x@example.com"));
	assert!(!super::plugin_scheme("file:///tmp/tern-x"));
}

/// Live edits parse without errors, whether the source parser reads
/// declarations with their rules or separately.
#[test]
fn stylesheets_parse() -> std::io::Result<()> {
	use std::{fs, path::Path};

	use stencil_ui::css::{StyleRule, parse_stylesheet, parse_stylesheet_deferred};

	fn check(name: &str, css: &str) {
		let (eager, errors) = parse_stylesheet(css, name);
		assert!(errors.is_empty(), "{name}: {errors:?}");
		let (deferred, errors) = parse_stylesheet_deferred(css, name);
		assert!(errors.is_empty(), "{name}: {errors:?}");
		assert_eq!(eager.rules.len(), deferred.rules.len(), "{name}");
		for (eager, rule) in eager.rules.iter().zip(deferred.rules) {
			let (declarations, errors) = rule.declarations.parse(css, name);
			assert!(errors.is_empty(), "{name}: {errors:?}");
			let StyleRule { selectors, media, layer, conditions, starting, line, column, .. } = rule;
			let rule =
				StyleRule { selectors, declarations, media, layer, conditions, starting, line, column };
			assert_eq!(eager, &rule, "{name}");
		}
		assert_eq!(eager.keyframes, deferred.keyframes, "{name}");
	}

	// Cover lazy and platform-specific views without mounting them all.
	fn check_dir(dir: &Path) -> std::io::Result<()> {
		for entry in fs::read_dir(dir)? {
			let entry = entry?;
			let path = entry.path();
			if entry.file_type()?.is_dir() {
				check_dir(&path)?;
			} else if path.extension().is_some_and(|ext| ext == "css") {
				check(&path.to_string_lossy(), &fs::read_to_string(&path)?);
			}
		}
		Ok(())
	}

	<super::Tern as stencil_window::App>::register_plugins();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let packs = [&stencil_theme_geist::GEIST, &stencil_theme_geist::PRODUCT];
	let sheets = packs
		.iter()
		.flat_map(|pack| pack.tokens)
		.chain([&stencil_kit::sheets::BASE])
		.chain(packs.iter().flat_map(|pack| pack.skins))
		.chain(stencil_kit::SHEETS)
		.chain(stencil_markdown_view::SHEETS)
		.chain([&stencil_termview::SHEET])
		.chain(tern_surface::SHEETS)
		.chain([&stencil_canvas::view::SHEET])
		.chain(stencil_editor::SHEETS);
	for sheet in sheets {
		check(sheet.name, sheet.css);
	}
	check_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("styles"))
}

/// Shared class names must not leak styles between unrelated components.
#[test]
fn component_styles_stay_in_their_components() {
	use stencil_ui::{
		Document, Tag,
		css::{Keyword, Property},
		sheet,
	};

	<super::Tern as stencil_window::App>::register_plugins();
	<stencil_kit::Kit as stencil_ui::Plugin>::register();
	let mut ui = Document::new();
	let packs = [&stencil_theme_geist::GEIST, &stencil_theme_geist::PRODUCT];
	stencil_kit::install(&mut ui, &packs);
	stencil_kit::add_sheets(&mut ui, stencil_markdown_view::SHEETS);
	stencil_kit::add_sheets(&mut ui, &[stencil_termview::SHEET]);
	stencil_kit::add_sheets(&mut ui, tern_surface::SHEETS);
	stencil_kit::add_sheets(&mut ui, &[super::SHELL, super::THEMES]);
	stencil_kit::add_sheets(&mut ui, stencil_editor::SHEETS);
	let root = ui.root();
	ui.style(root).var("--tn-zoom", 1.25);

	let el = |ui: &mut Document, parent, classes: &str| {
		let el = ui.create(Tag::Div);
		for class in classes.split_whitespace() {
			ui.add_class(el, class);
		}
		ui.append(parent, el);
		el
	};
	let body = ui.body();
	let tn_sql = el(&mut ui, body, "tn-sql");
	ui.attach_component_sheets(
		tn_sql,
		"tn-sql",
		std::iter::once(&super::sqlite::SHEET).chain(super::sqlite::SKINS),
	);
	let sqlite_bar = el(&mut ui, tn_sql, "sq-bar");
	let region = el(&mut ui, body, "sf-region sf-layer");
	ui.style(region).set(Property::Zoom, 1.25);
	let picker = el(&mut ui, region, "sf sf-picker sq-bar");
	let picker_icon = el(&mut ui, picker, "pk-ic");
	let hand = el(&mut ui, body, "pk-hand");
	ui.attach_component_sheets(hand, "park", &[sheet!("../../styles/park.css")]);
	let card = el(&mut ui, hand, "pk-c");
	let card_icon = el(&mut ui, card, "pk-ic");
	let avatar = el(&mut ui, region, "sf-avatar logo");
	let plain_avatar = el(&mut ui, region, "sf-avatar");
	let peek = el(&mut ui, body, "tp zoom");
	ui.attach_component_sheets(peek, "peek", &[sheet!("../../styles/peek.css")]);
	let stage = el(&mut ui, body, "tn-stage");
	ui.attach_component_sheets(stage, super::stage::STAGE_HOST, &[
		super::stage::STAGE,
		sheet!("../../styles/pip.css"),
	]);
	let guide = el(&mut ui, stage, "tn-pip-g tl");
	let tabs = el(&mut ui, body, "tl-ctl");
	ui.attach_component_sheets(tabs, "tabs", &[sheet!("../../styles/tabs.css")]);
	let head = el(&mut ui, stage, "tn-head");
	let head_status = el(&mut ui, head, "tn-st");
	let palette = el(&mut ui, body, "");
	ui.set_attr(palette, "id", "pal");
	ui.attach_component_sheets(palette, "palette", &[
		sheet!("../../styles/overlays.css"),
		sheet!("../../styles/deck.css", filter = "monochrome"),
	]);
	let palette_status = el(&mut ui, palette, "tn-st tn-pl-st");
	ui.set_attr(palette_status, "data-st", "working");
	ui.update(0.0);

	assert_eq!(
		ui.node(sqlite_bar).style().computed.zoom(),
		1.25,
		"the block's own toolbar follows the font"
	);
	assert_eq!(
		ui.node(picker).style().computed.zoom(),
		1.25,
		"the picker is zoomed by its region alone"
	);
	assert_eq!(
		ui.node(picker).style().computed.font_size(),
		16.25,
		"SQLite's toolbar font does not override the picker"
	);
	assert_eq!(
		ui.node(picker_icon).style().computed.font_size(),
		16.25,
		"the picker icon keeps its own font"
	);
	assert_eq!(
		ui.node(card_icon).style().computed.font_size(),
		20.0,
		"parked cards keep their icon size"
	);
	assert!(
		ui.node(card_icon)
			.style()
			.computed
			.is(Property::Width, Keyword::Auto),
		"picker icon sizing does not reach parked cards"
	);
	assert!(
		ui.node(peek)
			.style()
			.computed
			.is(Property::Height, Keyword::Auto),
		"the diagram zoom control does not set the peek's height"
	);
	assert_eq!(
		ui.node(avatar)
			.style()
			.computed
			.get(Property::BorderTopLeftRadius),
		ui.node(plain_avatar)
			.style()
			.computed
			.get(Property::BorderTopLeftRadius),
		"the home button does not round provider avatars"
	);
	assert_eq!(
		ui.node(guide)
			.style()
			.computed
			.color(Property::BackgroundColor)
			.a(),
		0.0,
		"PiP guides do not take a traffic light's fill"
	);
	assert!(
		ui.node(head_status)
			.style()
			.computed
			.is(Property::Display, Keyword::None),
		"empty pane-header statuses stay hidden"
	);
	assert!(
		ui.node(palette_status)
			.style()
			.computed
			.is(Property::Display, Keyword::InlineFlex),
		"palette status chips are not hidden by the pane header"
	);
}

/// A click outside Settings closes it from a deferred action that no view
/// tracks: the drain that runs it must present the sheet's scrim again, or the
/// dark scrim stays and keeps catching clicks until something else renders.
#[test]
fn a_scrim_click_closes_settings_and_its_scrim_in_the_same_turn() {
	use super::{Tern, defer, prefs};
	use crate::{session::Session, settings::Settings};

	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	// As the palette's or a menu's command opens it.
	defer(&mut app.ui, |app| prefs::open(app, None));
	app.drain_deferred();
	let scrim = app.ui.query_all(".tn-pf-scrim").unwrap()[0];
	assert!(prefs::is_open(&app), "the command opened Settings");
	assert!(app.ui.matches(scrim, ".on"), "the open sheet dims the stage");

	assert!(app.ui.click(scrim));
	app.drain_deferred();
	assert!(!prefs::is_open(&app), "the scrim click closed Settings");
	assert!(!app.ui.matches(scrim, ".on"), "the scrim went with the sheet");
}

#[cfg(desktop)]
#[test]
fn carly_outgoing_bubble_paints_an_opaque_contrast_safe_fill_in_both_appearances() {
	use stencil_ui::css::Property;

	use super::{Tern, carly};
	use crate::{
		session::Session,
		settings::{Settings, ThemePref},
	};

	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	carly::block::open(&mut app);
	carly::world::Script::Ask(String::from("hello"))
		.run(&mut app)
		.unwrap();
	app.render();

	for appearance in [ThemePref::Light, ThemePref::Dark] {
		app.session.set_appearance(appearance);
		app.apply_theme(false);
		app.ui.update(0.0);

		let bubbles = app.ui.query_all(".cb-side.out .cb-bubble").unwrap();
		assert_eq!(bubbles.len(), 1, "{appearance:?}: expected one mounted outgoing bubble");
		let computed = &app.ui.node(bubbles[0]).style().computed;
		let bg = computed.color(Property::BackgroundColor);
		let fg = computed.color(Property::Color);
		assert_eq!(bg.a(), 1.0, "{appearance:?}: outgoing bubble background must be opaque");
		let contrast = fg.to_rgba8().rgb().contrast(bg.to_rgba8().rgb());
		assert!(contrast >= 4.5, "{appearance:?}: bubble contrast {contrast:.2}:1 < 4.5:1");
	}
}

#[cfg(native)]
#[test]
fn lens_bar_selected_option_stays_legible_when_backdrop_flips() {
	use stencil_ui::{
		Retention, Tag,
		color::Rgba,
		css::{Keyword, Property},
		gfx::{Gpu, Image, Rect, Renderer},
		headless::{self, Phase},
		input::{InputEvent, Modifiers, Pointer},
	};

	use super::Tern;
	use crate::{
		session::Session,
		settings::{Settings, ThemePref},
	};
	fn rel_luma(c: Rgba) -> f32 {
		let lin = |v: f32| {
			let v = v.clamp(0.0, 1.0);
			if v <= 0.04045 {
				v / 12.92
			} else {
				((v + 0.055) / 1.055).powf(2.4)
			}
		};
		0.2126 * lin(c.0[0]) + 0.7152 * lin(c.0[1]) + 0.0722 * lin(c.0[2])
	}

	fn over(fg: Rgba, bg: Rgba) -> Rgba {
		let a = fg.a().clamp(0.0, 1.0);
		Rgba::new(
			fg.0[0] * a + bg.0[0] * (1.0 - a),
			fg.0[1] * a + bg.0[1] * (1.0 - a),
			fg.0[2] * a + bg.0[2] * (1.0 - a),
			1.0,
		)
	}

	fn contrast(fg: Rgba, bg: Rgba) -> f32 {
		let l1 = rel_luma(fg);
		let l2 = rel_luma(bg);
		let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
		(hi + 0.05) / (lo + 0.05)
	}

	fn sample_rendered_pill(
		frame: &Image,
		pill: Rect,
		under: Rgba,
		expect_dark_text: bool,
	) -> (Rgba, Rgba, f32) {
		let x0 = (pill.x.ceil().max(0.0) as u32 + 2).min(frame.width);
		let y0 = (pill.y.ceil().max(0.0) as u32 + 2).min(frame.height);
		let x1 = ((pill.x + pill.w).floor().max(0.0) as u32)
			.saturating_sub(2)
			.min(frame.width);
		let y1 = ((pill.y + pill.h).floor().max(0.0) as u32)
			.saturating_sub(2)
			.min(frame.height);
		assert!(x1 > x0 + 4 && y1 > y0 + 2, "rendered pill rect too small: {pill:?}");
		let mut samples = Vec::with_capacity(((x1 - x0) * (y1 - y0)) as usize);
		for y in y0..y1 {
			for x in x0..x1 {
				samples.push(over(Rgba::from(frame.pixel(x, y)), under));
			}
		}
		samples.sort_by(|a, b| rel_luma(*a).total_cmp(&rel_luma(*b)));
		let bg = samples[samples.len() / 2];
		let fg = if expect_dark_text {
			samples[0]
		} else {
			*samples.last().unwrap()
		};
		(fg, bg, contrast(fg, bg))
	}

	let gpu = Gpu::new().expect("GPU");
	let mut renderer = Renderer::new(&gpu);
	let mut app = Tern::new(Session::new(
		Settings { theme: ThemePref::Light, ..Settings::default() },
		std::env::temp_dir(),
		true,
	));
	stencil_kit::set_glass(&mut app.ui);
	super::picker::sync_style(&mut app);
	app.apply_theme(false);
	app.ui.set_viewport(320.0, 200.0, 1.0);

	// Hide default shell chrome so the translucent window clear lies directly
	// under the fragment.
	if let Ok(panels) = app.ui.query_all("#panel") {
		for n in panels {
			app.ui.style(n).set(Property::Display, Keyword::None);
		}
	}

	let body = app.ui.body();
	let region = app.ui.create(Tag::Div);
	app.ui.add_class(region, "sf-region");
	app.ui.add_class(region, "sf-main");
	app.ui.set_retention(region, Retention::WINDOWED);
	app.ui
		.style(region)
		.set(Property::Position, Keyword::Fixed)
		.set(Property::Left, 20.0)
		.set(Property::Top, 40.0)
		.set(Property::Width, 260.0)
		.set(Property::Height, 80.0);
	app.ui.append(body, region);

	// Paint solid test backdrops inside the same retained fragment so backdrop
	// sensing reads them.
	let plate = app.ui.create(Tag::Div);
	app.ui
		.style(plate)
		.set(Property::Position, Keyword::Absolute)
		.set(Property::Left, 0.0)
		.set(Property::Top, 0.0)
		.text(Property::Width, "100%")
		.text(Property::Height, "100%")
		.set(Property::Display, Keyword::None);
	app.ui.append(region, plate);

	let block = app.ui.create(Tag::Div);
	app.ui.add_class(block, "sf");
	app.ui.add_class(block, "sf-block");
	app.ui.style(block).set(Property::MarginTop, 30.0);
	app.ui.append(region, block);

	let bar = app.ui.create(Tag::Div);
	app.ui.add_class(bar, "sf-block-bar");
	app.ui.append(block, bar);

	let seg = app.ui.create(Tag::Div);
	app.ui.add_class(seg, "sf-block-seg");
	app.ui.append(bar, seg);

	let opt_on = app.ui.create(Tag::Button);
	app.ui.add_class(opt_on, "sf-block-opt");
	app.ui.add_class(opt_on, "on");
	app.ui.append_text(opt_on, "Native");
	app.ui.append(seg, opt_on);

	let opt_raw = app.ui.create(Tag::Button);
	app.ui.add_class(opt_raw, "sf-block-opt");
	app.ui.append_text(opt_raw, "Raw");
	app.ui.append(seg, opt_raw);

	let mdl = app.ui.create(Tag::Div);
	app.ui.add_class(mdl, "mdl");
	app.ui
		.style(mdl)
		.set(Property::Position, Keyword::Absolute)
		.set(Property::Left, 0.0)
		.set(Property::Bottom, 0.0)
		.set(Property::Width, 80.0)
		.set(Property::Height, 24.0)
		.set(Property::Display, Keyword::None);
	let mdl_ic = app.ui.create(Tag::Div);
	app.ui.add_class(mdl_ic, "mdl-ic");
	app.ui
		.style(mdl_ic)
		.set(Property::Width, 24.0)
		.set(Property::Height, 24.0);
	app.ui.append(mdl, mdl_ic);
	app.ui.append(region, mdl);

	app.ui.update(0.0);
	let bar_center = app.ui.rect(bar).raw().center();
	app.ui.handle_input(InputEvent::PointerMove {
		x:       bar_center.x,
		y:       bar_center.y,
		pointer: Pointer::default(),
		mods:    Modifiers::default(),
	});

	let mut now = 0.0;
	let mut drive_sense = |app: &mut Tern| -> Image {
		for _ in 0..3 {
			now += 500.0;
			app.ui.update(now);
			let clear = app.ui.canvas_color();
			app.ui.scene(&gpu, &mut renderer);
			let (scene, glyphs) = app.ui.last_frame();
			let _ = renderer.render_to_image(&gpu, scene, glyphs, 320, 200, 1.0, clear);
			while headless::settle(Phase::Render) {}
		}
		now += 300.0;
		app.ui.update(now);
		let clear = app.ui.canvas_color();
		app.ui.scene(&gpu, &mut renderer);
		let (scene, glyphs) = app.ui.last_frame();
		renderer.render_to_image(&gpu, scene, glyphs, 320, 200, 1.0, clear)
	};

	// 1) Translucent light glass window (windowed fragment over translucent
	//    clear): must not flip dark.
	let light_clear = app.ui.canvas_color();
	assert!(
		light_clear.a() < 1.0 && rel_luma(light_clear) > 0.7,
		"light glass clear: {light_clear:?}"
	);
	let frame = drive_sense(&mut app);
	assert!(
		!app.ui.matches(bar, ":-stencil-backdrop-dark"),
		"light glass window must not trigger :-stencil-backdrop-dark"
	);
	assert!(
		app.ui.matches(bar, ":-stencil-backdrop-light"),
		"light glass window should match :-stencil-backdrop-light"
	);
	let light_desktop = Rgba::new(light_clear.r(), light_clear.g(), light_clear.b(), 1.0);
	let pill_rect = app.ui.rect(opt_on).raw();
	let (fg, bg, c) = sample_rendered_pill(&frame, pill_rect, light_desktop, true);
	assert!(rel_luma(bg) > 0.65, "light glass rendered pill bg should stay light: {bg:?}");
	assert!(rel_luma(fg) < 0.25, "light glass rendered pill text should stay dark: {fg:?}");
	assert!(c >= 4.5, "light glass rendered contrast={c:.2} (fg={fg:?}, bg={bg:?})");

	// 2) Light theme over an actual black surface: flips dark, but active
	//    segment stays light-on-dark.
	app.ui
		.style(plate)
		.set(Property::Display, Keyword::Block)
		.set(Property::BackgroundColor, Rgba::BLACK);
	let frame = drive_sense(&mut app);
	assert!(
		app.ui.matches(bar, ":-stencil-backdrop-dark"),
		"black plate under light theme must flip :-stencil-backdrop-dark"
	);
	let seg_bg = app
		.ui
		.node(seg)
		.style()
		.computed
		.color(Property::BackgroundColor);
	assert!(
		seg_bg.0[0] > 0.8 && seg_bg.0[1] > 0.8 && seg_bg.0[2] > 0.8,
		"flipped dark bar --fill-2 should use white ink wash: {seg_bg:?}"
	);
	let pill_rect = app.ui.rect(opt_on).raw();
	let (fg, bg, c) = sample_rendered_pill(&frame, pill_rect, Rgba::BLACK, false);
	assert!(rel_luma(bg) < 0.25, "flipped dark rendered pill bg should stay dark: {bg:?}");
	assert!(rel_luma(fg) > 0.6, "flipped dark rendered pill text should stay light: {fg:?}");
	assert!(c >= 4.5, "flipped dark rendered contrast={c:.2} (fg={fg:?}, bg={bg:?})");

	// 3) Dark theme over a white surface: flips light, and active segment uses
	//    dark-on-light contrast.
	app.session.settings.theme = ThemePref::Dark;
	app.apply_theme(false);
	super::picker::sync_style(&mut app);
	app.ui
		.style(plate)
		.set(Property::BackgroundColor, Rgba::WHITE);
	let frame = drive_sense(&mut app);
	assert!(
		app.ui.matches(bar, ":-stencil-backdrop-light")
			&& !app.ui.matches(bar, ":-stencil-backdrop-dark"),
		"white plate under dark theme must flip :-stencil-backdrop-light"
	);
	let pill_rect = app.ui.rect(opt_on).raw();
	let (fg, bg, c) = sample_rendered_pill(&frame, pill_rect, Rgba::WHITE, true);
	assert!(rel_luma(bg) > 0.65, "flipped light rendered pill bg should stay light: {bg:?}");
	assert!(rel_luma(fg) < 0.25, "flipped light rendered pill text should stay dark: {fg:?}");
	assert!(c >= 4.5, "flipped light rendered contrast={c:.2} (fg={fg:?}, bg={bg:?})");

	// 4) Shadow-only backdrop-sensed surface (.mdl) keeps the theme's own
	//    --fill-2 ink wash instead of flipping to white when crossing dark.
	app.session.settings.theme = ThemePref::Light;
	app.apply_theme(false);
	super::picker::sync_style(&mut app);
	app.ui
		.style(plate)
		.set(Property::BackgroundColor, Rgba::BLACK);
	app.ui.style(mdl).set(Property::Display, Keyword::Flex);
	let _ = drive_sense(&mut app);
	assert!(
		app.ui.matches(mdl, ":-stencil-backdrop-dark"),
		".mdl over black plate should still match :-stencil-backdrop-dark for busy/dark shadow"
	);
	let mdl_ic_bg = app
		.ui
		.node(mdl_ic)
		.style()
		.computed
		.color(Property::BackgroundColor);
	assert!(
		mdl_ic_bg.a() > 0.0 && mdl_ic_bg.r() < 0.3 && mdl_ic_bg.g() < 0.3 && mdl_ic_bg.b() < 0.3,
		".mdl-ic must keep light theme dark-ink --fill-2 wash instead of flipping white: \
		 {mdl_ic_bg:?}"
	);
}
