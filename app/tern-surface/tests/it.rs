//! Every integration test of tern-surface, linked into one binary: one
//! link of the crate and its dependencies instead of one per test file.
//! nextest still runs each test in a process of its own.

mod support;

mod attachment;
mod avatar;
mod breadcrumb;
mod buttons;
mod calendar;
mod carousel;
mod chart_lines;
mod citations;
mod composer_phone;
mod composer_scroll;
mod doc;
mod drag;
mod effort_phone;
mod field;
mod field_hold;
mod fleet;
mod input_addons;
mod irc;
mod lens_rows_phone;
mod links;
mod logo_slots;
mod mention_phone;
mod menu;
mod menubar;
mod message;
mod nav;
mod notes;
mod otp;
mod outside;
mod overlay_edges;
mod pager;
mod questions;
mod rule_marker;
mod scroll;
mod select;
mod skeleton;
mod slider;
mod split;
mod stacktrace;
mod suggestions;
mod swipe;
mod switch;
mod table_sort_pick;
mod tape;
mod tool_confirm;
mod trace;
mod transition;
mod tray;
mod view;
mod web;
