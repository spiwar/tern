//! Tern plugins: Luau packages that add block types and command lenses and
//! change Tern's commands, keys, routing, chrome, styling and layout.
//!
//! A plugin is a directory with a `plugin.toml` (schema 1, [`manifest`])
//! under `<config_dir>/plugins/` (or linked there by a `<name>.path` file).
//! It may declare a trusted service, a trusted legacy window extension,
//! and a restricted, content-addressed pane UI:
//!
//! - **service** (`service = "service.luau"`, or the original `host` key) runs
//!   where the machine's panes run (the session daemon, or a window without
//!   one), one worker thread per plugin: plugin blocks (panes whose program is
//!   Lua), command lenses and pane hooks.
//! - **window** (`window = "window.luau"`) runs on each window's UI thread:
//!   commands, key binds, routing of opens and links, chrome formatters, CSS
//!   and layout scripting.
//!
//! - **ui** (`[ui.<name>] entry = "ui.luau"`, any number of named entries, each
//!   with its own modules, messages, styles, slot and capability scope) runs in
//!   a separate [`replica`] per mount: a block type's pane mounts its entry
//!   (`[[blocks]] ui`, `main` by default), the window entry mounts any in the
//!   window's slots. Native clients execute it locally; browser connections
//!   receive typed deltas from private headless UI VMs. It receives service
//!   models but has no filesystem, process, network or host globals; it reaches
//!   native data only through the capabilities the user approved of its
//!   declaration ([`replica::cap`]), leased per mount.
//!
//! Either half may offer the widget bar widgets ([`widget`]): a host half's
//! render where its state lives and reach every window attached there.
//!
//! Every replica of a host's panes (other windows, iOS, the web tab) shares
//! the host's [`catalog::Catalog`]: lens claims are manifest globs, so each
//! replica opens the same lens on the same bytes ([`lens::Lenses`]) without
//! running Lua; the host's views arrive out of band.
//!
//! Installing a service or legacy window plugin means trusting it: the VM
//! sandbox (read-only libraries, a `require` confined to the plugin, time and
//! memory budgets) is for robustness, and the `tern` API ([`api`]) reaches
//! files, processes and the network. Its Luau type definitions are [`TYPES`].
//!
//! # Targets
//!
//! | modules | targets |
//! |---|---|
//! | [`catalog`], [`glob`], [`effect`], [`lens`], [`widget`]'s types, [`TYPES`] | all, including `wasm32` (the web tab has no Lua) |
//! | [`manifest`], [`sources`], [`vm`], [`api`], [`clock`], [`watch`] | not `wasm32`: desktop and iOS (window halves, always interpreted) |
//! | [`host`], [`block`], `lens::HostLens` | not `wasm32`, not iOS (Luau native code on desktop) |
//!
//! # Example
//!
//! ```
//! use tern_lens::{Invocation, command::Command};
//! use tern_plugins::catalog::{Catalog, Entry, LensRule};
//!
//! let catalog = Catalog {
//! 	plugins: vec![Entry {
//! 		id: "k8s".into(),
//! 		lenses: vec![LensRule { id: "get".into(), patterns: vec!["kubectl get *".into()] }],
//! 		..Entry::default()
//! 	}],
//! 	..Catalog::default()
//! };
//! let run = Invocation { line: "kubectl get pods", typed: "kubectl get pods", cwd: None };
//! let cmd = Command::parse(&run).unwrap();
//! assert_eq!(catalog.claim(&cmd).as_deref(), Some("k8s.get"));
//! ```

pub mod catalog;
pub mod effect;
pub mod glob;
#[cfg(native)]
mod i18n;
pub mod lens;
pub mod replica;
pub mod version;
pub mod widget;

#[cfg(native)]
pub mod api;
// iOS reads and updates canvases its hosts run; only a host runs blocks.
#[cfg(native)]
#[cfg_attr(not(hosts), allow(dead_code, reason = "block output is written by hosts"))]
pub mod block;
#[cfg(native)]
pub mod clock;
#[cfg(desktop)]
pub mod host;
#[cfg(native)]
pub mod manifest;
#[cfg(native)]
pub mod sources;
#[cfg(native)]
pub mod vm;
#[cfg(native)]
pub mod watch;

// Listed only for their features ("One build" in the workspace manifest).
#[cfg(native)]
use {either as _, toml_datetime as _, toml_parser as _, winnow as _};

/// Luau type definitions of the `tern` module for luau-lsp (`tern plugin
/// types DIR` writes them out).
pub const TYPES: &str = include_str!("../types/tern.d.luau");

#[cfg(test)]
mod tests {
	use std::collections::HashMap;

	/// luau-lsp refuses the whole definitions file when one type name is
	/// declared twice, which leaves every `tern` member unknown.
	#[test]
	fn types_declare_each_type_once() {
		let mut seen = HashMap::new();
		for (line, text) in super::TYPES.lines().enumerate() {
			let text = text.trim_start();
			let Some(rest) = text
				.strip_prefix("export type ")
				.or_else(|| text.strip_prefix("type "))
			else {
				continue;
			};
			let name = rest
				.split(|c: char| !(c.is_alphanumeric() || c == '_'))
				.next()
				.unwrap_or_default();
			if let Some(first) = seen.insert(name.to_owned(), line + 1) {
				panic!("type {name} is declared at lines {first} and {}", line + 1);
			}
		}
	}
}
