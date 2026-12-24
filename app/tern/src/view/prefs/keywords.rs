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
		(
			stencil_i18n::tr!("prefs.appearance.show_agent_activity_in_tabs"),
			"status working task current step omp claude osc 7501",
		),
		(stencil_i18n::tr!("prefs.files.wrap_code"), "word wrap soft wrap long lines"),
		(stencil_i18n::tr!("prefs.files.wrap_prose"), "word wrap soft wrap long lines"),
		(stencil_i18n::tr!("prefs.files.line_numbers"), "gutter"),
		(stencil_i18n::tr!("prefs.files.markdown_opens_as"), "preview rendered source"),
		(stencil_i18n::tr!("prefs.files.math_input"), "math latex formula dollar delimiter typeset"),
		(
			stencil_i18n::tr!("prefs.files.structured"),
			"outline form json yaml toml plain text source gitignore lockfile",
		),
		(
			stencil_i18n::tr!("prefs.files.online"),
			"network internet registry npm crates json schema schemastore offline",
		),
		(
			stencil_i18n::tr!("prefs.git.editor"),
			"external editor vscode visual studio code cursor sublime zed vim ide open in",
		),
		(
			stencil_i18n::tr!("prefs.agents.sound_in_front"),
			"audio chime bell ding notification foreground focused",
		),
		(stencil_i18n::tr!("prefs.agents.fold_work"), "tool calls work worked expand collapse steps"),
		(stencil_i18n::tr!("prefs.agents.fold_finished"), "done settled hide steps collapse"),
		(stencil_i18n::tr!("prefs.agents.fold_thinking"), "thoughts expand reasoning collapse"),
		(stencil_i18n::tr!("prefs.agents.thought_lines"), "thought lines thinking lines max lines"),
		(
			stencil_i18n::tr!("prefs.agents.hibernate_enabled"),
			"hibernation sleep suspend idle memory ram experimental enable",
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
			stencil_i18n::tr!("prefs.agents.lazy_restore"),
			"lazy restore startup launch hibernate hibernation sleep memory ram wake",
		),
		(stencil_i18n::tr!("prefs.pages.show_hidden_files"), "dotfiles"),
		(stencil_i18n::tr!("prefs.pages.auto_save"), "autosave"),
		(
			stencil_i18n::tr!("prefs.appearance.balance_splits"),
			"equalize even out auto resize panes blocks",
		),
		(stencil_i18n::tr!("core.update_view.update_automatically"), "auto update upgrade"),
		#[cfg(target_os = "windows")]
		(
			stencil_i18n::tr!("prefs.pages.right_click"),
			"right click secondary mouse clipboard paste context menu popup terminal",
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
