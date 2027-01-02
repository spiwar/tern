//! Every integration test of tern, linked into one binary: one link of
//! the crate and its dependencies instead of one per test file. nextest still
//! runs each test in a process of its own.

/// Tests that match translated output choose the language in their own
/// settings. On macOS the system language is independent of `LC_ALL`.
fn english_settings(dir: &std::path::Path) {
	std::fs::write(dir.join("settings.json"), r#"{"language":"en"}"#).expect("English settings");
}

mod checkout;
#[cfg(unix)]
mod json_script;

mod agents;
mod ask_swipe_phone;
mod attention_phone;
mod av_view;
mod browser;
mod browser_pinch;
mod bundle;
mod cancel_add_host;
mod chat_select;
mod cli;
mod cloud;
mod command_notices;
mod cross_session;
mod daemon;
mod disasm_navigator;
mod disconnect_host;
mod dock_ask;
#[cfg(unix)]
mod document_comments;
mod draft;
mod files_delete;
mod files_drag;
mod files_html;
mod files_open_folder;
mod files_quicklook;
mod files_width;
mod find_button;
mod git_changes;
mod git_graph_columns;
mod git_interactive_rebase;
mod git_merge_resolver;
mod git_review_cursor;
mod host_toggles;
mod language_list;
mod lightbox_phone;
mod markdown_contents;
mod markdown_editing;
mod markdown_find;
mod math_input;
mod mission_blocks;
mod monochrome;
mod notebook_save_again;
mod notebook_touch;
mod notebook_unsaved_reload;
mod palette_focus;
mod pane_resize;
mod park_blocks;
mod park_dodge;
mod pdf_view;
mod phone_composer;
mod phone_confirm;
mod phone_new;
mod phone_pull_mode;
mod phone_restart;
mod pip_touch;
mod plan_doc;
mod plugin_load;
mod plugin_resize;
mod plugins;
mod procs_columns;
mod push_in_front;
mod quick_chat;
mod read_dwell;
mod remote;
mod restored_text;
mod retro;
mod run_again;
mod scrollback_editor;
mod session_start_folder;
mod settings_width;
mod share_logs;
mod sound_in_front;
mod stale_notifications;
mod structures;
mod surface_image;
mod surface_wait;
mod tab_alerts;
mod tab_faces;
mod term_bidi;
mod term_links;
#[cfg(unix)]
mod terminal_glimpse;
mod theme_marks;
mod touch_select;
mod web;
mod wrap_indent;
