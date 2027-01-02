//! Renders a Tern Surface Protocol view written as HTML and CSS (or a raw
//! `.tsp` transcript) to PNG exactly as Tern draws it: the input becomes real
//! protocol bytes fed to a `stencil-term` screen, a [`View`] draws the surface
//! with Tern's sheets, and the frame is rendered offscreen in the light and
//! dark themes. It makes the SDK book's figures (`just tern-sdk-figures`) and
//! answers "what does this node, prop or stylesheet look like" in seconds.
//!
//! ```text
//! cargo run -p tern-surface --example surface-render -- [options] FILE...
//! ```
//!
//! See [`USAGE`] for the options and the input language.

use std::{
	fmt::Write as _,
	path::{Path, PathBuf},
	process::ExitCode,
};

use serde_json::{Map, Value, json};
use stencil_kit::Theme;
use stencil_math::Size;
use stencil_term::{Config, Screen};
use stencil_ui::{Document, NodeId, NodeKind, Plugin, Tag, gfx};
use tern_surface::{
	Chat, ChatWidth, Env, Hosts, Intro, MessageTimes, Output, Place, Tags, View, view::TAB_WIDTH,
};

/// `--help`: the options and the input language.
const USAGE: &str = r#"surface-render [options] FILE...

Renders each FILE (.html, or a .tsp transcript) as Tern draws it, to
OUT/<stem>.light.png and OUT/<stem>.dark.png (2x device pixels).

Options:
  --out DIR     where PNGs go (default target/surface-render)
  --theme T     light, dark or both (default both)
  --width PX    page width in CSS px (default 560, else <meta name="width">)
  --chat STYLE  reader, spine or console: the chat style an inline or screen
                surface reads in (default reader)
  --split-diffs Tern's Edits setting on Split (default Inline)
  --fold-work   Tern's Fold work setting on (default off)
  --fold-finished
                Tern's Fold finished work setting on (with --fold-work)
  --dom         print the regions' DOM (Tern's elements, classes, attributes)
  --replies     print every message Tern answers (errors always go to stderr)

Errors Tern reports (rejected ops, unknown tags, CSS parse errors) print to
stderr and make the exit status 1.

HTML input:
  <meta name="width" content="420">     page width; also "mode" (flow by
                                        default), "role" and "font" (sans or
                                        mono) of the surface
  <style>.ask { gap: 8px }</style>      a program sheet (`s`), confined to the
                                        surface; name="x" names it
  <style global>…</style>               a window-wide sheet, as a plugin's
                                        manifest styles install
  <form class="ask">…</form>            a plain tag is an `el` node
  <sf-card title="Deploy">…</sf-card>   sf-<kind> is a node of that kind
  <sf-dock>…</sf-dock>                  the dock region's nodes (also sf-main,
                                        sf-layer); its attributes are the
                                        region root's props. Top-level nodes go
                                        to main.
  <script type="text/tsp">…</script>    one message per line, fed after the
                                        first frame: patches, sheets, blobs
                                        (f;{…} bare, or tsp;f;… as in a .tsp)

  Attributes are string props. :name='<json>' is a JSON prop
  (:value="0.4", :spans='[{"t":"ok","s":"success"}]'); a bare attribute is
  true. id="x" is the node id (default n1, n2, ...); autofocus focuses the
  node. On an el, data-*, aria-*, colspan and rowspan go to `attrs` (merged
  with :attrs). Text before an el's first child element is its `text`; later
  text becomes span children. A kind's text content is its `text` prop.
  Whitespace follows JSX: each line is trimmed and blank lines vanish, so put
  a space between inline elements on one line; <pre> keeps it all.
  sf-code, sf-md, sf-diff, sf-math and sf-ansi hold raw text (no tags, no
  entities), dedented; in sf-ansi, \e is ESC.

.tsp input:
  Every line holding tsp;<verb>;... is one message, fed in order; lines
  starting with ← (Tern's answers) and anything else are skipped, so a
  transcript from the protocol pages renders as written:
    → ESC _ tsp;o;{"id":"s1","mode":"flow"} ESC \
  The surface drawn is the live one, else the last opened. A line
  <meta name="width" content="420"> sets the page width.
"#;

/// Device pixels per CSS px.
const SCALE: f32 = 2.0;
/// Tern's default grid font size (px).
const FONT: f32 = 13.0;
/// The terminal cell (w, h) at [`FONT`] (Ioskeley Mono Term advances 0.6 em).
const CELL: Size = Size::new(7.8, 17.0);
/// Default page width (CSS px).
const WIDTH: u32 = 560;
/// The surface an HTML figure opens.
const SURFACE: &str = "s1";

/// The page around the surface: a terminal pane holding the three hosts.
const PAGE_CSS: &str = "
body{margin:0;background:var(--bg-3)}
.pane{position:relative;padding:14px 16px}
.pane-dock.filled{margin-top:10px}
.pane-layer{position:absolute;inset:0;pointer-events:none}
";

/// The render's app.
struct App {
	/// Its UI.
	ui: Document,
}

/// Parsed command line.
struct Options {
	/// Output directory.
	out:      PathBuf,
	/// Themes to render, in order.
	themes:   Vec<Theme>,
	/// Page width override (CSS px).
	width:    Option<u32>,
	/// The chat style of inline and screen surfaces.
	chat:     Chat,
	/// Tern's Edits setting on Split ([`Env::split_diffs`]).
	split:    bool,
	/// Tern's Fold work setting on ([`Env::fold_work`]).
	fold:     bool,
	/// Tern's Fold finished work setting on ([`Env::fold_finished`]).
	finished: bool,
	/// Print the regions' DOM.
	dom:      bool,
	/// Print every answer, not only errors.
	replies:  bool,
	/// Files to render.
	inputs:   Vec<PathBuf>,
}

/// One figure: the protocol traffic that draws it and its page.
#[derive(Default)]
struct Figure {
	/// TSP messages (`<verb>;<params><body>`, unframed) in feed order.
	messages: Vec<String>,
	/// Window-wide sheets (`<style global>`): (name, CSS).
	globals:  Vec<(String, String)>,
	/// Page width (CSS px) from `<meta name="width">`.
	width:    Option<u32>,
}

fn main() -> ExitCode {
	let opts = match options(std::env::args().skip(1)) {
		Ok(Some(opts)) => opts,
		Ok(None) => {
			print!("{USAGE}");
			return ExitCode::SUCCESS;
		},
		Err(msg) => {
			eprintln!("surface-render: {msg}\n\n{USAGE}");
			return ExitCode::from(2);
		},
	};
	let gpu = match gfx::Gpu::new() {
		Ok(gpu) => gpu,
		Err(e) => {
			eprintln!("surface-render: no GPU: {e}");
			return ExitCode::FAILURE;
		},
	};
	let renderer = gfx::Renderer::new(&gpu);
	let mut gfx = Gfx { gpu, renderer };
	if let Err(e) = std::fs::create_dir_all(&opts.out) {
		eprintln!("surface-render: {}: {e}", opts.out.display());
		return ExitCode::FAILURE;
	}
	let mut clean = true;
	for input in &opts.inputs {
		match render(input, &opts, &mut gfx) {
			Ok(ok) => clean &= ok,
			Err(msg) => {
				eprintln!("{}: {msg}", input.display());
				clean = false;
			},
		}
	}
	if clean {
		ExitCode::SUCCESS
	} else {
		ExitCode::FAILURE
	}
}

/// The command line; `None` for `--help`.
fn options(mut args: impl Iterator<Item = String>) -> Result<Option<Options>, String> {
	let mut opts = Options {
		out:      PathBuf::from("target/surface-render"),
		themes:   vec![Theme::Light, Theme::Dark],
		width:    None,
		chat:     Chat::Reader,
		split:    false,
		fold:     false,
		finished: false,
		dom:      false,
		replies:  false,
		inputs:   Vec::new(),
	};
	while let Some(arg) = args.next() {
		let mut value = |flag: &str| args.next().ok_or_else(|| format!("{flag} needs a value"));
		match arg.as_str() {
			"-h" | "--help" => return Ok(None),
			"--out" => opts.out = PathBuf::from(value("--out")?),
			"--theme" => {
				opts.themes = match value("--theme")?.as_str() {
					"light" => vec![Theme::Light],
					"dark" => vec![Theme::Dark],
					"both" => vec![Theme::Light, Theme::Dark],
					other => return Err(format!("unknown theme {other}")),
				};
			},
			"--width" => {
				let width = value("--width")?;
				opts.width = Some(width.parse().map_err(|_| format!("bad width {width}"))?);
			},
			"--chat" => {
				let style = value("--chat")?;
				opts.chat = Chat::ALL
					.into_iter()
					.find(|chat| chat.label().eq_ignore_ascii_case(&style))
					.ok_or_else(|| format!("unknown chat style {style}"))?;
			},
			"--split-diffs" => opts.split = true,
			"--fold-work" => opts.fold = true,
			"--fold-finished" => opts.finished = true,
			"--dom" => opts.dom = true,
			"--replies" => opts.replies = true,
			flag if flag.starts_with("--") => return Err(format!("unknown option {flag}")),
			file => opts.inputs.push(PathBuf::from(file)),
		}
	}
	if opts.inputs.is_empty() {
		return Err(String::from("no input files"));
	}
	Ok(Some(opts))
}

/// The GPU and the renderer every page shares.
struct Gfx {
	/// The device.
	gpu:      gfx::Gpu,
	/// Its renderer.
	renderer: gfx::Renderer,
}

/// Renders `input` in every theme; whether Tern reported no errors.
fn render(input: &Path, opts: &Options, gfx: &mut Gfx) -> Result<bool, String> {
	let src = std::fs::read_to_string(input).map_err(|e| e.to_string())?;
	let figure = if input.extension().is_some_and(|ext| ext == "tsp") {
		let width = src
			.lines()
			.filter(|line| line.trim_start().starts_with("<meta"))
			.find_map(|line| html::figure(line).ok()?.width);
		Figure { messages: transcript(&src), width, ..Figure::default() }
	} else {
		html::figure(&src)?
	};
	let stem = input
		.file_stem()
		.map_or_else(|| String::from("figure"), |s| s.to_string_lossy().into_owned());
	let width = opts.width.or(figure.width).unwrap_or(WIDTH);
	let name = input.display();

	#[expect(
		clippy::cast_possible_truncation,
		clippy::cast_sign_loss,
		clippy::cast_precision_loss,
		reason = "a page is a few hundred cells wide"
	)]
	let cols = (width as f32 / CELL.w) as u16;
	let mut screen = Screen::with_config(cols, 50, Config { surfaces: true, ..Config::default() });
	screen.set_surface_clock(1_000);
	for message in &figure.messages {
		screen.feed(format!("\x1b_tsp;{message}\x1b\\").as_bytes());
	}
	let mut answers = messages(&screen.take_replies());
	let mut errors = 0;
	for (i, &theme) in opts.themes.iter().enumerate() {
		let path = opts.out.join(format!("{stem}.{}.png", theme.name()));
		let page = Page {
			theme,
			width,
			chat: opts.chat,
			split: opts.split,
			fold: opts.fold,
			finished: opts.finished,
			dom: opts.dom && i == 0,
		};
		let drawn = draw(&screen, &figure, page, &path, gfx)?;
		println!("{name}: {} ({width}×{})", path.display(), drawn.height);
		// Both pages report the same; the first one's is enough.
		if i == 0 {
			for e in &drawn.sheet_errors {
				eprintln!("{name}: {e}");
			}
			errors += drawn.sheet_errors.len();
			answers.extend(drawn.events.iter().map(|ev| format!("e;{ev}")));
		}
	}
	for answer in answers {
		let error = answer
			.strip_prefix("e;")
			.and_then(|body| serde_json::from_str::<Value>(body).ok())
			.is_some_and(|ev| ev["ev"] == "error");
		if error {
			eprintln!("{name}: ← ESC _ tsp;{answer} ESC \\");
			errors += 1;
		} else if opts.replies {
			println!("{name}: ← ESC _ tsp;{answer} ESC \\");
		}
	}
	Ok(errors == 0)
}

/// What one theme's page reported.
struct Drawn {
	/// The page height (CSS px).
	height:       u32,
	/// Parse errors of the window-wide sheets.
	sheet_errors: Vec<String>,
	/// The view's events (`{"ev": …}`), in order.
	events:       Vec<Value>,
}

/// How one page is drawn.
#[derive(Clone, Copy)]
struct Page {
	/// Its theme.
	theme:    Theme,
	/// Its width (CSS px).
	width:    u32,
	/// The chat style of an inline or screen surface.
	chat:     Chat,
	/// Diffs side by side when wide ([`Env::split_diffs`]).
	split:    bool,
	/// Runs of work fold under one head ([`Env::fold_work`]).
	fold:     bool,
	/// A finished run reads as its head and held steps
	/// ([`Env::fold_finished`]).
	finished: bool,
	/// Print the regions' DOM.
	dom:      bool,
}

/// Draws the surface of `screen` on a fresh page as `page` says and shoots
/// it to `path`; with `page.dom`, prints the regions' DOM. Every theme
/// starts its own timeline at 0, so motion is caught at the same phase in
/// each.
fn draw(
	screen: &Screen,
	figure: &Figure,
	page: Page,
	path: &Path,
	gfx: &mut Gfx,
) -> Result<Drawn, String> {
	let Page { theme, width, chat, split, fold, finished, dom } = page;
	let now = 0.0;
	// A fresh document mints its own glyph and layer keys.
	gfx.renderer.reset_caches();
	<stencil_effects::Effects as Plugin>::register();
	let mut app = App { ui: Document::new() };
	let ui = &mut app.ui;
	<stencil_effects::Effects as Plugin>::install(ui);
	stencil_kit::install(ui, &[&stencil_theme_geist::GEIST, &stencil_theme_geist::PRODUCT]);
	stencil_kit::add_sheets(ui, stencil_markdown_view::SHEETS);
	<stencil_markdown_view::Markdown as Plugin>::register();
	<stencil_markdown_view::Markdown as Plugin>::install(ui);
	<stencil_model::Models as Plugin>::register();
	<stencil_model::Models as Plugin>::install(ui);
	<stencil_ui_loaders::Files as Plugin>::install(ui);
	stencil_termview::add_symbols(&mut ui.fonts);
	stencil_kit::add_sheets(ui, &[stencil_termview::SHEET]);
	stencil_kit::add_sheets(ui, tern_surface::SHEETS);
	let errors = ui.add_sheet("surface-render.css", PAGE_CSS);
	debug_assert!(errors.is_empty(), "surface-render.css: {errors:?}");
	let mut sheet_errors = Vec::new();
	for (sheet, css) in &figure.globals {
		sheet_errors.extend(
			ui.add_sheet(sheet, css)
				.iter()
				.map(|e| format!("global sheet {e}")),
		);
	}
	theme.apply(ui);
	#[expect(clippy::cast_precision_loss, reason = "small page sizes")]
	ui.set_viewport(width as f32, 4000.0, SCALE);
	// A full-content capture: every block laid out, wherever it falls.
	ui.set_lazy(false);
	let body = ui.body();
	let pane = ui.create(Tag::Div);
	ui.add_class(pane, "pane");
	ui.append(body, pane);
	let host = |ui: &mut Document, class: &str| {
		let el = ui.create(Tag::Div);
		ui.add_class(el, class);
		ui.append(pane, el);
		el
	};
	let regions = [
		("main", host(ui, "pane-main")),
		("dock", host(ui, "pane-dock")),
		("layer", host(ui, "pane-layer")),
	];
	let dock = regions[1].1;
	let mut view = View::mount(ui, Hosts { main: regions[0].1, dock, layer: regions[2].1 });

	let surfaces = screen.surfaces();
	let surface = surfaces
		.live()
		.or_else(|| surfaces.iter().next_back())
		.ok_or_else(|| String::from("no surface was opened"))?;
	let env = Env {
		surfaces,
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
		split_diffs: split,
		plain_ask: false,
		tab_width: TAB_WIDTH,
		fold_work: fold,
		fold_finished: finished,
		expand_thoughts: false,
		thought_lines: 1,
		wrap_code: false,
		chat,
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
	if view.pending_images() {
		settle_images(&mut app, &view, gfx);
		view.sync(&mut app.ui, surface, &env);
		view.fit(&mut app.ui, surface, &env);
	}
	view.tick(&mut app.ui, now + 1_500.0);
	app.ui.update(now);
	if app.ui.rect(dock).raw().h > 0.0 {
		app.ui.add_class(dock, "filled");
		app.ui.update(now);
	}
	let page = app.ui.rect(pane).raw();
	#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "page height in px")]
	let height = (page.y + page.h).ceil().max(1.0) as u32;
	#[expect(clippy::cast_precision_loss, reason = "small page sizes")]
	app.ui.set_viewport(width as f32, height as f32, SCALE);
	shoot(&mut app, gfx, (width, height), now, path)?;
	if dom {
		let mut out = String::new();
		for (region, host) in regions {
			let _ = writeln!(out, "── {region}");
			for &child in app.ui.children(host) {
				outline(&app.ui, child, 0, &mut out);
			}
		}
		print!("{out}");
	}
	let events = view
		.take()
		.into_iter()
		.filter_map(|out| match out {
			Output::Event(ev) => Some(ev),
			_ => None,
		})
		.collect();
	Ok(Drawn { height, sheet_errors, events })
}

/// Drives image completion callbacks (an SVG plate's measuring picture drawn
/// on `gfx`) before a headless capture.
fn settle_images(app: &mut App, view: &View, gfx: &mut Gfx) {
	while view.pending_images() {
		let now = app.ui.now + 16.0;
		app.ui.update(now);
		app.ui.render_pictures(&gfx.gpu, &mut gfx.renderer);
		app.ui.run_callbacks();
		std::thread::sleep(std::time::Duration::from_millis(1));
	}
}

/// Lets transitions finish, settles highlighting and writes the frame.
fn shoot(
	app: &mut App,
	Gfx { gpu, renderer }: &mut Gfx,
	size: (u32, u32),
	now: f64,
	path: &Path,
) -> Result<(), String> {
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
	stencil_image::write_png(path, image.width, image.height, &image.pixels)
		.map_err(|e| format!("{}: {e}", path.display()))
}

/// Writes `node` and its subtree as indented HTML: tag, classes, attributes,
/// text (shortened).
fn outline(ui: &Document, node: NodeId, depth: usize, out: &mut String) {
	/// Longest text shown (chars).
	const TEXT: usize = 72;
	let n = ui.node(node);
	let pad = "  ".repeat(depth);
	if let NodeKind::Text(text) = &n.kind {
		let text = text
			.as_str()
			.split_whitespace()
			.collect::<Vec<_>>()
			.join(" ");
		if !text.is_empty() {
			let short: String = text.chars().take(TEXT).collect();
			let more = if short.len() < text.len() { "…" } else { "" };
			let _ = writeln!(out, "{pad}\"{short}{more}\"");
		}
		return;
	}
	if n.pseudo.is_some() {
		return;
	}
	let tag = n.tag().map_or("?", |t| t.name());
	let _ = write!(out, "{pad}<{tag}");
	if !n.classes.is_empty() {
		let classes: Vec<String> = n.classes.iter().map(|c| c.text().to_string()).collect();
		let _ = write!(out, " class=\"{}\"", classes.join(" "));
	}
	for (attr, value) in &n.attrs {
		if let Some(value) = value.text() {
			let _ = write!(out, " {}=\"{value}\"", attr.text());
		}
	}
	let kids: Vec<NodeId> = ui
		.children(node)
		.iter()
		.copied()
		.filter(|&c| ui.node(c).pseudo.is_none())
		.collect();
	if kids.is_empty() {
		let _ = writeln!(out, "></{tag}>");
		return;
	}
	let _ = writeln!(out, ">");
	for kid in kids {
		outline(ui, kid, depth + 1, out);
	}
	let _ = writeln!(out, "{pad}</{tag}>");
}

/// The TSP messages of a transcript: each line holding `tsp;<verb>;…`,
/// framed (`ESC _ tsp;… ESC \`, spelled out or raw) or not, except Tern's
/// answers (lines starting with `←`).
fn transcript(src: &str) -> Vec<String> {
	src.lines()
		.filter(|line| !line.trim_start().starts_with('←'))
		.filter_map(|line| {
			let message = &line[line.find("tsp;")? + 4..];
			let end = message
				.find(" ESC \\")
				.or_else(|| message.find("\x1b\\"))
				.unwrap_or(message.len());
			Some(message[..end].trim_end().to_owned())
		})
		.collect()
}

/// The TSP messages (`<verb>;…`) in terminal output `bytes`.
fn messages(bytes: &[u8]) -> Vec<String> {
	String::from_utf8_lossy(bytes)
		.split("\x1b_tsp;")
		.skip(1)
		.filter_map(|apc| {
			apc.split_once("\x1b\\")
				.map(|(message, _)| message.to_owned())
		})
		.collect()
}

/// The HTML input: a small, forgiving HTML parser and its mapping onto TSP
/// nodes, sheets and messages (see [`USAGE`]).
mod html {
	use super::{Figure, Map, SURFACE, Value, json, transcript};

	/// Elements whose content is raw text: no tags, no entities.
	const RAW: &[&str] = &["style", "script", "sf-code", "sf-md", "sf-diff", "sf-math", "sf-ansi"];
	/// Void elements: the start tag is the whole element.
	const VOID: &[&str] = &["input", "hr", "br", "meta", "link", "img", "wbr", "col", "source"];
	/// The region wrappers, by region.
	const REGIONS: [(&str, &str); 3] =
		[("sf-main", "main"), ("sf-dock", "dock"), ("sf-layer", "layer")];

	/// One parsed element.
	#[derive(Default)]
	struct Elem {
		/// Tag name as written.
		name:  String,
		/// Attributes in order; `None` for a bare attribute.
		attrs: Vec<(String, Option<String>)>,
		/// Content.
		kids:  Vec<Kid>,
		/// Raw text content of a [`RAW`] element.
		raw:   Option<String>,
	}

	/// Element content.
	enum Kid {
		/// A child element.
		Elem(Elem),
		/// Text, entities decoded.
		Text(String),
	}

	/// The figure an HTML document describes.
	pub fn figure(src: &str) -> Result<Figure, String> {
		let root = parse(src)?;
		let mut b = Build::default();
		b.top(root.kids)?;
		Ok(b.finish())
	}

	/// What the document has said so far.
	#[derive(Default)]
	struct Build {
		/// Ids handed out.
		ids:     usize,
		/// Program sheets (name, CSS).
		sheets:  Vec<(String, String)>,
		/// The figure under construction.
		figure:  Figure,
		/// `<meta name="mode">`.
		mode:    Option<String>,
		/// `<meta name="role">`.
		role:    Option<String>,
		/// `<meta name="font">`.
		font:    Option<String>,
		/// Messages from `<script type="text/tsp">`.
		scripts: Vec<String>,
		/// Each region's root props and nodes.
		regions: [(Map<String, Value>, Vec<Value>); 3],
		/// The last `autofocus` node.
		focus:   Option<String>,
	}

	impl Build {
		/// Takes the top level: head elements, region wrappers and `main` nodes.
		fn top(&mut self, kids: Vec<Kid>) -> Result<(), String> {
			for kid in kids {
				let el = match kid {
					Kid::Text(text) => {
						let text = jsx(&text);
						if !text.is_empty() {
							let id = self.id();
							self.regions[0]
								.1
								.push(json!({"id": id, "k": "text", "p": {"text": text}}));
						}
						continue;
					},
					Kid::Elem(el) => el,
				};
				match el.name.as_str() {
					"html" | "head" | "body" => self.top(el.kids)?,
					"title" => {},
					"meta" => self.meta(&el)?,
					"style" => self.style(&el),
					"script" => {
						if attr(&el, "type") != Some("text/tsp") {
							return Err(String::from("<script> needs type=\"text/tsp\""));
						}
						self.scripts.extend(script(el.raw.as_deref().unwrap_or("")));
					},
					name => {
						if let Some(region) = REGIONS.iter().position(|(tag, _)| *tag == name) {
							let root = self.node(&el, false)?;
							if let Some(props) = root["p"].as_object() {
								self.regions[region].0.extend(props.clone());
							}
							if let Some(kids) = root["c"].as_array() {
								self.regions[region].1.extend(kids.iter().cloned());
							}
						} else {
							let node = self.node(&el, false)?;
							self.regions[0].1.push(node);
						}
					},
				}
			}
			Ok(())
		}

		/// `<meta name content>`.
		fn meta(&mut self, el: &Elem) -> Result<(), String> {
			let content = attr(el, "content").unwrap_or_default().to_owned();
			match attr(el, "name") {
				Some("width") => {
					self.figure.width = Some(
						content
							.parse()
							.map_err(|_| format!("bad width {content}"))?,
					);
				},
				Some("mode") => self.mode = Some(content),
				Some("role") => self.role = Some(content),
				Some("font") => self.font = Some(content),
				other => return Err(format!("unknown <meta name={other:?}>")),
			}
			Ok(())
		}

		/// `<style>`: a program sheet, or a window-wide one with `global`.
		fn style(&mut self, el: &Elem) {
			let css = el.raw.clone().unwrap_or_default();
			let global = el.attrs.iter().any(|(name, _)| name == "global");
			let name = attr(el, "name").map_or_else(
				|| {
					let n = if global {
						self.figure.globals.len()
					} else {
						self.sheets.len()
					};
					if n == 0 {
						String::from("main")
					} else {
						format!("main-{}", n + 1)
					}
				},
				str::to_owned,
			);
			if global {
				self
					.figure
					.globals
					.push((format!("plugin:local:figure:{name}"), css));
			} else {
				self.sheets.push((name, css));
			}
		}

		/// A fresh node id.
		fn id(&mut self) -> String {
			self.ids += 1;
			format!("n{}", self.ids)
		}

		/// The node `el` describes; `pre` inside a `<pre>`.
		fn node(&mut self, el: &Elem, pre: bool) -> Result<Value, String> {
			let (kind, is_el) = el
				.name
				.strip_prefix("sf-")
				.map_or(("el", true), |kind| (kind, false));
			let kind = if REGIONS.iter().any(|(tag, _)| *tag == el.name) {
				"col"
			} else {
				kind
			};
			let mut id = None;
			let mut focus = false;
			let mut p = Map::new();
			let mut attrs = Map::new();
			if is_el {
				p.insert(String::from("tag"), json!(el.name));
			}
			for (name, value) in &el.attrs {
				if name == "id" {
					id.clone_from(value);
				} else if name == "autofocus" {
					focus = true;
				} else if let Some(prop) = name.strip_prefix(':') {
					let text = value.as_deref().unwrap_or("true");
					let value: Value = serde_json::from_str(text)
						.map_err(|e| format!("<{}> :{prop}: bad JSON ({e}): {text}", el.name))?;
					match (is_el && prop == "attrs", value) {
						(true, Value::Object(map)) => attrs.extend(map),
						(_, value) => {
							p.insert(prop.to_owned(), value);
						},
					}
				} else {
					let value = value.clone().map_or(Value::Bool(true), Value::String);
					let goes_to_attrs = name.starts_with("data-")
						|| name.starts_with("aria-")
						|| name == "colspan"
						|| name == "rowspan";
					if is_el && goes_to_attrs {
						attrs.insert(name.clone(), value);
					} else {
						p.insert(name.clone(), value);
					}
				}
			}
			if !attrs.is_empty() {
				p.insert(String::from("attrs"), Value::Object(attrs));
			}
			let id = id.unwrap_or_else(|| self.id());
			if focus {
				self.focus = Some(id.clone());
			}
			let pre = pre || el.name == "pre";
			let mut c = Vec::new();
			if let Some(raw) = &el.raw {
				let text = dedent(raw);
				let text = if kind == "ansi" { escapes(&text) } else { text };
				if !text.is_empty() {
					p.insert(String::from("text"), json!(text));
				}
			} else {
				let mut text = String::new();
				for (i, kid) in el.kids.iter().enumerate() {
					match kid {
						Kid::Elem(child) => c.push(self.node(child, pre)?),
						Kid::Text(run) => {
							let run = if pre {
								let first = i == 0 && el.name == "pre";
								run.strip_prefix('\n')
									.filter(|_| first)
									.unwrap_or(run)
									.to_owned()
							} else {
								jsx(run)
							};
							if run.is_empty() {
							} else if !is_el || c.is_empty() {
								text.push_str(&run);
							} else {
								let id = self.id();
								c.push(json!({"id": id, "k": "el", "p": {"tag": "span", "text": run}}));
							}
						},
					}
				}
				if !text.is_empty() {
					p.insert(String::from("text"), json!(text));
				}
			}
			let mut node = json!({"id": id, "k": kind});
			if !p.is_empty() {
				node["p"] = Value::Object(p);
			}
			if !c.is_empty() {
				node["c"] = Value::Array(c);
			}
			Ok(node)
		}

		/// The messages: hello, open, sheets, the first frame, then scripts.
		fn finish(mut self) -> Figure {
			let mut messages =
				vec![format!("q;{}", json!({"q": "hello", "v": [1], "app": "surface-render"}))];
			let mut open = json!({"id": SURFACE, "mode": self.mode.as_deref().unwrap_or("flow")});
			if let Some(font) = &self.font {
				open["font"] = json!(font);
			}
			if let Some(role) = &self.role {
				open["role"] = json!(role);
			}
			messages.push(format!("o;{open}"));
			for (name, css) in &self.sheets {
				messages.push(format!("s;{}", json!({"sf": SURFACE, "name": name, "css": css})));
			}
			let mut ops = Vec::new();
			for ((_, region), (props, nodes)) in REGIONS.iter().zip(&self.regions) {
				if *region != "main" && nodes.is_empty() && props.is_empty() {
					continue;
				}
				let root = json!({"id": region, "k": "col", "p": props, "c": nodes});
				ops.push(json!(["add", region, SURFACE, null, root]));
			}
			if let Some(id) = self.focus {
				ops.push(json!(["focus", id]));
			}
			messages.push(format!("f;{}", json!({"sf": SURFACE, "s": 1, "ops": ops})));
			messages.append(&mut self.scripts);
			self.figure.messages = messages;
			self.figure
		}
	}

	/// The messages of a `<script type="text/tsp">`: each non-blank line,
	/// bare (`t;{…}`) or as a transcript writes it (`→ ESC _ tsp;t;{…} ESC \`).
	fn script(src: &str) -> Vec<String> {
		src.lines()
			.map(str::trim)
			.filter(|line| !line.is_empty() && !line.starts_with('←'))
			.map(|line| transcript(line).pop().unwrap_or_else(|| line.to_owned()))
			.collect()
	}

	/// The value of attribute `name`.
	fn attr<'e>(el: &'e Elem, name: &str) -> Option<&'e str> {
		el.attrs
			.iter()
			.find(|(n, _)| n == name)
			.and_then(|(_, v)| v.as_deref())
	}

	/// JSX's whitespace rule: each line trimmed (the first only at its end,
	/// the last only at its start), blank lines dropped, the rest joined
	/// with a space.
	fn jsx(text: &str) -> String {
		let lines: Vec<&str> = text.split('\n').collect();
		let last = lines.len() - 1;
		let mut out = String::new();
		for (i, line) in lines.iter().enumerate() {
			let mut line = *line;
			if i > 0 {
				line = line.trim_start();
			}
			if i < last {
				line = line.trim_end();
			}
			if line.is_empty() {
				continue;
			}
			if !out.is_empty() {
				out.push(' ');
			}
			out.push_str(line);
		}
		out
	}

	/// Raw text without its surrounding blank lines and common indentation.
	fn dedent(raw: &str) -> String {
		let lines: Vec<&str> = raw.lines().collect();
		let Some(first) = lines.iter().position(|l| !l.trim().is_empty()) else {
			return String::new();
		};
		let last = lines
			.iter()
			.rposition(|l| !l.trim().is_empty())
			.unwrap_or(first);
		let body = &lines[first..=last];
		let indent = body
			.iter()
			.filter(|l| !l.trim().is_empty())
			.map(|l| l.len() - l.trim_start().len())
			.min()
			.unwrap_or(0);
		body
			.iter()
			.map(|l| l.get(indent..).unwrap_or(""))
			.collect::<Vec<_>>()
			.join("\n")
	}

	/// `\e`, `\x1b`, `\033` and `\u001b` spelled out, as ESC.
	fn escapes(text: &str) -> String {
		["\\e", "\\x1b", "\\033", "\\u001b"]
			.iter()
			.fold(text.to_owned(), |text, spelled| text.replace(spelled, "\x1b"))
	}

	/// The document as a root element holding the top level.
	fn parse(src: &str) -> Result<Elem, String> {
		let line = |at: usize| src[..at].matches('\n').count() + 1;
		let mut stack = vec![Elem::default()];
		let mut at = 0;
		while at < src.len() {
			let rest = &src[at..];
			if let Some(comment) = rest.strip_prefix("<!--") {
				let end = comment
					.find("-->")
					.ok_or_else(|| format!("line {}: unclosed comment", line(at)))?;
				at += 4 + end + 3;
			} else if rest.starts_with("<!") || rest.starts_with("<?") {
				at += rest.find('>').map_or(rest.len(), |end| end + 1);
			} else if let Some(close) = rest.strip_prefix("</") {
				let end = close
					.find('>')
					.ok_or_else(|| format!("line {}: unclosed end tag", line(at)))?;
				let name = close[..end].trim();
				at += 2 + end + 1;
				if VOID.contains(&name) {
					continue;
				}
				let open = stack
					.iter()
					.rposition(|el| el.name == name)
					.filter(|&i| i > 0)
					.ok_or_else(|| format!("line {}: </{name}> closes nothing", line(at)))?;
				while stack.len() > open {
					close_top(&mut stack);
				}
			} else if rest.starts_with('<') && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic())
			{
				let (mut el, self_closed, len) =
					open_tag(rest).map_err(|msg| format!("line {}: {msg}", line(at)))?;
				at += len;
				if self_closed || VOID.contains(&el.name.as_str()) {
					push(&mut stack, Kid::Elem(el));
				} else if RAW.contains(&el.name.as_str()) {
					let close = format!("</{}>", el.name);
					let end = src[at..]
						.find(&close)
						.ok_or_else(|| format!("line {}: <{}> is never closed", line(at), el.name))?;
					el.raw = Some(src[at..at + end].to_owned());
					at += end + close.len();
					push(&mut stack, Kid::Elem(el));
				} else {
					stack.push(el);
				}
			} else {
				let skip = rest.chars().next().map_or(1, char::len_utf8);
				let end = rest[skip..].find('<').map_or(rest.len(), |i| i + skip);
				push(&mut stack, Kid::Text(entities(&rest[..end])));
				at += end;
			}
		}
		while stack.len() > 1 {
			close_top(&mut stack);
		}
		Ok(stack.pop().unwrap_or_default())
	}

	/// Pops the open element into its parent.
	fn close_top(stack: &mut Vec<Elem>) {
		if let Some(el) = stack.pop() {
			push(stack, Kid::Elem(el));
		}
	}

	/// Appends `kid` to the open element, merging adjacent text.
	fn push(stack: &mut [Elem], kid: Kid) {
		let Some(top) = stack.last_mut() else { return };
		if let (Kid::Text(text), Some(Kid::Text(prev))) = (&kid, top.kids.last_mut()) {
			prev.push_str(text);
			return;
		}
		top.kids.push(kid);
	}

	/// A start tag at the start of `src`: the element, whether it closed
	/// itself (`/>`), and its length.
	fn open_tag(src: &str) -> Result<(Elem, bool, usize), String> {
		let stop = |c: char| c.is_whitespace() || c == '>' || c == '/';
		let name_end = src[1..].find(stop).map_or(src.len(), |i| i + 1);
		let mut el = Elem { name: src[1..name_end].to_owned(), ..Elem::default() };
		let mut at = name_end;
		loop {
			let rest = src[at..].trim_start();
			at = src.len() - rest.len();
			if rest.starts_with("/>") {
				return Ok((el, true, at + 2));
			}
			if rest.starts_with('>') {
				return Ok((el, false, at + 1));
			}
			if rest.is_empty() {
				return Err(format!("<{}> is never closed", el.name));
			}
			let key_end = rest
				.find(|c: char| c.is_whitespace() || c == '=' || c == '>' || c == '/')
				.unwrap_or(rest.len())
				.max(1);
			let key = rest[..key_end].to_owned();
			at += key_end;
			let after = src[at..].trim_start();
			let Some(value) = after.strip_prefix('=') else {
				el.attrs.push((key, None));
				continue;
			};
			let value = value.trim_start();
			at = src.len() - value.len();
			let (raw, len) = if let Some(quote @ ('"' | '\'')) = value.chars().next() {
				let end = value[1..]
					.find(quote)
					.ok_or_else(|| format!("<{}> {key}: unclosed quote", el.name))?;
				(&value[1..=end], end + 2)
			} else {
				let end = value
					.find(|c: char| c.is_whitespace() || c == '>')
					.unwrap_or(value.len());
				(&value[..end], end)
			};
			el.attrs.push((key, Some(entities(raw))));
			at += len;
		}
	}

	/// `text` with its character references decoded (unknown ones kept).
	fn entities(text: &str) -> String {
		let mut out = String::with_capacity(text.len());
		let mut rest = text;
		while let Some(amp) = rest.find('&') {
			out.push_str(&rest[..amp]);
			rest = &rest[amp..];
			let decoded = rest[1..]
				.find(';')
				.filter(|&end| end <= 10)
				.and_then(|end| {
					let name = &rest[1..=end];
					let ch =
						if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
							u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
						} else if let Some(dec) = name.strip_prefix('#') {
							dec.parse().ok().and_then(char::from_u32)
						} else {
							named(name)
						};
					ch.map(|ch| (ch, end + 2))
				});
			if let Some((ch, len)) = decoded {
				out.push(ch);
				rest = &rest[len..];
			} else {
				out.push('&');
				rest = &rest[1..];
			}
		}
		out.push_str(rest);
		out
	}

	/// The named character references docs reach for.
	fn named(name: &str) -> Option<char> {
		Some(match name {
			"amp" => '&',
			"lt" => '<',
			"gt" => '>',
			"quot" => '"',
			"apos" => '\'',
			"nbsp" => '\u{a0}',
			"mdash" => '—',
			"ndash" => '–',
			"hellip" => '…',
			"middot" => '·',
			"bull" => '•',
			"times" => '×',
			"rarr" => '→',
			"larr" => '←',
			"uarr" => '↑',
			"darr" => '↓',
			"check" => '✓',
			"copy" => '©',
			_ => return None,
		})
	}
}
