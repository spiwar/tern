//! Words people type for a setting that its label and hint don't say, added to
//! what Settings search matches.

use stencil_kit::prefs;
use stencil_ui::{AttrValue, Document};

/// Words people type for a setting that its label and hint don't say ("dark
/// mode" for Appearance), added to what Settings search matches on the rows
/// the page just built (search results build every page in turn). English:
/// a translated label keeps these.
pub(super) fn tag(doc: &mut Document, prefs: prefs::Prefs) {
	let table = [
		(
			stencil_i18n::tr!("prefs.appearance.appearance"),
			"dark mode light mode night color scheme theme",
		),
		#[cfg(desktop)]
		(
			stencil_i18n::tr!("prefs.background.source"),
			"background wallpaper image picture photo animated gif video movie loop folder slideshow \
			 crossfade",
		),
		#[cfg(desktop)]
		(
			stencil_i18n::tr!("prefs.background.crossfade"),
			"background slideshow transition fade dissolve",
		),
		(stencil_i18n::tr!("prefs.appearance.markdown_colors"), "colorful heading code colors"),
		#[cfg(desktop)]
		(
			stencil_i18n::tr!("prefs.hosts.forward_remote_localhost_links"),
			"automatic port forwarding tunnel dev server default browser",
		),
		(
			stencil_i18n::tr!("prefs.appearance.show_agent_activity_in_tabs"),
			"status working task current step omp claude osc 7501",
		),
		(
			stencil_i18n::tr!("prefs.files.side"),
			"explorer file tree sidebar position placement dock left right",
		),
		(stencil_i18n::tr!("prefs.files.wrap_code"), "word wrap soft wrap long lines"),
		(stencil_i18n::tr!("prefs.files.wrap_prose"), "word wrap soft wrap long lines"),
		(stencil_i18n::tr!("prefs.files.line_numbers"), "gutter"),
		(stencil_i18n::tr!("prefs.files.markdown_opens_as"), "preview rendered source"),
		(stencil_i18n::tr!("prefs.files.markdown_editing"), "read only read-only preview links"),
		(stencil_i18n::tr!("prefs.files.math_input"), "math latex formula dollar delimiter typeset"),
		(
			stencil_i18n::tr!("prefs.files.structured"),
			"outline form json yaml toml plain text source gitignore lockfile",
		),
		(
			stencil_i18n::tr!("prefs.files.online"),
			"network internet registry npm crates json schema schemastore offline",
		),
		#[cfg(desktop)]
		(
			stencil_i18n::tr!("prefs.files.use_vimrc"),
			"vim keybindings shortcuts mappings mapleader clipboard unnamed unnamedplus",
		),
		#[cfg(desktop)]
		(stencil_i18n::tr!("prefs.files.vimrc_path"), "vim config file dotfiles _vimrc"),
		(
			stencil_i18n::tr!("prefs.git.editor"),
			"external editor vscode visual studio code cursor sublime zed vim ide open in",
		),
		(
			stencil_i18n::tr!("prefs.agents.sound_in_front"),
			"audio chime bell ding notification foreground focused",
		),
		#[cfg(desktop)]
		(
			stencil_i18n::tr!("prefs.agents.draft_feedback"),
			"mcp report bug issue feature request suggest claude codex",
		),
		(
			stencil_i18n::tr!("prefs.agents.password"),
			"sudo ssh passphrase prompt echo notify notification shell background",
		),
		(stencil_i18n::tr!("prefs.agents.ask_swipe_cards"), "omp ask booldeck forms yes no skip"),
		(stencil_i18n::tr!("prefs.agents.fold_work"), "tool calls work worked expand collapse steps"),
		(
			stencil_i18n::tr!("prefs.agents.message_times"),
			"timestamp clock when date footer duration tokens cost sent finished",
		),
		(stencil_i18n::tr!("prefs.agents.fold_finished"), "done settled hide steps collapse"),
		(stencil_i18n::tr!("prefs.agents.fold_thinking"), "thoughts expand reasoning collapse"),
		(stencil_i18n::tr!("prefs.agents.thought_lines"), "thought lines thinking lines max lines"),
		(
			stencil_i18n::tr!("prefs.agents.hibernate_enabled"),
			"hibernation sleep suspend idle memory ram enable",
		),
		(
			stencil_i18n::tr!("prefs.agents.hibernate_hidden"),
			"hibernate hibernation sleep suspend idle memory ram background hidden",
		),
		(
			stencil_i18n::tr!("prefs.agents.hibernate_visible"),
			"hibernate hibernation sleep suspend idle memory ram visible",
		),
		(
			stencil_i18n::tr!("prefs.agents.hibernate_min_memory"),
			"hibernate hibernation memory ram threshold minimum size",
		),
		(
			stencil_i18n::tr!("prefs.agents.wake_on_type"),
			"wake resume hibernate hibernation sleep typing keystroke",
		),
		(
			stencil_i18n::tr!("prefs.agents.wake_on_focus"),
			"wake resume hibernate hibernation sleep focus click switch",
		),
		(
			stencil_i18n::tr!("prefs.agents.lazy_restore"),
			"lazy restore startup launch hibernate hibernation sleep memory ram wake",
		),
		(stencil_i18n::tr!("prefs.pages.show_hidden_files"), "dotfiles"),
		(
			stencil_i18n::tr!("prefs.files.exclude_files"),
			"hide files folders patterns globs dotfiles",
		),
		(stencil_i18n::tr!("prefs.pages.auto_save"), "autosave"),
		(
			stencil_i18n::tr!("prefs.keyboard.show_key_row"),
			"extra keys toolbar accessory bar hide esc escape tab ctrl alt arrows chat",
		),
		(
			stencil_i18n::tr!("prefs.appearance.balance_splits"),
			"equalize even out auto resize panes blocks",
		),
		(stencil_i18n::tr!("core.update_view.update_automatically"), "auto update upgrade"),
		#[cfg(target_os = "windows")]
		(
			stencil_i18n::tr!("prefs.pages.right_click"),
			"right click secondary mouse clipboard copy paste context menu popup terminal",
		),
	];
	let table = table.map(|(label, words)| (stencil_i18n::search_key(&label), words));
	// The page just built: a search builds every page in turn, and the
	// window's document holds every pane's elements besides.
	let page = prefs.target(doc);
	for row in doc.query_all_in(page, ".pf-row").unwrap_or_default() {
		let tagged = {
			let Some(q) = doc.attr(row, "data-q").and_then(AttrValue::text) else {
				continue;
			};
			let Some((_, words)) = table.iter().find(|(label, words)| {
				q.strip_prefix(label.as_str())
					.is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
					&& !q.contains(words)
			}) else {
				continue;
			};
			format!("{q} {words}")
		};
		doc.set_attr(row, "data-q", tagged);
	}
}
