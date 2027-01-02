//! Embedder-chosen terminal settings: the kitty.conf options that shape
//! terminal behavior (not rendering).

use std::{fmt, path::PathBuf, sync::Arc};

use crate::{
	clipboard::ClipboardPolicy, colors::Theme, lens::Lenses, pointer::PointerShape,
	surface::TermProgram, terminfo::QueryInfo,
};

/// Terminal settings, kitty.conf equivalents. `Default` is kitty's defaults.
///
/// Passed to [`crate::Terminal`] / [`crate::Screen`] at creation and
/// replaceable later (config reload).
#[derive(Clone)]
pub struct Config {
	/// Lines of scrollback kept for the main screen (`scrollback_lines`).
	pub scrollback_lines: usize,
	/// Default tab-stop spacing for output views that preserve literal HT as
	/// one selectable character. `None` keeps kitty's PTY tab behavior and
	/// eight-column stops.
	pub output_tab_width: Option<std::num::NonZeroU8>,
	/// Colors (`foreground`, `background`, `color0`…`color255`, …).
	pub theme: Theme,
	/// Which clipboard escape codes programs may use (`clipboard_control`,
	/// `clipboard_max_size`).
	pub clipboard: ClipboardPolicy,
	/// Characters that belong to a word for word selection besides
	/// alphanumerics (`select_by_word_characters`).
	pub word_characters: String,
	/// Characters that belong to a word when a selection is extended
	/// forwards, replacing `word_characters` when non-empty
	/// (`select_by_word_characters_forward`).
	pub word_characters_forward: String,
	/// What happens to trailing whitespace when a selection is copied
	/// (`strip_trailing_spaces`).
	pub strip_trailing_spaces: StripTrailingSpaces,
	/// Whether URLs are detected under the mouse cursor (`detect_urls`);
	/// OSC 8 hyperlinks are always reported.
	pub detect_urls: bool,
	/// URL schemes to look for when detecting URLs (`url_prefixes`), lower
	/// case, longest first is not required.
	pub url_prefixes: Vec<String>,
	/// Extra characters that may not appear in a detected URL
	/// (`url_excluded_characters`); newlines are stripped unless '\n' is
	/// listed here.
	pub url_excluded_characters: String,
	/// Bytes of scrollback kept for the scrollback pager
	/// (`scrollback_pager_history_size` is in MiB in kitty.conf; this is
	/// the byte count kitty keeps internally). 0 disables the pager
	/// history.
	pub scrollback_pager_history_size: usize,
	/// Whether lines from the scrollback fill the window when it is
	/// enlarged (`scrollback_fill_enlarged_window`).
	pub scrollback_fill_enlarged_window: bool,
	/// Whether OSC 8 hyperlink escape sequences are honored
	/// (`allow_hyperlinks`; kitty's third value, `ask`, is an embedder
	/// policy, so only its "no" matters here).
	pub allow_hyperlinks: bool,
	/// The mouse pointer shape when nothing set one (`default_pointer_shape`,
	/// kitty's `beam`).
	pub default_pointer_shape: PointerShape,
	/// The mouse pointer shape while the program grabs the mouse
	/// (`pointer_shape_when_grabbed`, kitty's `arrow`).
	pub pointer_shape_when_grabbed: PointerShape,
	/// What the terminal reports for the renderer's own facts when a program
	/// asks with `XTGETTCAP`'s `kitty-query-*` names (`font_family`, the other
	/// font names, `font_size`, `dpi_x`/`dpi_y`, `background_opacity`,
	/// `allow_hyperlinks`). The screen fills in the rest itself; see
	/// [`crate::QueryInfo`].
	pub query: QueryInfo,
	/// Whether TSP surfaces are modeled and the `hello` query answered
	/// (Tern's "Native program surfaces" setting); when off every TSP
	/// message is ignored. Seeds [`crate::SurfaceEnv::enabled`].
	pub surfaces: bool,
	/// The program name and version children see as `TERM_PROGRAM` /
	/// `TERM_PROGRAM_VERSION` and TSP programs in the `hello` reply; `None`
	/// sets neither.
	pub term_program: Option<TermProgram>,
	/// Bytes of TSP document state a screen keeps before evicting (closed
	/// surfaces first, then settled blocks of open ones).
	pub surface_budget: usize,
	/// Folder keeping every TSP blob the screen receives on disk, one file
	/// per sha256, so a screen restored from a snapshot
	/// (which carries documents, not blobs), or one whose nodes name
	/// a blob another screen received, gets its images back; `None` keeps
	/// blobs in memory only. [`crate::prune_blob_cache`] bounds it.
	pub blob_cache: Option<PathBuf>,
	/// Whether the screen only notes the blobs its nodes name, for the
	/// [`crate::Terminal::remote`] mirroring it to read from
	/// [`Config::blob_cache`] once pumped or released: on its parser's thread,
	/// when it parses in the background
	/// ([`crate::Terminal::parse_in_background`]). For a mirror whose owner
	/// restores the screen or splices chunks into it on a thread that must not
	/// wait for the disk.
	pub defer_blobs: bool,
	/// Whether the screen keeps each blob it newly takes in (from a `b`
	/// message, or from [`Config::blob_cache`] for a `blobs` query or a
	/// node naming it) for
	/// [`crate::Screen::take_relayed_blobs`]: a host mirroring the screen
	/// elsewhere sends them there instead of the `b` messages.
	pub relay_blobs: bool,
	/// The command-lens registry that reads shell commands' output into
	/// native blocks while [`crate::SurfaceEnv::lenses`] is on; `None` never
	/// diverts output.
	pub lenses: Option<Arc<dyn Lenses>>,
	/// Whether long shell command output (between `OSC 133;C` and its end)
	/// keeps to a budget in the scrollback and folds once finished, behind
	/// marker lines a click opens ([`crate::Screen::click_marker`]), past
	/// the length the host sets at runtime ([`crate::SurfaceEnv::fold_lines`]);
	/// off, the scrollback keeps every line as it comes, as in kitty.
	pub fold_long_output: bool,
}

impl fmt::Debug for Config {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Config")
			.field("scrollback_lines", &self.scrollback_lines)
			.field("output_tab_width", &self.output_tab_width)
			.field("theme", &self.theme)
			.field("clipboard", &self.clipboard)
			.field("word_characters", &self.word_characters)
			.field("word_characters_forward", &self.word_characters_forward)
			.field("strip_trailing_spaces", &self.strip_trailing_spaces)
			.field("detect_urls", &self.detect_urls)
			.field("url_prefixes", &self.url_prefixes)
			.field("url_excluded_characters", &self.url_excluded_characters)
			.field("scrollback_pager_history_size", &self.scrollback_pager_history_size)
			.field("scrollback_fill_enlarged_window", &self.scrollback_fill_enlarged_window)
			.field("allow_hyperlinks", &self.allow_hyperlinks)
			.field("default_pointer_shape", &self.default_pointer_shape)
			.field("pointer_shape_when_grabbed", &self.pointer_shape_when_grabbed)
			.field("query", &self.query)
			.field("surfaces", &self.surfaces)
			.field("term_program", &self.term_program)
			.field("surface_budget", &self.surface_budget)
			.field("blob_cache", &self.blob_cache)
			.field("defer_blobs", &self.defer_blobs)
			.field("relay_blobs", &self.relay_blobs)
			.field("lenses", &self.lenses.is_some())
			.field("fold_long_output", &self.fold_long_output)
			.finish()
	}
}

/// The default [`Config::surface_budget`]: 64 MiB.
pub const SURFACE_BUDGET: usize = 64 << 20;

/// The URL schemes kitty looks for by default, its `url_prefixes` option.
pub const URL_PREFIXES: [&str; 15] = [
	"file", "ftp", "ftps", "gemini", "git", "gopher", "http", "https", "irc", "ircs", "kitty",
	"mailto", "news", "sftp", "ssh",
];

/// What [`Screen::selection_text`] does with trailing whitespace, kitty's
/// `strip_trailing_spaces` option.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StripTrailingSpaces {
	/// Keep everything (kitty's default).
	#[default]
	Never,
	/// Strip trailing whitespace from every copied line.
	Always,
	/// Strip it from character selections but not from rectangle
	/// selections, whose columns are intentional.
	Smart,
}

impl Default for Config {
	fn default() -> Self {
		Self {
			scrollback_lines: 2000,
			output_tab_width: None,
			theme: Theme::default(),
			clipboard: ClipboardPolicy::default(),
			word_characters: "@-./_~?&=%+#".to_owned(),
			word_characters_forward: String::new(),
			strip_trailing_spaces: StripTrailingSpaces::Never,
			detect_urls: true,
			url_prefixes: URL_PREFIXES
				.iter()
				.map(|prefix| (*prefix).to_owned())
				.collect(),
			url_excluded_characters: String::new(),
			scrollback_pager_history_size: 0,
			scrollback_fill_enlarged_window: false,
			allow_hyperlinks: true,
			default_pointer_shape: PointerShape::Text,
			pointer_shape_when_grabbed: PointerShape::Default,
			query: QueryInfo::default(),
			surfaces: false,
			term_program: None,
			surface_budget: SURFACE_BUDGET,
			blob_cache: None,
			defer_blobs: false,
			relay_blobs: false,
			lenses: None,
			fold_long_output: false,
		}
	}
}
