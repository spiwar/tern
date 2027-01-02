//! What runs in a pane, as an application of a catalog, and a short name
//! for it.
//!
//! [`Program::of`] reads the name a surface-protocol program's `hello` gave
//! (omp), else the current program status report's inherited `app` (OSC
//! 7501), else the running command line (OSC 133;C), else the title the
//! program set (OSC 0/2): `nvim`, `btop` and `lazygit` by their names,
//! Claude Code by its `✳ Claude Code` title; [`Program::of_process`] names
//! a task-manager block's rows the same way from their name and arguments.
//! Common tools have their own entry and app icon ([`Program::icon`]: the
//! Deck icon, `view::deck`, stacks them; process rows show one beside their
//! names); the rest fall into a family (editor, monitor, agent, build,
//! package manager, multiplexer) or [`Program::Other`]. A file block
//! "runs" its file ([`Program::File`], by the file's type), a board block
//! its task file
//! ([`Program::Board`]), a screen block its host's display
//! ([`Program::Screen`]), a Carly block the conversation with Carly
//! ([`Program::Carly`]), a Workplane its plane
//! ([`Program::Workplane`]). [`tidy`] is Tidy tab title's label
//! (`user@host:` gone, paths down to their last component, the program and
//! its first argument).

use std::{collections::BTreeMap, path::Path};

use tern_icons::Icon;
use tern_lens::command::words;

use crate::session::{Pane, dir_name, file::FileGlyph};

/// Longest tidy label (chars) before it ends in `…`; a chat's title has no
/// limit.
const TIDY_MAX: usize = 32;

/// Shells: a pane running one of these (or nothing) shows the prompt.
const SHELLS: &[&str] = &[
	"zsh",
	"bash",
	"fish",
	"sh",
	"dash",
	"ksh",
	"mksh",
	"tcsh",
	"csh",
	"nu",
	"pwsh",
	"powershell",
	"cmd",
	"xonsh",
	"elvish",
	"oil",
	"osh",
	"ysh",
	"yash",
	"ion",
	"murex",
];

/// The program a pane runs: a cataloged application or its family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Program {
	/// The shell at its prompt.
	Shell,
	/// Vim and Neovim.
	Vim,
	/// Helix (`hx`).
	Helix,
	/// Emacs.
	Emacs,
	/// Another editor: nano, micro, kakoune.
	Editor,
	/// btop.
	Btop,
	/// htop.
	Htop,
	/// top.
	Top,
	/// Another system monitor: glances, bottom, k9s.
	Monitor,
	/// git, gh, tig.
	Git,
	/// lazygit, gitui.
	Lazygit,
	/// Claude Code.
	Claude,
	/// Codex.
	Codex,
	/// omp.
	Omp,
	/// Hermes Agent (its Tern frontend says `hello` as `hermes`).
	Hermes,
	/// Gemini CLI.
	Gemini,
	/// GitHub Copilot CLI.
	Copilot,
	/// Cursor's agent CLI.
	CursorAgent,
	/// opencode.
	Opencode,
	/// Google Antigravity's CLI (`agy`).
	Antigravity,
	/// Another coding agent: aider, amp, goose.
	Agent,
	/// Cargo.
	Cargo,
	/// Node and its package managers: node, npm, pnpm, yarn, vite.
	Node,
	/// Bun.
	Bun,
	/// Deno.
	Deno,
	/// Python, pip, uv.
	Python,
	/// Ruby, gem, bundler, rake.
	Ruby,
	/// Java and the JVM's tools: java, javac, kotlin.
	Java,
	/// Docker, Podman, compose.
	Docker,
	/// Go.
	Go,
	/// Lua.
	Lua,
	/// PHP and Composer.
	Php,
	/// Elixir and its REPL, iex.
	Elixir,
	/// Haskell: ghc, ghci, stack, cabal.
	Haskell,
	/// Swift.
	Swift,
	/// Zig.
	Zig,
	/// Julia.
	Julia,
	/// Kubernetes: kubectl, helm, minikube.
	Kubernetes,
	/// Terraform and its open fork, `tofu`.
	Terraform,
	/// Nix.
	Nix,
	/// A system package manager: brew, apt, pacman.
	Packages,
	/// A terminal multiplexer: tmux, zellij, screen.
	Tmux,
	/// make and just.
	Make,
	/// Another build or dev server: gradle, cmake, bazel.
	Build,
	/// A remote login: ssh, mosh, et.
	Ssh,
	/// A pager or manual: less, man, bat.
	Pager,
	/// A database shell: psql, sqlite3, redis-cli.
	Database,
	/// Anything else.
	Other,
	/// A file block, by what its file is.
	File {
		/// What the file is: its tile and its label.
		glyph: FileGlyph,
		/// Its one-color icon ([`FileBlock::icon`](crate::session::file::FileBlock::icon)).
		icon:  Icon,
	},
	/// A screen block: its host's display.
	Screen,
	/// A board block: its task file as a board or a list.
	Board,
	/// A Carly block: the conversation with Carly.
	Carly,
	/// A Workplane: the plane its agents lie on.
	Workplane,
	/// A GitHub block, by the kind of page it shows.
	GitHub(crate::github::Page),
}

impl Program {
	/// The program pane `pane` runs: a file block's file, else the program
	/// speaking the surface protocol by the name its `hello` gave (omp,
	/// even when this window attached after it started and never saw its
	/// command line), an unknown name whose live surface is a chat
	/// ([`stencil_term::Surface::chat`]) being an agent, else its program
	/// status report's inherited app, else its command line's, else its
	/// title's (an unknown command may still title itself), else the shell's.
	pub fn of(pane: &Pane) -> Self {
		if let Some(block) = pane.file() {
			return Self::File { glyph: block.glyph(), icon: block.icon() };
		}
		if pane.procs().is_some() {
			return Self::Monitor;
		}
		if pane.git().is_some() {
			return Self::Git;
		}
		if pane.sqlite().is_some() {
			return Self::Database;
		}
		if pane.notebook().is_some() {
			return Self::Python;
		}
		if pane.board().is_some() {
			return Self::Board;
		}
		if pane.screen().is_some() {
			return Self::Screen;
		}
		if pane.is_carly() {
			return Self::Carly;
		}
		if pane.is_workplane() {
			return Self::Workplane;
		}
		if let Some(block) = pane.github() {
			return Self::GitHub(block.target.page());
		}
		let live = pane.term.is_some();
		let (app, live_chat) = pane.with_screen_summary(|s| {
			let name = s.app.filter(|_| live).or(s.status_app);
			let program = name.map(|app| {
				if app.bytes().any(|b| b.is_ascii_uppercase() || !b.is_ascii()) {
					Self::named(&app.to_lowercase())
				} else {
					Self::named(app)
				}
			});
			(program, live && s.live_chat)
		});
		if let Some(program) = app.filter(|&p| p != Self::Other) {
			return program;
		}
		if app == Some(Self::Other) && live_chat {
			return Self::Agent;
		}
		let running = pane
			.commands
			.running
			.as_ref()
			.map(|r| r.line.trim())
			.filter(|l| !l.is_empty());
		if let Some(line) = running {
			let program = Self::of_line(line);
			if program != Self::Other {
				return program;
			}
		}
		let titled = pane
			.title()
			.map_or(Self::Other, |title| Self::of_line(&title));
		match titled {
			Self::Other if pane.commands.running.is_some() => Self::Other,
			Self::Other => Self::Shell,
			program => program,
		}
	}

	/// The program a process runs, from its name and arguments: a runtime
	/// running a known tool's script names the tool (`node …/bin/claude`,
	/// `bun …/omp/cli.ts`, omp's `__omp_*` workers), else its name.
	pub fn of_process(name: &str, cmd: &[String]) -> Self {
		let named = Self::named(&base(name).to_lowercase());
		if !matches!(named, Self::Node | Self::Bun | Self::Deno | Self::Python | Self::Other) {
			return named;
		}
		for arg in cmd.iter().skip(1).take(6) {
			let lower = arg.to_lowercase();
			if lower.starts_with("__omp") || lower.contains("/omp/") || lower.contains("\\omp\\") {
				return Self::Omp;
			}
			if lower.starts_with('-') {
				continue;
			}
			let script = base(&lower);
			let stem = script.split('.').next().unwrap_or(script);
			let tool = Self::named(stem);
			if !matches!(tool, Self::Other | Self::Node | Self::Bun | Self::Deno | Self::Python) {
				return tool;
			}
		}
		named
	}

	/// Whether Copy must stay local: these programs can bind Super+C to
	/// something else (Neovim deletes its selection), or hide the real
	/// foreground program behind a remote login or multiplexer.
	pub(crate) fn blocks_copy_forwarding(pane: &Pane) -> bool {
		let blocked = |program| {
			matches!(
				program,
				Self::Vim
					| Self::Helix
					| Self::Emacs
					| Self::Editor
					| Self::Btop
					| Self::Htop
					| Self::Top
					| Self::Monitor
					| Self::Git
					| Self::Lazygit
					| Self::Pager
					| Self::Ssh
					| Self::Tmux
			)
		};
		let program = Self::of(pane);
		program == Self::Shell
			|| blocked(program)
			|| pane.commands.running.as_ref().is_some_and(|run| {
				// Look through launchers, but not at arguments to a known agent.
				words(&run.line)
					.into_iter()
					.map(|mut word| {
						word.make_ascii_lowercase();
						Self::named(base(&word))
					})
					.take_while(|program| !program.is_agent_cli())
					.any(blocked)
			})
	}

	/// Whether this catalog entry names an agent executable.
	const fn is_agent_cli(self) -> bool {
		matches!(
			self,
			Self::Claude
				| Self::Codex
				| Self::Omp
				| Self::Hermes
				| Self::Gemini
				| Self::Copilot
				| Self::CursorAgent
				| Self::Opencode
				| Self::Antigravity
				| Self::Agent
		)
	}

	/// An agent whose surface speaks omp's chat vocabulary, so Tern can read
	/// its transcript and prompt it (`cx.agents`): omp and Hermes.
	pub const fn is_chat_agent(self) -> bool {
		matches!(self, Self::Omp | Self::Hermes)
	}

	/// Whether pane `pane`'s terminal runs a coding agent, whose prompt takes
	/// whole sentences: a phone keyboard may suggest and correct words there.
	///
	/// By the program in front of it, which its daemon names
	/// ([`Pane::front_program`]): an alias or a script that `exec`s the agent
	/// counts, a script that waits for it stays in front itself. A status
	/// report tells only where that names nothing: before the daemon
	/// answered, when the command that runs tells too, and for a program Tern
	/// doesn't know or one that shows another machine's or session's (ssh,
	/// tmux). A report stays while the agent's editor or another program is
	/// in front. Titles and arguments mention agents where keys are commands
	/// (`vim CLAUDE.md`).
	pub fn prompts_in_prose(pane: &Pane) -> bool {
		if pane.term.is_none() || pane.rests() {
			return false;
		}
		let reported = || {
			pane.with_screen_summary(|s| {
				s.status_app
					.is_some_and(|app| Self::named(&app.to_lowercase()).is_agent_cli())
			})
		};
		match pane.front_program() {
			Some(Self::Ssh | Self::Tmux | Self::Other) => reported(),
			Some(front) => front.is_agent_cli(),
			None => {
				reported()
					|| pane
						.commands
						.running
						.as_ref()
						.is_some_and(|r| Self::runs_agent(&r.line))
			},
		}
	}

	/// The program a terminal's foreground process runs: the process by its
	/// own name (a script goes by its file's) or the one it gave itself, else
	/// the script its runtime or shell runs (`node …/bin/gemini`; macOS names
	/// a `#!/bin/sh` script's process after the shell, `/bin/sh …/claude`).
	/// Unlike [`Program::of_process`] no other argument counts: `grep -r x
	/// claude` is no agent, nor is the text of a shell's `-c`.
	pub fn of_front(name: &str, argv: &[String]) -> Self {
		let of = |word: &str| Self::named(&base(word).to_lowercase());
		let known = |p: &Self| *p != Self::Other;
		let runtime =
			|p: &Self| matches!(p, Self::Node | Self::Bun | Self::Deno | Self::Python | Self::Shell);
		let own =
			[Some(name), argv.first().map(String::as_str)].map(|word| word.map_or(Self::Other, of));
		if let Some(own) = own.into_iter().find(|p| known(p) && !runtime(p)) {
			return own;
		}
		let Some(own) = own.into_iter().find(runtime) else {
			return Self::Other;
		};
		let runs_text =
			|arg: &String| arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c');
		if own == Self::Shell
			&& argv
				.iter()
				.skip(1)
				.take_while(|arg| arg.starts_with('-'))
				.any(runs_text)
		{
			return own;
		}
		argv
			.iter()
			.skip(1)
			.find(|arg| !arg.starts_with('-'))
			.map(|script| {
				let script = base(script);
				of(script.split('.').next().unwrap_or(script))
			})
			.filter(known)
			.unwrap_or(own)
	}

	/// Whether command line `line`'s own command is a coding agent's CLI.
	fn runs_agent(line: &str) -> bool {
		let words = words(line);
		display_command(words.iter().map(String::as_str))
			.is_some_and(|name| Self::named(&base(name).to_lowercase()).is_agent_cli())
	}

	/// Its full-color app icon (`tile-*`): an app's own, else its family's;
	/// anything else the generic executable's.
	pub const fn icon(self) -> Icon {
		match self {
			Self::Shell => Icon::TileShell,
			Self::Vim => Icon::TileVim,
			Self::Helix => Icon::TileHelix,
			Self::Emacs => Icon::TileEmacs,
			Self::Editor => Icon::TileEditor,
			Self::Btop => Icon::TileBtop,
			Self::Htop => Icon::TileHtop,
			Self::Top => Icon::TileTop,
			Self::Monitor => Icon::TileMonitor,
			Self::Git => Icon::TileGit,
			Self::Lazygit => Icon::TileLazygit,
			Self::Claude => Icon::TileClaude,
			Self::Codex => Icon::TileCodex,
			Self::Omp => Icon::TileOmp,
			Self::Hermes => Icon::TileHermes,
			Self::Gemini => Icon::TileGemini,
			Self::Copilot => Icon::TileCopilot,
			Self::CursorAgent => Icon::TileCursorAgent,
			Self::Opencode => Icon::TileOpencode,
			Self::Antigravity => Icon::TileAntigravity,
			Self::Agent => Icon::TileAgent,
			Self::Cargo => Icon::TileCargo,
			Self::Node => Icon::TileNode,
			Self::Bun => Icon::TileBun,
			Self::Deno => Icon::TileDeno,
			Self::Python => Icon::TilePython,
			Self::Ruby => Icon::TileRuby,
			Self::Java => Icon::TileJava,
			Self::Docker => Icon::TileDocker,
			Self::Go => Icon::TileGo,
			Self::Lua => Icon::TileLua,
			Self::Php => Icon::TilePhp,
			Self::Elixir => Icon::TileElixir,
			Self::Haskell => Icon::TileHaskell,
			Self::Swift => Icon::TileSwift,
			Self::Zig => Icon::TileZig,
			Self::Julia => Icon::TileJulia,
			Self::Kubernetes => Icon::TileKubernetes,
			Self::Terraform => Icon::TileTerraform,
			Self::Nix => Icon::TileNix,
			Self::Packages => Icon::TilePackages,
			Self::Tmux => Icon::TileTmux,
			Self::Make => Icon::TileMake,
			Self::Build => Icon::TileBuild,
			Self::Ssh => Icon::TileSsh,
			Self::Pager => Icon::TilePager,
			Self::Database => Icon::TileDatabase,
			Self::Other => Icon::TileExec,
			Self::File { glyph, .. } => glyph.tile(),
			Self::Screen => Icon::TileScreen,
			Self::Board => Icon::TileBoard,
			Self::Carly => Icon::TileCarly,
			Self::Workplane => Icon::TileWorkplane,
			Self::GitHub(_) => Icon::TileGithub,
		}
	}

	/// Its monochrome symbol (`app-*` and the line icons, drawn in
	/// `currentColor`): what a text-only tab shows for it beside text, where
	/// [`Program::icon`]'s full-color tile would stand out of the line.
	pub const fn glyph(self) -> Icon {
		match self {
			Self::Shell | Self::Other => Icon::Terminal,
			Self::Vim => Icon::AppVim,
			Self::Helix => Icon::AppHelix,
			Self::Emacs => Icon::AppEmacs,
			Self::Editor => Icon::Pen,
			Self::Btop => Icon::AppBtop,
			Self::Htop => Icon::AppHtop,
			Self::Top | Self::Monitor => Icon::Activity,
			Self::Git | Self::Lazygit => Icon::Branch,
			Self::Claude => Icon::AppClaude,
			Self::Codex => Icon::AppCodex,
			Self::Omp => Icon::AppOmp,
			Self::Hermes => Icon::AppHermes,
			Self::Gemini => Icon::MiGeminiAi,
			Self::Copilot => Icon::MiCopilot,
			Self::CursorAgent => Icon::MiCursor,
			Self::Opencode => Icon::ProviderOpencode,
			Self::Antigravity | Self::Agent => Icon::Sparkle,
			Self::Cargo => Icon::AppRust,
			Self::Node => Icon::AppNode,
			Self::Bun => Icon::AppBun,
			Self::Deno => Icon::AppDeno,
			Self::Python => Icon::AppPython,
			Self::Ruby => Icon::AppRuby,
			Self::Java => Icon::AppJava,
			Self::Docker => Icon::AppDocker,
			Self::Go => Icon::AppGo,
			Self::Lua => Icon::MiLua,
			Self::Php => Icon::MiPhp,
			Self::Elixir => Icon::MiElixir,
			Self::Haskell => Icon::MiHaskell,
			Self::Swift => Icon::MiSwift,
			Self::Zig => Icon::MiZig,
			Self::Julia => Icon::MiJulia,
			Self::Kubernetes => Icon::MiKubernetes,
			Self::Terraform => Icon::MiTerraform,
			Self::Nix => Icon::MiNix,
			Self::Packages => Icon::Box,
			Self::Tmux => Icon::Columns,
			Self::Make | Self::Build => Icon::AppHammer,
			Self::Ssh => Icon::Server,
			Self::Pager => Icon::Doc,
			Self::Database => Icon::Database,
			Self::File { icon, .. } => icon,
			Self::Screen => Icon::Monitor,
			Self::Board => Icon::Kanban,
			Self::Carly => Icon::Message,
			Self::Workplane => Icon::Diagram,
			Self::GitHub(page) => match page {
				crate::github::Page::Pulls | crate::github::Page::Pull => Icon::PullRequest,
				crate::github::Page::Issues | crate::github::Page::Issue => Icon::Issue,
				crate::github::Page::Runs | crate::github::Page::Run => Icon::Workflow,
			},
		}
	}

	/// Whether command line `line` starts a chat agent's chat (omp, Hermes):
	/// the agent alone or with a flag first (`omp -c`), never a subcommand
	/// (`omp commit`) that may read its input without ever drawing a surface.
	pub fn launches_chat(line: &str) -> bool {
		let words = words(line);
		let Some((program, args)) = words.split_first() else {
			return false;
		};
		Self::named(&base(program).to_lowercase()).is_chat_agent()
			&& args.first().is_none_or(|arg| arg.starts_with('-'))
	}

	/// The program a command line or title names.
	pub fn of_line(line: &str) -> Self {
		let line = strip_login(line);
		// Titles like `✳ Claude Code` name the agent past a status glyph.
		let lower = line.to_lowercase();
		if lower.contains("claude") {
			return Self::Claude;
		}
		if lower.contains("codex") {
			return Self::Codex;
		}
		let words = words(line);
		display_command(words.iter().map(String::as_str))
			.map_or(Self::Other, |name| Self::named(&base(name).to_lowercase()))
	}

	/// The program called `name` (lowercase, no directories); process
	/// blocks name their rows' programs with it.
	pub fn named(name: &str) -> Self {
		let name = strip_exe(name);
		match name {
			n if SHELLS.contains(&n.trim_start_matches('-')) => Self::Shell,
			"nvim" | "vim" | "vi" | "gvim" | "neovim" | "lvim" | "vimdiff" | "nvimdiff" => Self::Vim,
			"hx" | "helix" => Self::Helix,
			"emacs" | "emacsclient" => Self::Emacs,
			"nano" | "micro" | "kak" | "kakoune" | "ed" | "pico" | "vis" | "mg" | "jed" | "joe"
			| "ne" | "mcedit" | "dte" | "zed" | "code" | "cursor" | "subl" | "windsurf" => Self::Editor,
			"btop" | "bpytop" => Self::Btop,
			"htop" => Self::Htop,
			"top" | "atop" => Self::Top,
			"gtop" | "btm" | "bottom" | "glances" | "nvtop" | "k9s" | "iotop" | "bandwhich"
			| "zenith" | "ytop" | "gotop" | "vtop" | "nmon" | "bmon" | "nload" | "iftop"
			| "nethogs" | "ctop" | "s-tui" | "asitop" | "macmon" | "mactop" => Self::Monitor,
			"git" | "gh" | "tig" | "jj" | "glab" | "hub" | "git-lfs" => Self::Git,
			"lazygit" | "gitui" | "lazyjj" | "gitu" => Self::Lazygit,
			"claude" => Self::Claude,
			"codex" => Self::Codex,
			"omp" => Self::Omp,
			"hermes" => Self::Hermes,
			"gemini" => Self::Gemini,
			"copilot" => Self::Copilot,
			"cursor-agent" => Self::CursorAgent,
			"opencode" => Self::Opencode,
			"agy" | "antigravity" => Self::Antigravity,
			"aider" | "amp" | "goose" | "qwen" | "crush" | "droid" | "auggie" | "plandex" => {
				Self::Agent
			},
			"cargo" | "rustc" | "cango" | "bacon" | "rust-analyzer" | "rustup" | "rustfmt"
			| "rustdoc" | "clippy-driver" => Self::Cargo,
			"node" | "npm" | "npx" | "pnpm" | "yarn" | "vite" | "next" | "nx" | "turbo" | "tsx"
			| "tsserver" | "ts-node" | "nodemon" | "pm2" | "vitest" | "jest" | "webpack"
			| "esbuild" | "corepack" | "volta" | "fnm" => Self::Node,
			"bun" | "bunx" => Self::Bun,
			"deno" => Self::Deno,
			n if n == "python" || n.starts_with("python3") => Self::Python,
			"ipython" | "pip" | "pip3" | "uv" | "uvicorn" | "gunicorn" | "jupyter" | "uvx"
			| "pipx" | "poetry" | "pdm" | "hatch" | "conda" | "mamba" | "micromamba" | "pyenv"
			| "pytest" | "bpython" | "ptpython" | "ruff" | "mypy" | "marimo" | "streamlit"
			| "flask" | "django-admin" => Self::Python,
			"ruby" | "irb" | "gem" | "bundle" | "bundler" | "rake" | "puma" | "rspec" | "rubocop"
			| "pry" | "sidekiq" | "rbenv" => Self::Ruby,
			"java" | "javac" | "kotlin" | "jshell" | "kotlinc" | "jbang" | "jdb" | "scala" | "sbt"
			| "clojure" | "clj" | "lein" | "groovy" => Self::Java,
			"docker" | "podman" | "docker-compose" | "lazydocker" | "colima" | "nerdctl"
			| "buildah" | "skopeo" | "orb" | "orbctl" | "limactl" | "dive" => Self::Docker,
			"go" | "air" | "gopls" | "dlv" | "golangci-lint" | "goreleaser" => Self::Go,
			"lua" | "luajit" | "luarocks" | "luau" | "lua5.1" | "lua5.3" | "lua5.4" => Self::Lua,
			"php" | "composer" | "artisan" | "psysh" | "phpunit" | "php-fpm" => Self::Php,
			"elixir" | "iex" | "elixirc" => Self::Elixir,
			"ghc" | "ghci" | "runghc" | "runhaskell" | "stack" | "cabal" | "ghcup" => Self::Haskell,
			"swift" | "swiftc" | "swift-frontend" | "sourcekit-lsp" => Self::Swift,
			"zig" | "zls" => Self::Zig,
			"julia" => Self::Julia,
			"kubectl" | "kubectx" | "kubens" | "kubie" | "helm" | "minikube" | "kind" | "k3d"
			| "kustomize" | "stern" | "oc" => Self::Kubernetes,
			"terraform" | "tofu" | "terragrunt" => Self::Terraform,
			"nix" | "nix-shell" | "nix-build" | "nix-env" | "nixos-rebuild" | "darwin-rebuild"
			| "home-manager" | "devenv" => Self::Nix,
			"brew" | "apt" | "apt-get" | "aptitude" | "nala" | "dnf" | "yum" | "pacman" | "yay"
			| "paru" | "zypper" | "apk" | "port" | "emerge" | "xbps-install" | "flatpak" | "snap"
			| "winget" | "scoop" | "choco" | "mise" | "asdf" => Self::Packages,
			"tmux" | "zellij" | "screen" | "byobu" => Self::Tmux,
			"make" | "gmake" | "bmake" | "just" => Self::Make,
			"gradle" | "mvn" | "cmake" | "ninja" | "bazel" | "rails" | "mix" | "watchexec"
			| "bazelisk" | "buck2" | "meson" | "scons" | "xcodebuild" | "dotnet" | "msbuild"
			| "earthly" | "tilt" | "skaffold" | "tox" | "nox" => Self::Build,
			"ssh" | "mosh" | "et" | "sftp" | "telnet" | "tailscale" | "autossh" | "mosh-client"
			| "tsh" => Self::Ssh,
			"less" | "more" | "most" | "man" | "bat" | "tldr" | "info" | "glow" | "moar" | "ov"
			| "lnav" => Self::Pager,
			"psql" | "pgcli" | "mysql" | "sqlite3" | "redis-cli" | "mongosh" | "duckdb" | "usql"
			| "postgres" | "mysqld" | "redis-server" | "mongod" | "mariadb" | "mariadbd" | "mycli"
			| "litecli" | "clickhouse" | "clickhouse-client" | "sqlcmd" | "cockroach"
			| "valkey-cli" | "valkey-server" | "cqlsh" | "influx" | "turso" | "harlequin"
			| "lazysql" | "rainfrog" => Self::Database,
			_ => Self::Other,
		}
	}

	/// What it is called (tooltips, `state`).
	pub const fn label(self) -> &'static str {
		match self {
			Self::Shell => "Shell",
			Self::Vim => "Vim",
			Self::Helix => "Helix",
			Self::Emacs => "Emacs",
			Self::Editor => "Editor",
			Self::Btop => "btop",
			Self::Htop => "htop",
			Self::Top => "top",
			Self::Monitor => "Monitor",
			Self::Git => "Git",
			Self::Lazygit => "lazygit",
			Self::Claude => "Claude Code",
			Self::Codex => "Codex",
			Self::Omp => "omp",
			Self::Hermes => "Hermes",
			Self::Gemini => "Gemini CLI",
			Self::Copilot => "Copilot",
			Self::CursorAgent => "Cursor Agent",
			Self::Opencode => "opencode",
			Self::Antigravity => "Antigravity",
			Self::Agent => "Agent",
			Self::Cargo => "Cargo",
			Self::Node => "Node",
			Self::Bun => "Bun",
			Self::Deno => "Deno",
			Self::Python => "Python",
			Self::Ruby => "Ruby",
			Self::Java => "Java",
			Self::Docker => "Docker",
			Self::Go => "Go",
			Self::Lua => "Lua",
			Self::Php => "PHP",
			Self::Elixir => "Elixir",
			Self::Haskell => "Haskell",
			Self::Swift => "Swift",
			Self::Zig => "Zig",
			Self::Julia => "Julia",
			Self::Kubernetes => "Kubernetes",
			Self::Terraform => "Terraform",
			Self::Nix => "Nix",
			Self::Packages => "Packages",
			Self::Tmux => "tmux",
			Self::Make => "make",
			Self::Build => "Build",
			Self::Ssh => "SSH",
			Self::Pager => "Pager",
			Self::Database => "Database",
			Self::Other => "Program",
			Self::File { glyph, .. } => glyph.label(),
			Self::Screen => "Screen",
			Self::Board => "Board",
			Self::Carly => "Carly",
			Self::Workplane => "Workplane",
			Self::GitHub(_) => "GitHub",
		}
	}

	/// Its stable key: lowercase, the same whatever the catalog renames.
	/// Its icons carry it as `data-program` (`view::deck`) and
	/// [`chosen_icon`] matches it.
	pub const fn key(self) -> &'static str {
		match self {
			Self::Shell => "shell",
			Self::Vim => "vim",
			Self::Helix => "helix",
			Self::Emacs => "emacs",
			Self::Editor => "editor",
			Self::Btop => "btop",
			Self::Htop => "htop",
			Self::Top => "top",
			Self::Monitor => "monitor",
			Self::Git => "git",
			Self::Lazygit => "lazygit",
			Self::Claude => "claude",
			Self::Codex => "codex",
			Self::Omp => "omp",
			Self::Hermes => "hermes",
			Self::Gemini => "gemini",
			Self::Copilot => "copilot",
			Self::CursorAgent => "cursor-agent",
			Self::Opencode => "opencode",
			Self::Antigravity => "antigravity",
			Self::Agent => "agent",
			Self::Cargo => "cargo",
			Self::Node => "node",
			Self::Bun => "bun",
			Self::Deno => "deno",
			Self::Python => "python",
			Self::Ruby => "ruby",
			Self::Java => "java",
			Self::Docker => "docker",
			Self::Go => "go",
			Self::Lua => "lua",
			Self::Php => "php",
			Self::Elixir => "elixir",
			Self::Haskell => "haskell",
			Self::Swift => "swift",
			Self::Zig => "zig",
			Self::Julia => "julia",
			Self::Kubernetes => "kubernetes",
			Self::Terraform => "terraform",
			Self::Nix => "nix",
			Self::Packages => "packages",
			Self::Tmux => "tmux",
			Self::Make => "make",
			Self::Build => "build",
			Self::Ssh => "ssh",
			Self::Pager => "pager",
			Self::Database => "database",
			Self::Other => "other",
			Self::File { .. } => "file",
			Self::Screen => "screen",
			Self::Board => "board",
			Self::Carly => "carly",
			Self::Workplane => "workplane",
			Self::GitHub(_) => "github",
		}
	}
}

/// The icon chosen for `program`, run as `command`, over its own
/// ([`Program::icon`], [`Program::glyph`]).
///
/// `command` is the command's name (`TabInfo.program`; `None` outside a
/// terminal). A plugin's icon (`tern.chrome.program_icon`, `plugins` in
/// registration order) comes first, else the `program_icons` setting's
/// (`setting`: key, icon name). Within each, the command's name wins over
/// the program's key ([`Program::key`]); keys match ignoring ASCII case, and
/// a setting naming no icon is passed over.
pub fn chosen_icon(
	plugins: &[(String, Icon)],
	setting: &BTreeMap<String, String>,
	program: Program,
	command: Option<&str>,
) -> Option<Icon> {
	let keys = || command.into_iter().chain([program.key()]);
	let plugin = keys().find_map(|key| {
		plugins
			.iter()
			.find(|(k, _)| k.eq_ignore_ascii_case(key))
			.map(|&(_, icon)| icon)
	});
	plugin.or_else(|| {
		keys().find_map(|key| {
			setting
				.iter()
				.find(|(k, _)| k.eq_ignore_ascii_case(key))
				.and_then(|(_, name)| tern_surface::icons::named(name.trim()))
		})
	})
}

/// `tern plain` replaces itself with its argument. Only unwrap it for
/// display, never when deciding to launch a chat or restore a command.
pub(crate) fn display_command<'a>(mut words: impl Iterator<Item = &'a str>) -> Option<&'a str> {
	let command = words.next()?;
	if matches!(base(command), "tern" | "tern.exe")
		&& words.next() == Some("plain")
		&& let Some(program) = words.next()
		&& !matches!(program, "-h" | "--help")
	{
		return Some(program);
	}
	Some(command)
}

/// `word` without directories.
fn base(word: &str) -> &str {
	word.rsplit(['/', '\\']).next().unwrap_or(word)
}

/// `name` (lowercase, no directories) without a Windows executable suffix.
pub(crate) fn strip_exe(name: &str) -> &str {
	for suffix in [".exe", ".cmd", ".bat"] {
		if let Some(stem) = name.strip_suffix(suffix)
			&& !stem.is_empty()
		{
			return stem;
		}
	}
	name
}

/// `line` without a shell title's `user@host:` prefix.
fn strip_login(line: &str) -> &str {
	match line.split_once(':') {
		Some((prefix, rest)) if prefix.contains('@') && !prefix.contains(char::is_whitespace) => {
			rest.trim()
		},
		_ => line.trim(),
	}
}

/// Whether `word` starts with a Windows drive prefix (`C:`, `C:\...`,
/// `C:/...`).
const fn is_windows_drive(word: &str) -> bool {
	let b = word.as_bytes();
	b.len() >= 2
		&& b[0].is_ascii_alphabetic()
		&& b[1] == b':'
		&& (b.len() == 2 || matches!(b[2], b'\\' | b'/'))
}

/// Whether `word` reads as a path.
fn is_path(word: &str) -> bool {
	word.contains('/') || word.starts_with('~') || is_windows_drive(word)
}

/// The last component of path `word` (`~` for home, `/` for the root, `C:\`
/// for a drive root). Only a drive path splits at `\`: elsewhere it is text
/// (`rg '\bfoo\b'`).
fn last_component(word: &str) -> String {
	if is_windows_drive(word) {
		let trimmed = word.trim_end_matches(['/', '\\']);
		return if trimmed.len() == 2 {
			word.get(..3).unwrap_or(word).to_owned()
		} else {
			base(trimmed).to_owned()
		};
	}
	let trimmed = word.trim_end_matches('/');
	if trimmed.is_empty() {
		return String::from("/");
	}
	if trimmed == "~" {
		return String::from("~");
	}
	Path::new(trimmed)
		.file_name()
		.map_or_else(|| trimmed.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// A short clean name for pane `pane` (Tidy tab title).
///
/// Its command line
/// or title without `user@host:`, paths down to their last component, the
/// program and its first argument (`nvim notes.md`, `cargo run`,
/// `Claude Code`); a shell or a bare path names the directory. A chat's
/// title is a phrase, not a command line: it stays whole.
pub fn tidy(pane: &Pane) -> String {
	if (pane.shows_chat() || pane.omp_asleep())
		&& let Some(title) = pane.title()
	{
		return title.into_owned();
	}
	let source = pane
		.commands
		.running
		.as_ref()
		.map(|r| r.line.trim())
		.filter(|l| !l.is_empty())
		.or_else(|| Some(pane.title.trim()).filter(|t| !t.is_empty()));
	let label =
		source.map_or_else(|| dir_name(&pane.dir.path), |text| tidy_text(text, &pane.dir.path));
	ellipsize(&label)
}

/// Title `title` without the status glyphs a program heads it with, trimmed:
/// a spinner's frame (`⠋`, `◐`) or an agent's star (`✳ Claude Code`). Empty
/// when it is nothing else.
pub fn past_glyph(title: &str) -> &str {
	title.trim_end().trim_start_matches(|c: char| {
		c.is_whitespace()
			|| matches!(c, '\u{2800}'..='\u{28ff}' | '\u{2722}'..='\u{274b}' | '◐'..='◓' | '\u{fe0f}')
	})
}

/// [`tidy`] of a command line or title, in `cwd`.
fn tidy_text(text: &str, cwd: &Path) -> String {
	let text = strip_login(text);
	let words = words(text);
	let Some(first) = words.first().map(String::as_str) else {
		return dir_name(cwd);
	};
	let program = base(first);
	let shell = Program::named(&program.to_lowercase()) == Program::Shell;
	// A Windows console starts out titled with its shell's path.
	if words.len() == 1 && is_path(first) && !(shell && is_windows_drive(first)) {
		return last_component(first);
	}
	if shell {
		return dir_name(cwd);
	}
	match words.iter().skip(1).find(|w| !w.starts_with('-')) {
		Some(arg) if is_path(arg) => format!("{program} {}", last_component(arg)),
		Some(arg) => format!("{program} {arg}"),
		None => program.to_owned(),
	}
}

/// `label` cut to [`TIDY_MAX`] chars with a trailing `…`.
fn ellipsize(label: &str) -> String {
	if label.chars().count() <= TIDY_MAX {
		return label.to_owned();
	}
	let mut out: String = label.chars().take(TIDY_MAX - 1).collect();
	out.push('…');
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_an_agent_alone_or_with_flags_first_launches_a_chat() {
		assert!(Program::launches_chat("omp"));
		assert!(Program::launches_chat("HOME=/tmp ~/.bun/bin/omp --no-session"));
		assert!(Program::launches_chat("hermes -c"));
		assert!(!Program::launches_chat("omp commit"), "a subcommand");
		assert!(!Program::launches_chat("claude"), "no surface to wait for");
		assert!(!Program::launches_chat(""));
	}

	/// Suggestions hold words back, which only an agent's prompt can take:
	/// a file named after one is still edited with keys.
	#[test]
	fn only_an_agents_own_command_takes_prose() {
		for line in ["claude", "claude --resume", "FOO=1 ~/.local/bin/claude -c", "codex", "aider"] {
			assert!(Program::runs_agent(line), "{line}");
		}
		for line in
			["vim CLAUDE.md", "less codex.log", "ssh claude-box", "tmux", "zsh", "sudo -s", ""]
		{
			assert!(!Program::runs_agent(line), "{line}");
		}
	}

	/// The process in front names the agent whoever started it, and a file
	/// or folder named after one is no agent.
	#[test]
	fn the_process_in_front_is_named_by_itself_or_its_script() {
		let front = |name: &str, argv: &[&str]| {
			let argv: Vec<String> = argv.iter().map(|&arg| arg.to_owned()).collect();
			Program::of_front(name, &argv)
		};
		assert_eq!(front("claude", &["claude", "--resume", "1"]), Program::Claude);
		assert_eq!(front("2.1.353", &["claude"]), Program::Claude, "a versioned executable");
		assert_eq!(front("codex.exe", &[]), Program::Codex, "Windows tells only the name");
		assert_eq!(
			front("node", &["node", "--no-warnings", "/usr/bin/gemini", "vim"]),
			Program::Gemini
		);
		assert_eq!(front("python3", &["python3", "-m", "aider"]), Program::Agent);
		assert_eq!(
			front("bash", &["/bin/sh", "/home/me/bin/claude", "--resume"]),
			Program::Claude,
			"macOS names a script's process after its shell"
		);
		assert_eq!(front("node", &["claude"]), Program::Claude, "a runtime under the agent's name");
		assert_eq!(
			front("node", &["/home/me/.local/bin/cursor-agent", "/opt/x/index.js"]),
			Program::CursorAgent
		);
		for (name, argv) in [
			("work", &["/bin/bash", "/home/me/bin/work", "claude"][..]),
			("bash", &["-bash"]),
			("bash", &["bash", "-lc", "claude"]),
			("bash", &["/bin/sh", "/home/me/bin/work", "claude"]),
			("vim", &["vim", "CLAUDE.md"]),
			("grep", &["grep", "-r", "x", "claude"]),
			("node", &["node", "server.js", "claude"]),
			("ssh", &["ssh", "claude"]),
		] {
			assert!(!front(name, argv).is_agent_cli(), "{argv:?}");
		}
	}

	#[test]
	fn command_lines_and_titles_name_their_program() {
		assert_eq!(Program::of_line("nvim src/main.rs"), Program::Vim);
		assert_eq!(Program::of_line("sudo btop"), Program::Btop);
		assert_eq!(Program::of_line("RUST_LOG=debug cargo run -p tern"), Program::Cargo);
		assert_eq!(Program::of_line("/opt/homebrew/bin/lazygit"), Program::Lazygit);
		assert_eq!(Program::of_line("✳ Claude Code"), Program::Claude);
		assert_eq!(Program::of_line("npx codex --full-auto"), Program::Codex);
		assert_eq!(Program::of_line("sudo -E nano /etc/hosts"), Program::Editor);
		assert_eq!(Program::of_line("ssh prod-1"), Program::Ssh);
		assert_eq!(Program::of_line("can@studio:~/src"), Program::Other);
		assert_eq!(Program::of_line("-zsh"), Program::Shell);
		assert_eq!(Program::of_line("frobnicate --all"), Program::Other);
		assert_eq!(Program::of_line("emacs -nw notes.org"), Program::Emacs);
		assert_eq!(Program::of_line("kubectl get pods -A"), Program::Kubernetes);
		assert_eq!(Program::of_line("brew upgrade"), Program::Packages);
		assert_eq!(Program::of_line("tmux new -A -s work"), Program::Tmux);
		assert_eq!(Program::of_line("iex -S mix"), Program::Elixir);
		assert_eq!(Program::of_line("tofu plan"), Program::Terraform);
		assert_eq!(Program::of_line("/bin/csh"), Program::Shell);
	}

	/// A plugin's icon beats the setting's, which beats the program's own;
	/// within each, the command's name beats the program's key.
	#[test]
	fn chosen_icons_take_plugins_over_settings_over_the_catalog() {
		let setting: BTreeMap<String, String> = [
			("codex", "provider-openai"),
			("Vim", "provider:anthropic"),
			("npm", "box"),
			("node", "sparkle"),
			("cargo", "no-such-icon"),
		]
		.into_iter()
		.map(|(k, v)| (k.to_owned(), v.to_owned()))
		.collect();
		let none: &[(String, Icon)] = &[];
		let chosen = |plugins: &[(String, Icon)], program, command| {
			chosen_icon(plugins, &setting, program, command)
		};
		assert_eq!(chosen(none, Program::Codex, Some("codex")), Some(Icon::ProviderOpenai));
		assert_eq!(
			chosen(none, Program::Vim, Some("nvim")),
			Some(Icon::ProviderAnthropic),
			"by the program's key, ignoring case"
		);
		assert_eq!(chosen(none, Program::Node, Some("npm")), Some(Icon::Box), "the command first");
		assert_eq!(chosen(none, Program::Node, Some("node")), Some(Icon::Sparkle));
		assert_eq!(chosen(none, Program::Cargo, Some("cargo")), None, "an unknown icon: its own");
		assert_eq!(chosen(none, Program::Shell, None), None, "nothing chosen: its own");
		let plugins = [(String::from("codex"), Icon::Sparkle), (String::from("node"), Icon::Branch)];
		assert_eq!(chosen(&plugins, Program::Codex, Some("codex")), Some(Icon::Sparkle));
		assert_eq!(
			chosen(&plugins, Program::Node, Some("npm")),
			Some(Icon::Branch),
			"a plugin's key beats the setting's command name"
		);
		assert_eq!(chosen(&plugins, Program::Vim, Some("nvim")), Some(Icon::ProviderAnthropic));
	}

	#[test]
	fn a_runtime_running_a_known_tools_script_is_named_for_the_tool() {
		let argv = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
		let of = |name: &str, words: &[&str]| Program::of_process(name, &argv(words));
		assert_eq!(of("node", &["node", "--no-warnings", "/opt/bin/claude"]), Program::Claude);
		assert_eq!(of("bun", &["bun", "cli.ts", "__omp_worker_daemon"]), Program::Omp);
		assert_eq!(
			of("python3.14", &["python3.14", "/home/u/.local/bin/hermes", "chat"]),
			Program::Hermes
		);
		assert_eq!(of("bun", &["bun", "run", "dev"]), Program::Bun, "no tool: the runtime");
		assert_eq!(of("python3.12", &["python3.12", "-m", "http.server"]), Program::Python);
		assert_eq!(of("Google Chrome", &["/Applications/x", "--type=gpu"]), Program::Other);
		assert_eq!(of("nvim", &["nvim", "bun.lock"]), Program::Vim, "a tool keeps its own name");
		assert_eq!(of("node", &["node", "/opt/homebrew/bin/gemini"]), Program::Gemini);
	}

	#[test]
	fn agy_lines_name_antigravity_past_assignments() {
		assert_eq!(Program::of_line("agy -i hello"), Program::Antigravity);
		assert_eq!(Program::of_line("FOO=1 agy"), Program::Antigravity);
		assert_eq!(Program::of_line("tern plain agy"), Program::Antigravity);
		assert_eq!(Program::of_line("/bin/tern plain /opt/bin/antigravity"), Program::Antigravity);
		assert!(!Program::launches_chat("tern plain omp"));
		assert_eq!(Program::Antigravity.icon(), Icon::TileAntigravity);
	}

	#[test]
	fn tidy_labels_drop_logins_paths_and_flags() {
		let cwd = Path::new("/tmp/work");
		assert_eq!(tidy_text("can@studio:~/src/tern", cwd), "tern");
		assert_eq!(tidy_text("/Users/can/src/stencil/", cwd), "stencil");
		assert_eq!(tidy_text("nvim ~/src/tern/notes.md", cwd), "nvim notes.md");
		assert_eq!(tidy_text("cargo --locked run -p tern", cwd), "cargo run");
		assert_eq!(tidy_text("✳ Claude Code", cwd), "Claude Code");
		assert_eq!(tidy_text("zsh", cwd), "work");
		assert_eq!(tidy_text("btop", cwd), "btop");
		assert_eq!(tidy_text(r"C:\", cwd), r"C:\");
		assert_eq!(tidy_text(r"C:\Users\u\src\", cwd), "src");
		assert_eq!(tidy_text(r"nvim C:\src\notes.md", cwd), "nvim notes.md");
		assert_eq!(tidy_text(r"C:\Windows\System32\pwsh.exe", cwd), "work");
		assert_eq!(tidy_text(r"rg '\bfoo\b' src", cwd), r"rg \bfoo\b", "a pattern, not a path");
		assert_eq!(tidy_text("me@host:~/src/cmd", cwd), "cmd", "a directory, not a shell");
		assert_eq!(ellipsize(&"x".repeat(40)).chars().count(), TIDY_MAX);
	}

	#[test]
	fn status_glyphs_head_no_name() {
		for title in ["⠋ build", "✳ build", "✳\u{fe0f} build ", "◐ ⠙ build", "build"] {
			assert_eq!(past_glyph(title), "build", "{title}");
		}
		assert_eq!(past_glyph("~/src · main"), "~/src · main");
		assert_eq!(past_glyph("🧪 tests"), "🧪 tests");
		assert_eq!(past_glyph("⠋"), "");
	}

	#[test]
	fn windows_executables_and_paths_resolve_to_their_programs() {
		let argv = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
		let of = |name: &str, words: &[&str]| Program::of_process(name, &argv(words));

		assert_eq!(of("uv.exe", &["uv.exe"]), Program::Python);
		assert_eq!(of("uvx.exe", &["uvx.exe", "ruff"]), Program::Python);
		assert_eq!(of("pwsh.exe", &["pwsh.exe"]), Program::Shell);
		assert_eq!(of("powershell.exe", &["powershell.exe"]), Program::Shell);
		assert_eq!(of("cmd.exe", &["cmd.exe", "/k"]), Program::Shell);
		assert_eq!(of("node.exe", &["node.exe", "index.js"]), Program::Node);
		assert_eq!(of("cargo.exe", &["cargo.exe", "test"]), Program::Cargo);
		assert_eq!(of("git.exe", &["git.exe", "status"]), Program::Git);
		assert_eq!(of("antigravity.exe", &["antigravity.exe"]), Program::Antigravity);
		assert_eq!(of("python3.13.exe", &["python3.13.exe", "-m", "venv"]), Program::Python);
		assert_eq!(of("omp.exe", &["omp.exe"]), Program::Omp);
		assert_eq!(of("CLAUDE.EXE", &["CLAUDE.EXE"]), Program::Claude);

		assert_eq!(
			of("node.exe", &["node.exe", r"C:\Users\u\AppData\Roaming\npm\claude.cmd"]),
			Program::Claude
		);
		assert_eq!(of("bun.exe", &["bun.exe", r"C:\Users\u\omp\cli.ts"]), Program::Omp);
		assert_eq!(
			of("node", &["node", "/home/u/.omp/wt/feat/node_modules/.bin/vite"]),
			Program::Node
		);
		assert_eq!(
			of("node", &["node", "/home/u/.omp/wt/feat/node_modules/.bin/claude"]),
			Program::Claude
		);
		assert_eq!(
			of("node.exe", &["node.exe", r"C:\Users\u\.omp\wt\feat\hooks\lint.ts"]),
			Program::Node
		);
		assert_eq!(Program::of_line(r#""C:\Program Files\nodejs\node.exe" app.js"#), Program::Node);
		assert_eq!(Program::of_line(r"C:\Tools\nodejs\node.exe app.js"), Program::Node);
		assert!(Program::launches_chat(r"C:\Users\u\.bun\bin\omp.exe --no-session"));

		assert_eq!(Program::named(".exe"), Program::Other);
		assert_eq!(Program::named(".cmd"), Program::Other);
		assert_eq!(Program::named("foo.exe.bak"), Program::Other);
	}
}
