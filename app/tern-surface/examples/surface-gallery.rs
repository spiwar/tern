//! Headless gallery of every TSP kind: one surface document, fed to a
//! `stencil-term` screen as real protocol bytes (open, stylesheet, blob,
//! frame), and rendered offscreen in the light and then the dark theme →
//! `target/surface-gallery-light.png` and `target/surface-gallery-dark.png`.
//! The pointer rests on the jobs pill, so its hover card shows too.
//!
//! `cargo run -p tern-surface --example surface-gallery`.

use std::{fmt::Write as _, path::Path};

use serde_json::{Value, json};
use sha2::Digest as _;
use stencil_encoding::{
	base64::{Engine as _, STANDARD},
	hex,
};
use stencil_kit::Theme;
use stencil_math::Size;
use stencil_term::{Config, Screen};
use stencil_ui::{Document, InputEvent, Modifiers, NodeId, Pointer, Tag, color::Rgba8, gfx};
use tern_surface::{
	Chat, ChatWidth, Env, Hosts, Intro, MessageTimes, Output, Place, Tags, View, view::TAB_WIDTH,
};

/// Page width in CSS px.
const WIDTH: u32 = 980;
/// Device pixels per CSS px.
const SCALE: f32 = 2.0;
/// Terminal font size and cell (Ioskeley Mono Term advances 0.6 em).
const FONT: f32 = 12.5;
/// The terminal cell (w, h) in px.
const CELL: Size = Size::new(7.5, 18.0);

/// The gallery app.
struct App {
	/// Its UI.
	ui: Document,
}

/// The page around the pane: a panel-colored pane with the three hosts.
const PAGE_CSS: &str = "
body{margin:0;background:var(--bg-2);display:flex;align-items:flex-start}
.gal{flex:1;min-width:0}
.gal{position:relative;margin:16px;padding:14px \
                        18px;border-radius:var(--r-panel);background:var(--bg-3);box-shadow:0 0 0 \
                        1px var(--l1)}
.gal-dock{margin-top:10px;padding-top:8px;box-shadow:inset 0 1px 0 var(--l1)}
.gal-layer{position:absolute;inset:0;pointer-events:none}
";

fn main() {
	let gpu = gfx::Gpu::new().expect("a GPU");
	let mut renderer = gfx::Renderer::new(&gpu);
	let out = stencil_checkout::crate_dir!().join("../../target");
	std::fs::create_dir_all(&out).expect("target directory");
	let mut screen = Screen::with_config(120, 40, Config { surfaces: true, ..Config::default() });
	screen.set_surface_clock(1_000);
	feed(&mut screen);
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	let mut app = App { ui: Document::new() };
	let ui = &mut app.ui;
	<stencil_effects::Effects as stencil_ui::Plugin>::install(ui);
	stencil_kit::install(ui, &[&stencil_theme_geist::GEIST, &stencil_theme_geist::PRODUCT]);
	stencil_kit::add_sheets(ui, stencil_markdown_view::SHEETS);
	<stencil_markdown_view::Markdown as stencil_ui::Plugin>::register();
	<stencil_markdown_view::Markdown as stencil_ui::Plugin>::install(ui);
	<stencil_ui_loaders::Files as stencil_ui::Plugin>::install(ui);
	stencil_termview::add_symbols(&mut ui.fonts);
	stencil_kit::add_sheets(ui, &[stencil_termview::SHEET]);
	stencil_kit::add_sheets(ui, tern_surface::SHEETS);
	let errors = ui.add_sheet("gallery.css", PAGE_CSS);
	debug_assert!(errors.is_empty(), "gallery.css: {errors:?}");
	#[expect(clippy::cast_precision_loss, reason = "small viewport sizes")]
	ui.set_viewport(WIDTH as f32, 2400.0, SCALE);
	// A full-content capture: every block laid out, wherever it falls.
	ui.set_lazy(false);
	let body = ui.body();
	let mut views = Vec::new();
	let mut panes = Vec::new();
	{
		let pane = ui.create(Tag::Div);
		ui.add_class(pane, "gal");
		ui.append(body, pane);
		let host = |ui: &mut Document, class: &str| {
			let el = ui.create(Tag::Div);
			ui.add_class(el, class);
			ui.append(pane, el);
			el
		};
		let hosts = Hosts {
			main:  host(ui, "gal-main"),
			dock:  host(ui, "gal-dock"),
			layer: host(ui, "gal-layer"),
		};
		views.push(View::mount(ui, hosts));
		panes.push(pane);
	}
	for (theme, now) in [(Theme::Light, 0.0), (Theme::Dark, 10_000.0)] {
		theme.apply(&mut app.ui);
		let surface = screen
			.surfaces()
			.live()
			.expect("the gallery surface is live");
		let mut height = 0.0_f32;
		for view in &mut views {
			let env = Env {
				surfaces: screen.surfaces(),
				dark: theme == Theme::Dark,
				reduce_motion: false,
				font: FONT,
				ui_font: FONT,
				cell: CELL,
				advance: CELL.w,
				now,
				visible: true,
				sized_headings: false,
				theme_markdown: false,
				split_diffs: false,
				plain_ask: false,
				tab_width: TAB_WIDTH,
				fold_work: false,
				fold_finished: false,
				expand_thoughts: false,
				thought_lines: 1,
				wrap_code: false,
				chat: Chat::Reader,
				focused: true,
				fold_unfocused: true,
				window_focused: true,
				phone: false,
				compact: false,
				caption: Default::default(),
				place: Place::default(),
				dir: "",
				tags: Tags::default(),
				chat_width: ChatWidth::Standard,
				times: MessageTimes::default(),
				intro: Intro::default(),
				settings_window: false,
				native_editing: true,
				markdown_composer: false,
				plain_links: false,
				run_code: false,
				native_output: true,
				images: None,
				images_version: 0,
				attach: false,
				draft_editor: false,
				web: None,
			};
			// Drawn, laid out, then fit to that layout.
			view.sync(&mut app.ui, surface, &env);
			app.ui.update(now);
			view.fit(&mut app.ui, surface, &env);
			// The pointer rests on the jobs pill until its hover card opens
			// ([`tern_surface::hovercard::DELAY_MS`]).
			if let Some(pill) = element(&app.ui, "jobs", panes[0]) {
				let r = app.ui.rect_now(pill).raw();
				app.ui.handle_input(InputEvent::PointerMove {
					x:       r.x + r.w / 2.0,
					y:       r.y + r.h / 2.0,
					pointer: Pointer::default(),
					mods:    Modifiers::default(),
				});
				view.tick(&mut app.ui, now);
				view.tick(&mut app.ui, now + tern_surface::hovercard::DELAY_MS);
				view.sync(&mut app.ui, surface, &env);
				app.ui.update(now);
				view.fit(&mut app.ui, surface, &env);
			}
			if view.pending_images() {
				settle_images(&mut app, view, &gpu, &mut renderer);
				// Natural image dimensions can change ancestors' preview fits
				// and the page height; measure only after the real pixels land.
				view.sync(&mut app.ui, surface, &env);
				view.fit(&mut app.ui, surface, &env);
			}
			// Every node and the program's stylesheet drew without complaint;
			// a `media` slot gets a stand-in for the host's viewer.
			let mut errors = Vec::new();
			for out in view.take() {
				match out {
					Output::Event(ev) if ev["ev"] == "error" => errors.push(ev),
					Output::Media { el, path, rev, .. } => stand_in(&mut app.ui, el, &path, rev),
					_ => {},
				}
			}
			assert!(errors.is_empty(), "{errors:?}");
			view.tick(&mut app.ui, now + 1_500.0);
			height = height.max(view.height(&mut app.ui));
		}
		app.ui.update(now);
		let tallest = panes
			.iter()
			.map(|&p| app.ui.rect(p).raw())
			.max_by(|a, b| (a.y + a.h).total_cmp(&(b.y + b.h)));
		let page = tallest.expect("two panes");
		#[expect(
			clippy::cast_possible_truncation,
			clippy::cast_sign_loss,
			reason = "page height in px"
		)]
		let h = (page.y + page.h + 16.0).ceil() as u32;
		#[expect(clippy::cast_precision_loss, reason = "small viewport sizes")]
		app.ui.set_viewport(WIDTH as f32, h as f32, SCALE);
		let path = out.join(format!("surface-gallery-{}.png", theme.name()));
		shoot(&mut app, &gpu, &mut renderer, (WIDTH, h), now, &path);
		println!("{} (main {height:.0}px): {}", theme.name(), path.display());
	}
}

/// The element drawn for node `id` inside `pane`.
fn element(ui: &Document, id: &str, pane: NodeId) -> Option<NodeId> {
	ui.nodes.iter().find_map(|(el, node)| {
		let named = node
			.attr("data-id".into())
			.and_then(|v| v.text())
			.is_some_and(|v| v == id);
		(named && ui.ancestors(el).any(|a| a == pane)).then_some(el)
	})
}

/// Fills `media` slot `el` as a host's viewer would, with a caption naming
/// what it shows (`path`, `@ rev`).
fn stand_in(ui: &mut Document, el: stencil_ui::NodeId, path: &str, rev: Option<String>) {
	for child in ui.children(el).to_vec() {
		if ui.node(child).pseudo.is_none() {
			ui.remove(child);
		}
	}
	let label = ui.create(Tag::Div);
	let caption = match rev {
		Some(rev) => format!("{path} @ {rev}"),
		None => path.to_owned(),
	};
	ui.set_text(label, &caption);
	ui.set_style(label, "margin:auto;color:var(--t3)");
	ui.append(el, label);
}

/// Drives actual image completion callbacks (an SVG plate's measuring picture
/// drawn on `gpu`) before a headless capture.
fn settle_images(app: &mut App, view: &View, gpu: &gfx::Gpu, renderer: &mut gfx::Renderer) {
	while view.pending_images() {
		let now = app.ui.now + 16.0;
		app.ui.update(now);
		app.ui.render_pictures(gpu, renderer);
		app.ui.run_callbacks();
		std::thread::sleep(std::time::Duration::from_millis(1));
	}
}

/// Lets transitions finish, settles highlighting, writes the frame.
fn shoot(
	app: &mut App,
	gpu: &gfx::Gpu,
	renderer: &mut gfx::Renderer,
	size: (u32, u32),
	now: f64,
	path: &Path,
) {
	if stencil_highlight::settle() {
		app.ui.update(now);
		app.ui.run_callbacks();
	}
	let ui = &mut app.ui;
	ui.update(now + 1_500.0);
	ui.scene(gpu, renderer);
	let canvas = ui.canvas_color();
	#[expect(
		clippy::cast_possible_truncation,
		clippy::cast_sign_loss,
		clippy::cast_precision_loss,
		reason = "scale 2"
	)]
	let px = |css: u32| (css as f32 * SCALE) as u32;
	let scene = ui.scene(gpu, renderer).clone();
	let image =
		renderer.render_to_image(gpu, &scene, &mut ui.fonts, px(size.0), px(size.1), SCALE, canvas);
	stencil_image::write_png(path, image.width, image.height, &image.pixels).expect("write png");
}

/// One TSP message as APC bytes.
fn apc(verb: &str, params: &str, body: &str) -> Vec<u8> {
	format!("\x1b_tsp;{verb};{params}{body}\x1b\\").into_bytes()
}

/// Opens the surface, uploads the image blob and sends the document.
fn feed(screen: &mut Screen) {
	screen.feed(&apc(
		"o",
		"",
		&json!({"id": "s1", "mode": "inline", "role": "omp.session"}).to_string(),
	));
	screen.feed(&apc("s", "", &json!({"sf": "s1", "name": "ask", "css": ASK_CSS}).to_string()));
	let png = picture();
	let id = hex::encode(&sha2::Sha256::digest(&png));
	let b64 = STANDARD.encode(&png);
	screen.feed(&apc("b", "mime=image/png;", &b64));
	let nodes = [transcript(&id), dock(), layer()];
	let frame = json!({"sf": "s1", "s": 1, "ops": [
		["add", "main", "s1", null, nodes[0]],
		["add", "dock", "s1", null, nodes[1]],
		["add", "layer", "s1", null, nodes[2]],
		["focus", "ed"],
	]});
	screen.feed(&apc("f", "", &frame.to_string()));
	// Every node landed (a rejected op would leave its subtree out).
	let doc = screen
		.surfaces()
		.live()
		.expect("the gallery surface is live")
		.doc();
	let mut ids = Vec::new();
	for node in &nodes {
		collect_ids(node, &mut ids);
	}
	let missing: Vec<&String> = ids.iter().filter(|id| doc.get(id).is_none()).collect();
	assert!(missing.is_empty(), "rejected nodes: {missing:?}");
}

/// Every node id in wire subtree `node`.
fn collect_ids(node: &Value, out: &mut Vec<String>) {
	if let Some(id) = node["id"].as_str() {
		out.push(id.to_owned());
	}
	for child in node["c"].as_array().into_iter().flatten() {
		collect_ids(child, out);
	}
}

/// A 96×64 gradient PNG for the `image` kind.
fn picture() -> Vec<u8> {
	let (w, h) = (96_u32, 64_u32);
	let pixels: Vec<Rgba8> = (0..h)
		.flat_map(|y| {
			(0..w).map(move |x| {
				#[expect(clippy::cast_possible_truncation, reason = "values below 256")]
				Rgba8::new((68 + x * 120 / w) as u8, (108 + y * 100 / h) as u8, 255, 255)
			})
		})
		.collect();
	let mut out = Vec::new();
	stencil_image::encode_png(w, h, &pixels, &mut out).expect("encode png");
	out
}

/// A node.
fn n(id: &str, k: &str, p: &Value, c: &[Value]) -> Value {
	json!({"id": id, "k": k, "p": p, "c": c})
}

/// A span.
fn s(t: &str, style: &str) -> Value {
	json!({"t": t, "s": style})
}

/// Buttons in every variant, size and state, a stats well and a panel card
/// whose head carries an icon, meta and segmented tabs with a button at its
/// end.
fn controls() -> Value {
	let b = |id: &str, p: Value| n(id, "button", &p, &[]);
	let variants = ["default", "primary", "quiet", "danger"];
	let row = |id: &str, size: &str| {
		let mut kids: Vec<Value> = variants
			.iter()
			.map(|v| b(&format!("{id}-{v}"), json!({"text": v, "variant": v, "size": size})))
			.collect();
		kids.extend([
			b(
				&format!("{id}-ic"),
				json!({"text": "Refresh", "icon": "refresh", "keys": ["r"], "size": size}),
			),
			b(
				&format!("{id}-only"),
				json!({"icon": "x", "title": "Close", "variant": "quiet", "size": size}),
			),
			b(&format!("{id}-on"), json!({"text": "Pinned", "icon": "pin", "on": true, "size": size})),
			b(
				&format!("{id}-off"),
				json!({"text": "Deploy", "disabled": "Nothing to deploy", "size": size}),
			),
			b(
				&format!("{id}-busy"),
				json!({"text": "Saving", "icon": "check", "busy": true, "size": size}),
			),
		]);
		n(id, "row", &json!({"gap": "sm", "wrap": true, "align": "center"}), &kids)
	};
	n("controls", "col", &json!({"gap": "md"}), &[
		row("btn-md", "md"),
		row("btn-sm", "sm"),
		n(
			"stats",
			"stats",
			&json!({"items": [
				{"label": "Requests", "value": "12,480", "sub": "last hour"},
				{"label": "Errors", "value": "37", "sub": [s("+12", "error"), s(" vs yesterday", "")], "tone": "error"},
				{"label": "p95 latency", "value": "184 ms", "tone": "warning"},
				{"label": "Uptime", "value": "99.98%", "sub": "30 days", "tone": "success"},
			]}),
			&[],
		),
		n(
			"panel",
			"card",
			&json!({"head": [s("Deployments", "strong")], "icon": "server", "meta": "3 running · 1 waiting", "end": "panel-end", "collapsible": true}),
			&[
				n("panel-end", "row", &json!({"gap": "sm", "align": "center"}), &[
					n(
						"panel-tabs",
						"tabs",
						&json!({"variant": "segmented", "items": [{"id": "live", "label": "Live"}, {"id": "all", "label": "All"}], "active": "live"}),
						&[],
					),
					b(
						"panel-refresh",
						json!({"text": "Refresh", "keys": ["r"], "actions": {"click": "refresh"}}),
					),
				]),
				n(
					"panel-kv",
					"kv",
					&json!({"items": [{"k": "region", "v": "eu-west-1"}, {"k": "build", "v": [s("a1b2c3d", "code")]}]}),
					&[],
				),
			],
		),
		n(
			"plain",
			"card",
			&json!({"head": "No icon: the body lines up with the head text", "meta": "meta"}),
			&[n("plain-t", "text", &json!({"text": "Body text starts under the head text."}), &[])],
		),
	])
}

/// The program stylesheet of the `el` form ([`ask`]), confined to the surface.
const ASK_CSS: &str = "
.ask { display: flex; flex-direction: column; gap: 8px; padding: 12px 14px; border-radius: 10px;
	background: var(--sf-shade); box-shadow: inset 0 0 0 1px var(--l2); font-family: var(--sans) }
.ask .q { margin: 0; font-weight: 600; color: var(--t1) }
.ask .opts { display: flex; gap: 16px }
.ask .opt { color: var(--t2) }
.ask .go { align-self: flex-start; padding: 4px 12px; border-radius: 7px; color: #fff;
	background: var(--accent-fill) }
";

/// An `el` form: a radio group in labels, a checkbox and a submit button,
/// styled by [`ASK_CSS`].
fn ask() -> Value {
	let el = |id: &str, p: &Value, c: &[Value]| n(id, "el", p, c);
	let radio = |id: &str, value: &str, label: &str, checked: bool| {
		el(&format!("{id}.l"), &json!({"tag": "label", "class": "opt"}), &[
			el(
				id,
				&json!({"tag": "input", "type": "radio", "name": "size", "value": value, "checked": checked}),
				&[],
			),
			el(&format!("{id}.t"), &json!({"tag": "span", "text": label}), &[]),
		])
	};
	el("ask", &json!({"tag": "form", "class": "ask"}), &[
		el("ask.q", &json!({"tag": "p", "class": "q", "text": "Pick a size"}), &[]),
		el("ask.opts", &json!({"tag": "div", "class": "opts"}), &[
			radio("ask.s", "s", "Small", false),
			radio("ask.m", "m", "Medium", true),
			radio("ask.l", "l", "Large", false),
		]),
		el("ask.n", &json!({"tag": "label", "class": "opt"}), &[
			el(
				"ask.nc",
				&json!({"tag": "input", "type": "checkbox", "name": "notify", "checked": true}),
				&[],
			),
			el("ask.nt", &json!({"tag": "span", "text": "Notify me"}), &[]),
		]),
		el(
			"ask.go",
			&json!({"tag": "button", "class": "go", "text": "Continue", "actions": {"click": "submit"}}),
			&[],
		),
	])
}

/// `main`: the transcript, one block per family of kinds.
fn transcript(blob: &str) -> Value {
	let bash = "\x1b[1m$ cango test -p stencil-surface\x1b[0m\r\n   Compiling stencil-surface \
	            v0.1.0\r\n\x1b[32m    Finished\x1b[0m `test` profile in 4.21s\r\n     Running \
	            unittests src/lib.rs\r\n\r\nrunning 24 tests\r\ntest \
	            text::tests::middle_drops_whole_directories ... \x1b[32mok\x1b[0m\r\ntest \
	            clock::tests::countdown ... \x1b[32mok\x1b[0m\r\n\r\ntest result: \
	            \x1b[32mok\x1b[0m. 24 passed; 0 failed\r\n";
	let long = (1..=14).fold(String::new(), |mut out, i| {
		let _ = write!(out, "\x1b[36m{i:>3}\x1b[0m  building step {i} of 14\r\n");
		out
	});
	let diff = "--- a/crates/term/src/cell.rs\n+++ b/crates/term/src/cell.rs\n@@ -412,7 +412,9 @@ \
	            pub struct Line {\n \tpub cells: Vec<Cell>,\n \tpub wrapped: bool,\n-\tpub prompt: \
	            Prompt,\n+\tpub prompt: Prompt,\n+\t/// The surface anchored on this row.\n+\tpub \
	            surface: Option<SurfaceId>,\n }\n \n impl Line {\n";
	let code = "pub fn truncate(spans: &[Span], max: usize, mode: Truncate) -> Vec<Span> {\n\tlet \
	            total = width(spans);\n\tif total <= max {\n\t\treturn \
	            spans.to_vec();\n\t}\n\tcut(spans, max, mode)\n}";
	n("main", "col", &json!({}), &[
		n("welcome", "card", &json!({"role": "omp.welcome"}), &[
			n("wl", "row", &json!({"align": "center", "gap": "md", "role": "omp.welcome.lockup"}), &[
				n(
					"wlogo",
					"image",
					&json!({"builtin": "omp", "alt": "omp", "w": 128, "role": "omp.welcome.logo"}),
					&[],
				),
				n("wmark", "col", &json!({"role": "omp.welcome.mark"}), &[
					n(
						"wword",
						"text",
						&json!({"wrap": "none", "role": "omp.welcome.wordmark", "spans": [s("omp", "strong")]}),
						&[],
					),
					n(
						"wver",
						"text",
						&json!({"wrap": "none", "role": "omp.welcome.version", "spans": [s("v14.2.0", "dim mono")]}),
						&[],
					),
				]),
			]),
			n("wtip", "row", &json!({"gap": "sm", "align": "start", "role": "omp.welcome.tip"}), &[
				n("wtipi", "icon", &json!({"name": "lightbulb", "role": "omp.welcome.tip-icon"}), &[]),
				n(
					"wtipt",
					"text",
					&json!({"wrap": "word", "role": "omp.welcome.tip-text", "spans": [s("Every block below is a TSP node Tern lays out, draws and animates. ", ""), s("docs/src/protocol/index.md", "path")]}),
					&[],
				),
			]),
		]),
		n("u1", "card", &json!({"role": "omp.user", "tone": "user", "key": "u1"}), &[n(
			"u1md",
			"md",
			&json!({"text": "Render **every kind** in both themes and show me the gallery."}),
			&[],
		)]),
		n("a1", "col", &json!({"role": "omp.assistant", "gap": "sm"}), &[
			n(
				"a1md",
				"md",
				&json!({"stream": true, "text": "## Plan\n\nThe view diffs the document by **subtree stamps**:\n\n1. walk only changed subtrees\n2. patch nodes whose `version` moved\n3. fit truncation and clamps after layout\n\nInline math like $e^{i\\pi}+1=0$ typesets natively, and streaming re-parses only the open tail"}),
				&[],
			),
			n(
				"a1math",
				"math",
				&json!({"display": true, "text": "\\sum_{k=1}^{n} k = \\frac{n(n+1)}{2}"}),
				&[],
			),
		]),
		n(
			"th",
			"section",
			&json!({"role": "omp.thinking", "collapsible": true, "head": [s("Thinking", "thinkingText")]}),
			&[
				n("thr", "row", &json!({"gap": "sm"}), &[
					n(
						"thsp",
						"spinner",
						&json!({"style": "starburst", "label": [s("reasoning about layout", "muted")]}),
						&[],
					),
					n("thrate", "rate", &json!({"value": 42.5, "unit": "tok/s"}), &[]),
				]),
				n(
					"tht",
					"text",
					&json!({"text": "The card clamps its body to the preview and fades the last lines; a click shows everything."}),
					&[],
				),
			],
		),
		n(
			"t1",
			"card",
			&json!({"role": "omp.tool.bash", "status": "running", "tone": "pending", "head": "t1h", "key": "t1"}),
			&[
				n("t1h", "row", &json!({"gap": "sm", "align": "baseline"}), &[
					n(
						"t1ht",
						"text",
						&json!({"spans": [s("Bash", "toolTitle"), s("  cango test -p stencil-surface", "mono muted")], "lines": 1, "grow": 1}),
						&[],
					),
					n("t1e", "elapsed", &json!({"age": 4_210}), &[]),
				]),
				n(
					"t1o",
					"ansi",
					&json!({"text": bash, "follow": true, "role": "omp.tool.bash.output"}),
					&[],
				),
			],
		),
		n(
			"t2",
			"card",
			&json!({"role": "omp.tool.bash", "status": "done", "tone": "success", "head": [s("Build", "toolTitle"), s("  14 steps", "muted")], "collapsible": true, "collapsed": true, "preview": {"lines": 4}, "key": "t2"}),
			&[n("t2o", "ansi", &json!({"text": long}), &[])],
		),
		n(
			"t3",
			"card",
			&json!({"role": "omp.tool.edit", "status": "done", "tone": "success", "inset": true, "head": [s("Edit ", "toolTitle"), s("crates/term/src/cell.rs", "path"), s("  +2 −1", "mono muted")]}),
			&[n("t3d", "diff", &json!({"text": diff, "path": "crates/term/src/cell.rs"}), &[])],
		),
		n(
			"t4",
			"card",
			&json!({"role": "omp.tool.read", "status": "done", "tone": "success", "inset": true, "head": [s("Read ", "toolTitle"), s("crates/surface/src/text.rs", "path"), s(":181", "muted")]}),
			&[n(
				"t4c",
				"code",
				&json!({"text": code, "lang": "rust", "start": 181, "numbers": true, "marks": [{"line": 183, "tone": "warning"}, {"line": 186, "tone": "error"}]}),
				&[],
			)],
		),
		n(
			"t5",
			"card",
			&json!({"role": "omp.tool.task", "status": "error", "tone": "error", "head": [s("Task ", "toolTitle"), s("inspect data kinds", "muted")]}),
			&[
				n(
					"t5kv",
					"kv",
					&json!({"items": [{"k": "model", "v": [s("claude-opus", "accent")]}, {"k": "tokens", "v": [s("18,204", "num")]}, {"k": "cost", "v": "$0.42"}]}),
					&[],
				),
				n(
					"t5tb",
					"table",
					&json!({
					"cols": [{"id": "name", "head": "Crate", "priority": 3, "grow": 1}, {"id": "loc", "head": "Lines", "align": "end", "priority": 2}, {"id": "desc", "head": "What", "priority": 1, "grow": 2}],
					"rows": [
						{"id": "r1", "cells": {"name": [s("stencil-term", "path")], "loc": "18 204", "desc": "the terminal core"}},
						{"id": "r2", "cells": {"name": [s("stencil-surface", "path")], "loc": "6 480", "desc": "TSP documents as DOM"}},
						{"id": "r3", "cells": {"name": [s("stencil-termview", "path")], "loc": "2 510", "desc": "grids on stencil-ui"}},
					]}),
					&[],
				),
				n(
					"t5tr",
					"tree",
					&json!({"nodes": [
						{"id": "src", "label": "src", "icon": "folder", "open": true, "children": [
							{"id": "kinds", "label": "kinds", "icon": "folder", "open": false, "children": [{"id": "k1", "label": "layout.rs", "icon": "file"}]},
							{"id": "view", "label": [s("view.rs", "path")], "icon": "file"},
						]},
						{"id": "styles", "label": "styles", "icon": "folder"},
					]}),
					&[],
				),
			],
		),
		n("chips", "row", &json!({"gap": "sm", "wrap": true}), &[
			n("b1", "badge", &json!({"text": "neutral"}), &[]),
			n("b2", "badge", &json!({"text": "accent", "tone": "accent"}), &[]),
			n("b3", "badge", &json!({"text": "success", "tone": "success"}), &[]),
			n("b4", "badge", &json!({"text": "warning", "tone": "warning"}), &[]),
			n("b5", "badge", &json!({"text": "error", "tone": "error"}), &[]),
			n("b6", "badge", &json!({"text": "pending", "tone": "pending"}), &[]),
			n("k1", "kbd", &json!({"keys": ["ctrl", "o"]}), &[]),
			n("k2", "kbd", &json!({"keys": ["cmd", "shift", "p"]}), &[]),
			n("i1", "icon", &json!({"name": "terminal", "aria": "Terminal"}), &[]),
			n("i2", "icon", &json!({"name": "status.success", "tone": "success"}), &[]),
			n("i3", "icon", &json!({"name": "branch"}), &[]),
		]),
		n("motion", "row", &json!({"gap": "lg", "wrap": true}), &[
			n("sp1", "spinner", &json!({"style": "dots", "label": "dots"}), &[]),
			n(
				"sp2",
				"spinner",
				&json!({"style": "braille", "label": "braille", "tone": "success"}),
				&[],
			),
			n("sp3", "spinner", &json!({"style": "orbit", "label": "orbit"}), &[]),
			n("sh1", "shimmer", &json!({"text": "Working on it…"}), &[]),
			n("el1", "elapsed", &json!({"age": 245_000, "format": "short"}), &[]),
			n("el2", "elapsed", &json!({"age": 1_840, "stopped": 1_840}), &[]),
			n("el3", "elapsed", &json!({"age": -90_000, "format": "clock"}), &[]),
			n("rt1", "rate", &json!({"value": 1234, "unit": "tok"}), &[]),
		]),
		n("bars", "col", &json!({"gap": "xs"}), &[
			n("pg1", "progress", &json!({"value": 0.62, "label": "62% · indexing"}), &[]),
			n("pg2", "progress", &json!({"value": null, "label": "waiting", "tone": "info"}), &[]),
		]),
		charts(),
		controls(),
		n("pick", "card", &json!({"head": [s("Model", "strong")]}), &[
			n(
				"tabs",
				"tabs",
				&json!({"items": [{"id": "all", "label": "All"}, {"id": "fav", "label": "Favorites"}, {"id": "recent", "label": "Recent"}], "active": "all"}),
				&[],
			),
			n("ls", "list", &json!({"selected": "m2", "filter": "op"}), &[
				n(
					"m1",
					"item",
					&json!({"label": "claude-opus-4", "detail": "anthropic", "icon": "sparkle", "hint": ["cmd", "1"]}),
					&[],
				),
				n(
					"m2",
					"item",
					&json!({"label": "gpt-5-omp", "detail": "openai", "icon": "sparkle", "value": [s("128k", "muted")]}),
					&[],
				),
				n(
					"m3",
					"item",
					&json!({"label": "local-llama", "detail": "offline", "disabled": true}),
					&[],
				),
			]),
		]),
		ask(),
		n("misc", "col", &json!({"gap": "sm"}), &[
			n("rl", "rule", &json!({"label": "Earlier"}), &[]),
			n(
				"tx1",
				"text",
				&json!({"spans": [s("Edited ", "muted"), s("crates/termview/src/segments/anchor/layout.rs", "path")], "wrap": "none", "truncate": "middle", "max": {"w": "40ch"}}),
				&[],
			),
			n(
				"tx2",
				"text",
				&json!({"text": "A long paragraph clamped to two lines: the terminal owns wrapping, so the program never measures text, never learns the width in cells and never repaints on resize.", "lines": 2, "max": {"w": "60ch"}}),
				&[],
			),
			n("sp", "spacer", &json!({"size": "sm"}), &[]),
			n("img", "image", &json!({"blob": blob, "alt": "A gradient", "w": 96, "h": 64}), &[]),
			n(
				"file",
				"media",
				&json!({"path": "crates/surface/images/omp.svg", "rev": "HEAD", "max": {"h": "6lines"}}),
				&[],
			),
			n(
				"rows",
				"rows",
				&json!({"cols": 40, "lines": ["\x1b[7m legacy \x1b[0m pre-rendered row", "\x1b[33m⚠\x1b[0m fallback content"]}),
				&[],
			),
		]),
	])
}

/// Charts with reference lines and toned columns, and a jobs pill whose
/// hover card shows the running jobs as tiles (`hovercard`).
fn charts() -> Value {
	let reqs = [612, 655, 701, 688, 742, 790, 774, 821, 866, 843, 902, 931, 958, 944, 989, 1012];
	let series: Vec<Value> = reqs
		.iter()
		.enumerate()
		.map(|(i, v)| json!({"value": v, "title": format!("#{} {v} req/s", i + 1)}))
		.collect();
	let latency = [44, 41, 43, 39, 47, 52, 41, 38, 40, 36, 35, 37];
	let latency: Vec<Value> = latency
		.iter()
		.map(|&v| {
			if v > 45 {
				json!({"value": v, "tone": "error"})
			} else {
				json!({"value": v})
			}
		})
		.collect();
	let tile = |title: &str, id: &str, figure: Vec<Value>, visual: Value, stage: &str| {
		json!({"k": "col", "p": {"role": "omp.job.tile", "tone": "accent", "gap": "xs"}, "c": [
			{"k": "row", "p": {"role": "omp.job.tile.head", "gap": "xs", "align": "baseline"}, "c": [
				{"k": "text", "p": {"role": "omp.job.tile.dot", "spans": [s("●", "accent")], "wrap": "none"}},
				{"k": "text", "p": {"role": "omp.job.tile.title", "spans": [s(title, "")],
					"wrap": "none", "truncate": "end", "grow": 1}},
				{"k": "text", "p": {"role": "omp.job.tile.id", "spans": [s(id, "dim")], "wrap": "none"}},
			]},
			{"k": "text", "p": {"role": "omp.job.tile.figure", "spans": figure, "wrap": "none"}},
			visual,
			{"k": "text", "p": {"role": "omp.job.tile.stage", "spans": [s(stage, "dim")],
				"wrap": "none", "truncate": "end"}},
		]})
	};
	let card = json!({"k": "col", "p": {"role": "omp.jobs.hovercard"}, "c": [
		{"k": "row", "p": {"role": "omp.job.tiles", "gap": "none", "wrap": true}, "c": [
			tile(
				"verb-bench · 4 pools",
				"bg_2",
				vec![s("1.01k", ""), s(" req/s", "dim"), s(" ▲ 65%", "success")],
				json!({"k": "chart", "p": {"role": "omp.job.tile.chart", "kind": "bars", "size": "sm",
					"series": series,
					"marks": [{"value": 1200, "tone": "success", "title": "target 1.2k req/s"}]}}),
				"warming 3 of 4 pools",
			),
			tile(
				"evals · 4 models",
				"bg_3",
				vec![s("passed ", "dim"), s("137", ""), s(" / 200", "dim")],
				json!({"k": "meter", "p": {"role": "omp.job.tile.meter", "value": 0.68, "size": "sm"}}),
				"case 38/50: tool-call repair",
			),
		]},
	]});
	n("charts", "col", &json!({"gap": "md"}), &[
		n(
			"ch1",
			"chart",
			&json!({"kind": "bars", "series": series, "marks": [
				{"value": 1200, "tone": "success", "title": "target 1.2k req/s"},
				{"value": 700, "title": "baseline 700 req/s"},
			], "summary": "req/s against the 1.2k target"}),
			&[],
		),
		n("ch.row", "row", &json!({"gap": "lg", "align": "center"}), &[
			n(
				"ch2",
				"chart",
				&json!({"kind": "spark", "min": 30, "max": 55, "series": latency,
					"marks": [{"value": 45, "tone": "warning", "title": "p50 budget 45 ms"}],
					"summary": "p50 ms, 30–55", "grow": 1}),
				&[],
			),
			n(
				"jobs",
				"row",
				&json!({"role": "omp.hud.seg", "gap": "xs", "align": "center",
					"title": "2 jobs running", "hovercard": card}),
				&[
					n("jobs.ic", "icon", &json!({"name": "job", "tone": "accent"}), &[]),
					n("jobs.n", "text", &json!({"spans": [s("2", "num")], "wrap": "none"}), &[]),
					n(
						"jobs.g",
						"text",
						&json!({"spans": [s("1.01k req/s", "num strong")], "wrap": "none"}),
						&[],
					),
				],
			),
		]),
	])
}

/// `dock`: working row, editor, status line.
fn dock() -> Value {
	n("dock", "col", &json!({"gap": "xs"}), &[
		n("work", "row", &json!({"gap": "sm", "role": "omp.working"}), &[
			n("wsp", "spinner", &json!({"style": "braille"}), &[]),
			n(
				"wsh",
				"shimmer",
				&json!({"spans": [s("Rendering the gallery", "")], "mode": "classic"}),
				&[],
			),
			n("wel", "elapsed", &json!({"age": 12_300}), &[]),
		]),
		n(
			"ed",
			"editor",
			&json!({
				"text": "Explain @crates/surface/src/view.rs and /review it",
				"cursor": 50, "anchor": null,
				"decor": [{"from": 8, "to": 35, "s": "accent"}, {"from": 40, "to": 47, "s": "info"}],
				"ghost": " for virtualization",
				"prompt": [s("❯ ", "accent")],
				"mode": "INSERT",
			}),
			&[],
		),
		n("st", "status", &json!({"role": "omp.status"}), &[
			n(
				"sg1",
				"seg",
				&json!({"spans": [s("claude-opus", "statusLineModel")], "icon": "sparkle", "priority": 9}),
				&[],
			),
			n(
				"sg2",
				"seg",
				&json!({"spans": [s("~/work/stencil", "statusLinePath")], "icon": "folder", "priority": 5}),
				&[],
			),
			n(
				"sg3",
				"seg",
				&json!({"spans": [s("main", "statusLineGitClean")], "icon": "branch", "priority": 4}),
				&[],
			),
			n(
				"sg4",
				"seg",
				&json!({"spans": [s("42%", "statusLineContext")], "side": "right", "priority": 7}),
				&[],
			),
			n(
				"sg5",
				"seg",
				&json!({"spans": [s("$0.42", "statusLineCost")], "side": "right", "priority": 3}),
				&[],
			),
		]),
	])
}

/// `layer`: an autocomplete overlay at the editor caret and a toast.
fn layer() -> Value {
	n("layer", "col", &json!({}), &[
		n("ac", "overlay", &json!({"anchor": {"caret": "ed"}, "size": "sm", "head": "Commands"}), &[
			n("acl", "list", &json!({"selected": "c1", "filter": "rev"}), &[
				n("c1", "item", &json!({"label": "/review", "detail": "review the working tree"}), &[]),
				n("c2", "item", &json!({"label": "/revert", "detail": "undo the last edit"}), &[]),
			]),
		]),
		n("tst", "toast", &json!({"text": "Copied path", "sub": "crates/surface/src/view.rs"}), &[]),
	])
}
