//! Computers and hosts on the phone (Settings › Computers and hosts).
//!
//! - **The list** ([`build`] without a host): Your computer (this machine, when
//!   it runs sessions), Remote hosts (a status dot, the identity or why it
//!   failed, Verify on a host whose key waits; a tap pushes its page, a long
//!   press opens Disconnect / Forget…), saved hosts not connected with Connect,
//!   the hosts your hosts' machines saved and share (From your hosts, with
//!   Connect), the Connection notices switch, the hosts in `~/.ssh/config` not
//!   set up with Set up, and a thumb-zone bar: Scan code and the white Add host
//!   pill (the phone's Add host sheet, [`crate::view::hosts`]).
//! - **A host's page** (`app.prefs.host`, the kit's subpage): its connection in
//!   a status card (the whole error, selectable, with Copy error), a
//!   reconnecting link's countdown to its next try, Retry now (both at the
//!   screen's foot), who you are there, who else is attached, New session on
//!   it, Switch host…, Update Tern when offered, its Notices switch (off: it
//!   stays quiet, `quiet_hosts`), and set apart Disconnect… and Forget… Both
//!   confirm in a small sheet saying exactly what they do; Forget also drops
//!   the host's pinned key and leaves an Undo toast that pins it again and
//!   re-adds the host under its name.
//!
//! Either rebuilds as the hosts change ([`sync`]): a link's state, its next
//! try, who acts there.

#[cfg(native)]
use std::cell::Cell;
use std::rc::Rc;

use stencil_i18n::tr;
use stencil_kit::{MenuItem, prefs::section};
use stencil_ui::{Document, Event, EventKind, NodeId, PointerButton, Tag, TimerId, ui};
use tern_icons::Icon;
use web_time::Instant;

use super::{HostSnapshot, TernPrefsModel, kit};
use crate::{
	session::hosts::{HostId, HostState},
	view::{
		Tern,
		hosts::{self as hostview, Pick},
		menus,
		phone_sheet::{self, Detent, Dismiss, Row, Spec},
		touch::{self, Haptic},
	},
};

/// What a host's row and page show, read from the session.
#[derive(PartialEq)]
struct Item {
	/// Its slot.
	id:       HostId,
	/// Its name.
	name:     String,
	/// `user@host:port`, empty for this machine.
	address:  String,
	/// Its connection.
	state:    HostState,
	/// When its reconnecting link tries next.
	retry_at: Option<Instant>,
	/// Who acts there (the identity chain), once connected.
	identity: Option<String>,
	/// This machine.
	local:    bool,
	/// The hosts its machine shares, as its daemon said them.
	shared:   Vec<crate::daemon::wire::SharedHost>,
	/// The new key it presented when refused for a changed key, if so.
	changed:  Option<String>,
}

impl Item {
	/// Host `id`'s, if it is in the window.
	fn of(app: &Tern, id: HostId) -> Option<Self> {
		let h = app.session.host(id)?;
		Some(Self {
			id,
			name: h.name.clone(),
			address: h.address().to_owned(),
			state: h.link.state.clone(),
			retry_at: h.link.retry_at,
			identity: h.link.identity.as_ref().map(ToString::to_string),
			local: h.is_local(),
			shared: h.shared().to_vec(),
			changed: h.changed_key.clone(),
		})
	}

	/// From a cached host snapshot.
	fn from_snapshot(h: &HostSnapshot) -> Self {
		Self {
			id:       h.id,
			name:     h.name.clone(),
			address:  h.address.clone(),
			state:    h.state.clone(),
			retry_at: h.retry_at,
			identity: h.identity.clone(),
			local:    h.local,
			shared:   h.shared.clone(),
			changed:  h.changed.clone(),
		}
	}

	/// The line under its name: why it failed, what it waits on, else who
	/// acts there (or its address).
	fn line(&self) -> String {
		match &self.state {
			HostState::Failed(_) if self.changed.is_some() => {
				stencil_i18n::tr!("prefs.host.its_key_changed_check_it_before_trusting").into_owned()
			},
			HostState::Failed(error) | HostState::Reconnecting { error, .. } if !error.is_empty() => {
				sentence(error)
			},
			HostState::Verify(_) => {
				stencil_i18n::tr!("prefs.host.new_key_check_it_before_connecting").into_owned()
			},
			HostState::Connected => self
				.identity
				.clone()
				.unwrap_or_else(|| self.address.clone()),
			state => state.describe(),
		}
	}
}

/// `text` with its first letter capitalized (an error as a row's line).
fn sentence(text: &str) -> String {
	let mut chars = text.chars();
	chars
		.next()
		.map_or_default(|c| c.to_uppercase().chain(chars).collect())
}

/// Builds the page: the list, or the host `model.host` names.
pub fn build(doc: &mut Document, prefs: kit::Prefs, model: &TernPrefsModel) {
	stop_countdown(doc, prefs.root());
	match model
		.host
		.and_then(|id| model.hosts.iter().find(|h| h.id == id))
	{
		Some(h) => page(doc, prefs, model, h),
		None => list(doc, prefs, model),
	}
}

// ------------------------------------------------------------------ the list

/// The list of computers and hosts, with the thumb-zone bar.
fn list(doc: &mut Document, prefs: kit::Prefs, model: &TernPrefsModel) {
	let items: Vec<Item> = model.hosts.iter().map(Item::from_snapshot).collect();
	let mut first = None;
	// iOS and Android only connect: no sessions of their own to list.
	if cfg!(hosts)
		&& let Some(local) = items.iter().find(|h| h.local)
	{
		let rows = section(doc, prefs, &stencil_i18n::tr!("prefs.host.your_computer"));
		first = Some(rows);
		host_row(doc, prefs, rows, local);
	}
	let rows = section(doc, prefs, &stencil_i18n::tr!("prefs.host.remote_hosts"));
	let first = first.unwrap_or(rows);
	let mut any = false;
	for item in items.iter().filter(|h| !h.local) {
		host_row(doc, prefs, rows, item);
		any = true;
	}
	#[cfg(native)]
	{
		any |= saved(doc, prefs, model, rows);
	}
	if !any {
		let empty = doc.create(Tag::Div);
		doc.append(rows, empty);
		ui!(patch doc, empty =>
			<div class="pf-row tn-hr-none">{stencil_i18n::tr!("prefs.host.no_remote_hosts_yet_add_one_by")}</div>
		);
	}
	#[cfg(native)]
	{
		shared(doc, prefs, model);
		let rows = section(doc, prefs, &stencil_i18n::tr!("prefs.host.notices"));
		let on = model.settings.host_notices;
		Row::new(stencil_i18n::tr!("prefs.host.connection_notices"))
			.icon(Icon::Bell)
			.title(stencil_i18n::tr!("prefs.host.say_when_a_remote_host_can_t"))
			.key("host-notices")
			.switch(on, move |doc, on| {
				super::with_model(doc, prefs, |m| m.settings.host_notices = on);
				crate::view::defer(doc, move |app| {
					app.session.settings.host_notices = on;
					app.session.save_settings();
					app.render();
				});
			})
			.mount(doc, rows);
	}
	if !model.ssh_suggestions.is_empty() {
		let rows = section(doc, prefs, &stencil_i18n::tr!("prefs.host.in_your_ssh_config"));
		for alias in &model.ssh_suggestions {
			let picked = alias.clone();
			let ssh_row = doc.create(Tag::Div);
			doc.append(rows, ssh_row);
			ui!(patch doc, ssh_row =>
				<div class="pf-row tn-hr ssh">
					<i:terminal/>
					<span class="tn-hr-nm">{alias.clone()}</span>
					<button class="tn-hr-act tp-press tp-btn" on:click={move |doc: &mut Document, _| {
						let picked = picked.clone();
						crate::view::defer(doc, move |app| hostview::open_setup(app, &picked));
					}}>{stencil_i18n::tr!("prefs.host.set_up")}</button>
				</div>
			);
		}
	}
	bar(doc, first);
}

/// One host's row: dot, name (this machine's tag), its line, Verify or a
/// chevron. A tap pushes its page; a long press (the secondary button)
/// opens its menu.
fn host_row(doc: &mut Document, prefs: kit::Prefs, rows: NodeId, item: &Item) {
	let id = item.id;
	let line = item.line();
	let verify = matches!(item.state, HostState::Verify(_));
	let label = format!("{}, {}", item.name, item.state.describe());
	let mut dot = NodeId::default();
	let mut head = NodeId::default();
	let hr = doc.create(Tag::Div);
	doc.append(rows, hr);
	ui!(patch doc, hr =>
		<div class="pf-row tn-hr" role="button" tabindex="0" aria-label={label}
			on:click={move |doc: &mut Document, _| super::push_host(doc, prefs, id)}>
			<span ref={&mut dot} aria-hidden="true"/>
			<div class="tn-hr-who">
				<div ref={&mut head} class="tn-hr-t">
					<span class="tn-hr-nm">{item.name.clone()}</span>
				</div>
				<div class="tn-hr-s">{line}</div>
			</div>
		</div>
	);
	if item.local {
		let tag = doc.create(Tag::Span);
		doc.append(head, tag);
		ui!(patch doc, tag => <span class="tn-hr-tag">{crate::session::hosts::this_machine_label()}</span>);
	}
	crate::view::hosts::set_dot(doc, dot, &item.state);
	if verify {
		let btn = doc.create(Tag::Button);
		doc.append(hr, btn);
		ui!(patch doc, btn =>
			<button class="tn-hr-verify tp-press tp-btn" on:click={move |doc: &mut Document, ev: &mut Event| {
				ev.stop();
				crate::view::defer(doc, move |app| {
					touch::haptic(app, Haptic::Light);
					hostview::open_verify(app, id);
				});
			}}>{stencil_i18n::tr!("prefs.host.verify")}</button>
		);
	} else if item.changed.is_some() {
		let btn = doc.create(Tag::Button);
		doc.append(hr, btn);
		ui!(patch doc, btn =>
			<button class="tn-hr-verify tp-press tp-btn" on:click={move |doc: &mut Document, ev: &mut Event| {
				ev.stop();
				crate::view::defer(doc, move |app| {
					touch::haptic(app, Haptic::Light);
					confirm_retrust(app, id);
				});
			}}>{stencil_i18n::tr!("prefs.host.trust_new_key")}</button>
		);
	} else {
		let chev = doc.create(Tag::Span);
		doc.append(hr, chev);
		ui!(patch doc, chev => <span class="tn-hr-chev" aria-hidden="true"><i:chev-r/></span>);
	}
	if !item.local {
		doc.on(hr, EventKind::PointerDown, move |doc: &mut Document, ev| {
			if ev.button != PointerButton::Secondary {
				return;
			}
			ev.prevent();
			ev.stop();
			host_menu(doc, prefs, hr, id, ev.x, ev.y);
		});
	}
}

/// A remote host's long-press menu: Trust new key (when its key changed),
/// Rename…, Move up / down on one row (where it can go), then Disconnect… and
/// Forget… (the host page's twins).
fn host_menu(doc: &mut Document, prefs: kit::Prefs, anchor: NodeId, id: HostId, x: f32, y: f32) {
	#[cfg(wasm)]
	let _ = anchor;
	let Some((changed, can_up, can_down)) = super::with_model(doc, prefs, |m| {
		m.hosts
			.iter()
			.find(|h| h.id == id)
			.map(|h| (h.changed.is_some(), h.can_move_up, h.can_move_down))
	}) else {
		return;
	};
	let mut items = Vec::new();
	if changed {
		items.push(
			MenuItem::new(stencil_i18n::tr!("prefs.host.trust_new_key"))
				.lead(Icon::Lock)
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| confirm_retrust(app, id));
				}),
		);
		items.push(MenuItem::separator());
	}
	#[cfg(native)]
	items.push(
		MenuItem::new(stencil_i18n::tr!("phone.actions.rename"))
			.lead(Icon::Pen)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| {
					let Some(current) = app.session.host(id).map(|h| h.name.clone()) else {
						return;
					};
					menus::rename_host(app, anchor, id, &current);
				});
			}),
	);
	let step = |up: bool| menus::RowButton {
		icon:  if up { Icon::ArrowUp } else { Icon::ArrowDown },
		title: if up {
			stencil_i18n::tr!("prefs.host.move_up").into_owned()
		} else {
			stencil_i18n::tr!("prefs.host.move_down").into_owned()
		},
		on:    false,
		run:   Rc::new(move |app: &mut Tern| move_host(app, id, up)),
	};
	let steps: Vec<_> = [(true, can_up), (false, can_down)]
		.into_iter()
		.filter(|&(_, can)| can)
		.map(|(up, _)| step(up))
		.collect();
	let movable = !steps.is_empty();
	if movable {
		items.push(menus::icon_row(stencil_i18n::tr!("core.menus.move"), Icon::Grip, steps));
	}
	#[cfg(native)]
	items.push(MenuItem::separator());
	#[cfg(wasm)]
	if movable {
		items.push(MenuItem::separator());
	}
	items.extend([
		MenuItem::new(stencil_i18n::tr!("prefs.host.disconnect_2"))
			.lead(Icon::Plug)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| confirm_disconnect(app, id));
			}),
		MenuItem::new(stencil_i18n::tr!("prefs.host.forget_ellipsis"))
			.lead(Icon::Trash)
			.danger()
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| confirm_forget(app, id));
			}),
	]);
	crate::view::defer(doc, move |app| {
		touch::haptic(app, Haptic::Medium);
		menus::open_at(app, x, y, items);
	});
}

/// Saved hosts not in the window now, each with Rename and Connect; whether
/// any.
#[cfg(native)]
fn saved(doc: &mut Document, _prefs: kit::Prefs, model: &TernPrefsModel, rows: NodeId) -> bool {
	if model.ephemeral {
		return false;
	}
	let shown: Vec<&str> = model.hosts.iter().map(|h| h.address.as_str()).collect();
	let mut any = false;
	for crate::daemon::remote::SavedHost { spec, name } in crate::daemon::remote::hosts() {
		let address = spec.to_string();
		if shown.contains(&address.as_str()) {
			continue;
		}
		any = true;
		let name = name.unwrap_or_else(|| spec.name());
		let rename_label =
			stencil_i18n::tr!("prefs.hosts.rename_name", name = stencil_i18n::Arg::display(&name));
		let hr = doc.create(Tag::Div);
		doc.append(rows, hr);
		// Settings rebuilds the row after a successful rename. Both entry
		// points use the same spec and display name as the visible row.
		let rename = {
			let (spec, name) = (spec.clone(), name.clone());
			move |doc: &mut Document| {
				let (spec, name) = (spec.clone(), name.clone());
				crate::view::defer(doc, move |app| menus::rename_saved_host(app, hr, spec, &name));
			}
		};
		let rename_btn = rename.clone();
		ui!(patch doc, hr =>
			<div class="pf-row tn-hr off">
				<span class="tn-hdot" aria-hidden="true"/>
				<div class="tn-hr-who">
					<div class="tn-hr-t"><span class="tn-hr-nm">{&name}</span></div>
					<div class="tn-hr-s">{address.clone()}</div>
				</div>
				<div class="tn-hr-acts">
					<button class="icon-btn tn-hr-rename tp-press tp-btn" type="button" data-key="rename"
						aria-label={rename_label.clone()} title={rename_label}
						on:click={move |doc: &mut Document, ev: &mut Event| {
							ev.stop();
							rename_btn(doc);
						}}><i:pen/></button>
					<button class="tn-hr-act tp-press tp-btn" type="button" on:click={move |doc: &mut Document, _| {
						let address = address.clone();
						crate::view::defer(doc, move |app| {
							if let Err(error) = app.session.add_host(&address) {
								stencil_kit::toast_level(&mut app.ui, stencil_kit::ToastLevel::Error, &stencil_i18n::tr!("prefs.host.could_not_connect"), &error);
							}
							app.render();
						});
					}}>{stencil_i18n::tr!("prefs.host.connect")}</button>
				</div>
			</div>
		);
		doc.on(hr, EventKind::PointerDown, move |doc: &mut Document, ev| {
			if ev.button != PointerButton::Secondary {
				return;
			}
			ev.prevent();
			ev.stop();
			let (x, y) = (ev.x, ev.y);
			let (spec, name) = (spec.clone(), name.clone());
			let items = vec![
				MenuItem::new(stencil_i18n::tr!("phone.actions.rename"))
					.lead(Icon::Pen)
					.on_click(rename.clone()),
				MenuItem::new(stencil_i18n::tr!("prefs.host.forget_ellipsis"))
					.lead(Icon::Trash)
					.danger()
					.on_click(move |doc: &mut Document| {
						let (spec, name) = (spec.clone(), name.clone());
						crate::view::defer(doc, move |app| confirm_forget_saved(app, spec, name));
					}),
			];
			crate::view::defer(doc, move |app| {
				touch::haptic(app, Haptic::Medium);
				menus::open_at(app, x, y, items);
			});
		});
	}
	any
}

/// The hosts your hosts' machines saved and share, not saved here, each
/// with Connect ([`crate::session::Session::shared_hosts`]); nothing when
/// there are none.
#[cfg(native)]
fn shared(doc: &mut Document, prefs: kit::Prefs, model: &TernPrefsModel) {
	if model.shared_hosts.is_empty() {
		return;
	}
	let rows = section(doc, prefs, &stencil_i18n::tr!("prefs.host.from_your_hosts"));
	for offer in &model.shared_hosts {
		let from = model
			.hosts
			.iter()
			.find(|h| h.id == offer.from)
			.map_or_default(|h| h.name.as_str());
		let (name, line) = (
			offer.name.clone(),
			tr!("prefs.host.saved_on_address", from = from, address = offer.address.as_str()),
		);
		let offer = offer.clone();
		let hr = doc.create(Tag::Div);
		doc.append(rows, hr);
		ui!(patch doc, hr =>
			<div class="pf-row tn-hr off">
				<span class="tn-hdot" aria-hidden="true"/>
				<div class="tn-hr-who">
					<div class="tn-hr-t"><span class="tn-hr-nm">{name}</span></div>
					<div class="tn-hr-s">{line}</div>
				</div>
				<button class="tn-hr-act tp-press tp-btn" on:click={move |doc: &mut Document, _| {
					let offer = offer.clone();
					crate::view::defer(doc, move |app| {
						if let Err(error) = app.session.add_shared_host(&offer) {
							stencil_kit::toast_level(&mut app.ui, stencil_kit::ToastLevel::Error, &stencil_i18n::tr!("prefs.host.could_not_connect"), &error);
						}
						app.render();
					});
				}}>{stencil_i18n::tr!("prefs.host.connect")}</button>
			</div>
		);
	}
}

/// The thumb-zone bar after the page's sections (`first` is one's rows),
/// at the screen's foot: Scan code (as Settings' Pair a computer, the
/// scanner says so where there is no camera; none in a browser tab) and the
/// white Add host pill.
fn bar(doc: &mut Document, first: NodeId) {
	let Some(page) = doc.parent(first).and_then(|sec| doc.parent(sec)) else {
		return;
	};
	let mut scan_btn = NodeId::default();
	let bar_el = doc.create(Tag::Div);
	doc.append(page, bar_el);
	ui!(patch doc, bar_el =>
		<div class="tn-hl-bar">
			<button ref={&mut scan_btn} class="tn-hs-pill tp-press" on:click={|doc: &mut Document, _| crate::view::defer(doc, scan)}><i:scan-qr/>{stencil_i18n::tr!("prefs.host.scan_code")}</button>
			<button class="ps-primary tp-press" on:click={|doc: &mut Document, _| crate::view::defer(doc, |app| hostview::open_dialog(app, ""))}><i:plus/>{stencil_i18n::tr!("prefs.host.add_host")}</button>
		</div>
	);
	doc.set_attr(scan_btn, "hidden", cfg!(wasm));
}

/// Scan code: the scanner, which pairs with the computer whose code it
/// reads.
#[cfg_attr(
	wasm,
	expect(
		clippy::needless_pass_by_ref_mut,
		clippy::missing_const_for_fn,
		reason = "an action's signature; native opens the scanner"
	)
)]
fn scan(app: &mut Tern) {
	#[cfg(native)]
	crate::view::scan::open(app);
	#[cfg(wasm)]
	let _ = app;
}

// ------------------------------------------------------------------ a host's
// page

/// Host `snap`'s page.
fn page(doc: &mut Document, prefs: kit::Prefs, _model: &TernPrefsModel, snap: &HostSnapshot) {
	let id = snap.id;
	let item = Item::from_snapshot(snap);
	let card = status(doc, prefs, &item);
	if let Some(identity) = &item.identity {
		let rows = section(doc, prefs, &stencil_i18n::tr!("prefs.host.signed_in_as"));
		let who = doc.create(Tag::Div);
		doc.append(rows, who);
		ui!(patch doc, who => <div class="pf-row tn-hp-who">{identity.clone()}</div>);
	}
	if !snap.attached_here.is_empty() {
		let rows = section(doc, prefs, &stencil_i18n::tr!("prefs.host.also_attached_here"));
		for (name, chain, since) in &snap.attached_here {
			let initial = name
				.chars()
				.next()
				.map_or_default(|c| c.to_uppercase().collect::<String>());
			let peer = doc.create(Tag::Div);
			doc.append(rows, peer);
			ui!(patch doc, peer =>
				<div class="pf-row tn-hp-peer">
					<span class="tn-hp-av" aria-hidden="true">{initial}</span>
					<div class="tn-hr-who">
						<div class="tn-hr-t"><span class="tn-hr-nm">{name.clone()}</span></div>
						<div class="tn-hr-s">{chain.clone()}</div>
					</div>
					<span class="tn-hp-since">{since.clone()}</span>
				</div>
			);
		}
	}
	let rows = section(doc, prefs, &item.name);
	let connected = item.state == HostState::Connected;
	Row::new(stencil_i18n::tr!(
		"prefs.host.new_session_on_name",
		name = stencil_i18n::Arg::display(&(item.name))
	))
	.icon(Icon::Plus)
	.tall()
	.disabled(!connected)
	.on_click(move |doc| {
		crate::view::defer(doc, move |app| {
			app.session.new_space_on(id, None);
			super::close(app);
			app.render();
		});
	})
	.mount(doc, rows);
	Row::new(stencil_i18n::tr!("prefs.host.switch_host"))
		.icon(Icon::Swap)
		.tall()
		.chevron()
		.on_click(|doc| {
			crate::view::defer(doc, |app| {
				super::close(app);
				hostview::open_pick(app, Pick::Switch);
			});
		})
		.mount(doc, rows);
	#[cfg(desktop)]
	if snap.update_offered.is_some() {
		Row::new(stencil_i18n::tr!("prefs.host.update_tern"))
			.icon(Icon::Download)
			.tall()
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| hostview::update::start(app, id));
			})
			.mount(doc, rows);
	}
	if !item.local {
		let rows = section(doc, prefs, "");
		#[cfg(native)]
		{
			let anchor = Rc::new(Cell::new(NodeId::default()));
			let anchor_click = Rc::clone(&anchor);
			let row = Row::new(stencil_i18n::tr!("phone.actions.rename"))
				.icon(Icon::Pen)
				.key("rename")
				.on_click(move |doc| {
					let anchor = anchor_click.get();
					crate::view::defer(doc, move |app| {
						let Some(current) = app.session.host(id).map(|h| h.name.clone()) else {
							return;
						};
						menus::rename_host(app, anchor, id, &current);
					});
				})
				.mount(doc, rows);
			anchor.set(row);
		}
		let (up, down) = (snap.can_move_up, snap.can_move_down);
		Row::new(stencil_i18n::tr!("prefs.host.move_up"))
			.icon(Icon::ArrowUp)
			.disabled(!up)
			.key("move-up")
			.on_click(move |doc| crate::view::defer(doc, move |app| move_host(app, id, true)))
			.mount(doc, rows);
		Row::new(stencil_i18n::tr!("prefs.host.move_down"))
			.icon(Icon::ArrowDown)
			.disabled(!down)
			.key("move-down")
			.on_click(move |doc| crate::view::defer(doc, move |app| move_host(app, id, false)))
			.mount(doc, rows);
		let address = item.address.clone();
		Row::new(stencil_i18n::tr!("prefs.host.notices"))
			.icon(Icon::Bell)
			.title(tr!("prefs.host.notify_when_unreachable", name = item.name.as_str()))
			.key("notices")
			.switch(!snap.quiet, move |doc, on| {
				let addr = address.clone();
				super::with_model(doc, prefs, |m| {
					m.set_host_quiet(&addr, !on);
				});
				let addr = address.clone();
				crate::view::defer(doc, move |app| {
					app.session.set_host_quiet(&addr, !on);
					app.render();
				});
			})
			.mount(doc, rows);
		if item.changed.is_some() {
			Row::new(stencil_i18n::tr!("prefs.host.trust_new_key"))
				.icon(Icon::Lock)
				.tall()
				.key("retrust")
				.on_click(move |doc| crate::view::defer(doc, move |app| confirm_retrust(app, id)))
				.mount(doc, rows);
		}
		Row::new(stencil_i18n::tr!("prefs.host.disconnect_2"))
			.icon(Icon::Plug)
			.tall()
			.key("disconnect")
			.on_click(move |doc| crate::view::defer(doc, move |app| confirm_disconnect(app, id)))
			.mount(doc, rows);
		Row::new(stencil_i18n::tr!(
			"prefs.host.forget_name",
			name = stencil_i18n::Arg::display(&(item.name))
		))
		.icon(Icon::Trash)
		.tall()
		.destructive()
		.key("forget")
		.on_click(move |doc| crate::view::defer(doc, move |app| confirm_forget(app, id)))
		.mount(doc, rows);
	}
	if item.state.retryable() {
		let Some(page) = doc.parent(card).and_then(|sec| doc.parent(sec)) else {
			return;
		};
		let bar_el = doc.create(Tag::Div);
		doc.append(page, bar_el);
		ui!(patch doc, bar_el =>
			<div class="tn-hl-bar">
				<button class="ps-primary tp-press" data-key="retry" on:click={move |doc: &mut Document, _| {
					crate::view::defer(doc, move |app| {
						touch::haptic(app, Haptic::Light);
						#[cfg(native)]
						app.session.retry_host(id);
						app.render();
					});
				}}><i:refresh/>{stencil_i18n::tr!("prefs.host.retry_now")}</button>
			</div>
		);
	}
}

/// The status card: dot, the connection in words, the whole error
/// (selectable) with Copy error, and what it is doing about it; returns its
/// section's rows.
fn status(doc: &mut Document, prefs: kit::Prefs, item: &Item) -> NodeId {
	let (title, error, meta) = match &item.state {
		HostState::Connected => (
			stencil_i18n::tr!("prefs.host.connected"),
			None,
			Some(if item.local {
				crate::session::hosts::this_machine_label().into_owned()
			} else {
				item.address.clone()
			}),
		),
		HostState::Connecting | HostState::Resuming => {
			(stencil_i18n::tr!("prefs.host.connecting"), None, None)
		},
		HostState::Stalled => {
			(stencil_i18n::tr!("prefs.host.connected"), None, Some(item.state.describe()))
		},
		HostState::Verify(_) => {
			(stencil_i18n::tr!("prefs.host.waiting_for_you"), None, Some(item.state.describe()))
		},
		HostState::Reconnecting { error, .. } => (
			stencil_i18n::tr!("prefs.host.reconnecting"),
			(!error.is_empty()).then(|| error.clone()),
			Some(String::new()),
		),
		HostState::Failed(error) => (
			stencil_i18n::tr!("prefs.host.disconnected"),
			Some(error.clone()),
			Some(
				stencil_i18n::tr!("prefs.host.tern_stopped_retrying_retry_now_tries_again")
					.into_owned(),
			),
		),
	};
	let rows = section(doc, prefs, &stencil_i18n::tr!("prefs.host.connection"));
	let mut dot = NodeId::default();
	let card = doc.create(Tag::Div);
	doc.append(rows, card);
	ui!(patch doc, card =>
		<div class="pf-row tn-hp-card">
			<div class="tn-hp-st"><span ref={&mut dot} aria-hidden="true"/><span class="tn-hp-stt">{title}</span></div>
		</div>
	);
	crate::view::hosts::set_dot(doc, dot, &item.state);
	if let Some(error) = &error {
		let err_el = doc.create(Tag::Div);
		doc.append(card, err_el);
		ui!(patch doc, err_el => <div class="tn-hp-err">{error.clone()}</div>);
	}
	if let Some(meta) = meta {
		let mut text = NodeId::default();
		let meta_el = doc.create(Tag::Div);
		doc.append(card, meta_el);
		ui!(patch doc, meta_el => <div class="tn-hp-meta"><i:clock/><span ref={&mut text}>{meta}</span></div>);
		if let HostState::Reconnecting { attempt, .. } = item.state {
			doc.add_class(text, "tn-hp-retry");
			start_countdown(doc, prefs.root(), text, attempt, item.retry_at);
		}
	}
	if let Some(error) = error {
		let copy_btn = doc.create(Tag::Button);
		doc.append(rows, copy_btn);
		ui!(patch doc, copy_btn =>
			<button class="pf-row tn-hp-copy" on:click={move |doc: &mut Document, _| {
				doc.copy(error.clone());
				stencil_kit::toast_level(doc, stencil_kit::ToastLevel::Info, &stencil_i18n::tr!("prefs.host.copied"), "");
			}}><i:copy/>{stencil_i18n::tr!("prefs.host.copy_error")}</button>
		);
	}
	rows
}

// ------------------------------------------------------------------ the
// countdown

/// A host page's countdown to its reconnecting link's next try
/// (stored on the sheet root).
#[derive(Default)]
struct Countdown {
	/// The status card's line it rewrites (`.tn-hp-retry`).
	text:    Option<NodeId>,
	/// The attempt the link reported.
	attempt: u32,
	/// When the next try starts, on the window's clock (ms); `None`: one
	/// is under way.
	due:     Option<f64>,
	/// Its next tick.
	timer:   Option<TimerId>,
}

/// What the countdown says with `left` ms to the next try (none or not
/// more: under way) of a link at attempt `attempt`: "Retrying in 12s · try
/// 2", the seconds rounded up.
fn retrying(attempt: u32, left: Option<f64>) -> String {
	match left.filter(|&ms| ms > 0.0) {
		Some(ms) => {
			tr!("prefs.host.retry_in_attempt", seconds = (ms / 1000.0).ceil(), attempt = attempt)
		},
		None => tr!("prefs.host.retry_now_attempt", attempt = attempt),
	}
}

/// Counts down on `text` to the next try at `retry_at` of a link at
/// attempt `attempt`, on the window's clock (which a headless window
/// advances itself).
fn start_countdown(
	doc: &mut Document,
	root: NodeId,
	text: NodeId,
	attempt: u32,
	retry_at: Option<Instant>,
) {
	stop_countdown(doc, root);
	let now = doc.now;
	let due = retry_at.map(|at| {
		let left = at.saturating_duration_since(Instant::now());
		now + left.as_secs_f64() * 1000.0
	});
	doc.set_state(root, Countdown { text: Some(text), attempt, due, timer: None });
	tick(doc, root);
}

#[derive(Clone, Copy)]
struct HostCountdownTick;

/// Stops the countdown (the page rebuilds or goes).
pub(super) fn stop_countdown(doc: &mut Document, root: NodeId) {
	let Some(c) = doc.state_mut::<Countdown>(root).map(std::mem::take) else {
		return;
	};
	if let (Some(text), Some(timer)) = (c.text, c.timer) {
		doc.cancel_timer_for(text, timer);
	}
}

/// Shows the seconds left, and again when the whole seconds change, until
/// the try starts; stops once the line is gone.
fn tick(doc: &mut Document, root: NodeId) {
	let Some((text, attempt, due)) = doc.state_mut::<Countdown>(root).and_then(|c| {
		c.timer = None;
		c.text.map(|text| (text, c.attempt, c.due))
	}) else {
		return;
	};
	let live = doc
		.query_all(".tn-hp-retry")
		.unwrap_or_default()
		.contains(&text);
	if !live {
		doc.set_state(root, Countdown::default());
		return;
	}
	let left = due.map(|due| due - doc.now);
	doc.set_text(text, &retrying(attempt, left));
	let Some(left) = left.filter(|&ms| ms > 0.0) else {
		return;
	};
	let next = match left % 1000.0 {
		ms if ms > 0.0 => ms,
		_ => 1000.0,
	};
	struct CountdownWired;
	if doc.state::<CountdownWired>(text).is_none() {
		doc.set_state(text, CountdownWired);
		doc.on_action(text, move |doc: &mut Document, _: &HostCountdownTick| {
			tick(doc, root);
			true
		});
	}
	let timer = doc.after_for(text, next, move |doc| {
		doc.emit(text, HostCountdownTick);
	});
	if let Some(c) = doc.state_mut::<Countdown>(root) {
		c.timer = Some(timer);
	}
}

// ------------------------------------------------------------------
// confirmations

/// A small sheet confirming a destructive action titled `title`, saying
/// exactly what it does (`sentence`): Cancel (bold) leads, `action` is the
/// one row. A warning tap as it rises; a rigid one on confirming.
fn confirm(
	app: &mut Tern,
	title: &str,
	sentence: &str,
	action: String,
	f: impl Fn(&mut Tern) + 'static,
) {
	touch::haptic(app, Haptic::Warning);
	let f = Rc::new(f);
	let spec = Spec::new(title)
		.sub(sentence)
		.dismiss(Dismiss::Cancel)
		.at(Detent::Medium)
		.class("tn-hc")
		.skins(&[super::PHONE_SETTINGS_HOSTS]);
	phone_sheet::open(app, spec, move |app, parts| {
		let ui = &mut app.ui;
		let group = phone_sheet::group(ui, parts.page, &action);
		let f = Rc::clone(&f);
		Row::new(action)
			.destructive()
			.key("confirm")
			.on_click(move |doc| {
				let f = Rc::clone(&f);
				crate::view::defer(doc, move |app| {
					touch::haptic(app, Haptic::Rigid);
					phone_sheet::close(app);
					f(app);
				});
			})
			.mount(ui, group);
	});
}

/// The number of tabs host `id`'s sessions have open on this phone.
fn tabs_of(app: &Tern, id: HostId) -> usize {
	let spaces: Vec<u64> = app.session.host_spaces(id).iter().map(|s| s.id).collect();
	app.session
		.tabs
		.iter()
		.filter(|t| spaces.contains(&t.space))
		.count()
}

/// Disconnect…: confirms, then detaches host `id` (it stays saved, with
/// Connect) and goes back to the list.
fn confirm_disconnect(app: &mut Tern, id: HostId) {
	let Some(name) = app.session.host(id).map(|h| h.name.clone()) else {
		return;
	};
	let tabs = tabs_of(app, id);
	confirm(
		app,
		&stencil_i18n::tr!(
			"prefs.host.disconnect_from_name_question",
			name = stencil_i18n::Arg::display(&(name))
		),
		&stencil_i18n::tr!("prefs.host.disconnect_description", tabs = tabs, name = name.as_str()),
		stencil_i18n::tr!("prefs.host.disconnect").into_owned(),
		move |app| {
			#[cfg(native)]
			app.session.detach_host(id);
			super::clear_host(app);
			app.render();
		},
	);
}

/// Moves host `id` one place up (`up`) or down in every host list.
pub fn move_host(app: &mut Tern, id: HostId, up: bool) {
	#[cfg(native)]
	app.session.move_host(id, up);
	#[cfg(wasm)]
	let _ = (id, up);
	touch::haptic(app, Haptic::Selection);
	app.render();
}

/// Trust new key…: shows the key host `id` presented instead of its pinned
/// one, and once confirmed pins it and connects again.
pub fn confirm_retrust(app: &mut Tern, id: HostId) {
	let Some((name, key)) = app
		.session
		.host(id)
		.and_then(|h| Some((h.name.clone(), h.changed_key.clone()?)))
	else {
		return;
	};
	confirm(
		app,
		&stencil_i18n::tr!(
			"prefs.host.trust_name_s_new_key_question",
			name = stencil_i18n::Arg::display(&(name))
		),
		&stencil_i18n::tr!(
			"prefs.host.name_presented_another_key_than_the_one",
			name = stencil_i18n::Arg::display(&name),
			key = stencil_i18n::Arg::display(&key)
		),
		stencil_i18n::tr!("prefs.host.trust_and_connect").into_owned(),
		move |app| {
			#[cfg(native)]
			app.session.retrust_host(id);
			app.render();
		},
	);
}

/// Forget… on saved host `spec`, not in the window, shown as `name`:
/// confirms, then removes it and its pinned keys, offering Undo.
#[cfg(native)]
pub fn confirm_forget_saved(app: &mut Tern, spec: crate::daemon::remote::HostSpec, name: String) {
	confirm(
		app,
		&tr!("prefs.host.forget_name_question", name = name.as_str()),
		&stencil_i18n::tr!(
			"prefs.host.removes_name_and_its_pinned_host_key",
			name = stencil_i18n::Arg::display(&name)
		),
		stencil_i18n::tr!(
			"prefs.host.forget_name_action",
			name = stencil_i18n::Arg::display(&(name))
		),
		move |app| hostview::forget_now(app, &spec, &name),
	);
}

/// Forget…: confirms its exact scope, then removes host `id` and its
/// pinned key, goes back to the list and offers Undo.
pub fn confirm_forget(app: &mut Tern, id: HostId) {
	let Some(name) = app.session.host(id).map(|h| h.name.clone()) else {
		return;
	};
	let sessions = app.session.host_spaces(id).len();
	confirm(
		app,
		&stencil_i18n::tr!(
			"prefs.host.forget_name_question",
			name = stencil_i18n::Arg::display(&(name))
		),
		&stencil_i18n::tr!(
			"prefs.host.forget_connected_host_description_plural",
			sessions = sessions,
			name = name.as_str()
		),
		stencil_i18n::tr!(
			"prefs.host.forget_name_action",
			name = stencil_i18n::Arg::display(&(name))
		),
		move |app| forget(app, id),
	);
}

/// Forgets host `id`: disconnects and un-saves it, un-pins its key(s), and
/// leaves an Undo toast that pins them again and re-adds it under its name.
fn forget(app: &mut Tern, id: HostId) {
	let Some(item) = Item::of(app, id) else {
		return;
	};
	#[cfg(native)]
	let pins = unpin(app, &item);
	#[cfg(native)]
	app.session.disconnect_host(id);
	super::clear_host(app);
	touch::haptic(app, Haptic::Success);
	app.render();
	#[cfg(native)]
	let address = item.address;
	let name = item.name;
	phone_sheet::undo_toast(
		app,
		&stencil_i18n::tr!("prefs.host.forgot_name", name = stencil_i18n::Arg::display(&(name))),
		move |app| {
			#[cfg(native)]
			if let Some(known) = known(app) {
				for (authority, fingerprint) in &pins {
					if let Err(error) = known.trust(authority, fingerprint) {
						tracing::warn!(error = %error, "cannot pin host key again");
					}
				}
			}
			#[cfg(native)]
			match app.session.add_host(&address) {
				Ok(id) => app.session.rename_host(id, &name),
				Err(error) => stencil_kit::toast_level(
					&mut app.ui,
					stencil_kit::ToastLevel::Error,
					&stencil_i18n::tr!(
						"prefs.host.could_not_add_name_again",
						name = stencil_i18n::Arg::display(&(name))
					),
					&error,
				),
			}
			app.render();
		},
	);
}

/// The pinned host keys, where Tern keeps them: the automation's fixture,
/// else Tern's `known_hosts` (none for headless runs).
#[cfg(native)]
fn known(app: &Tern) -> Option<stencil_net::pins::KnownHosts> {
	app.prefs
		.known
		.clone()
		.or_else(|| {
			(!app.session.is_ephemeral())
				.then(crate::daemon::remote::known_hosts_path)
				.flatten()
		})
		.map(stencil_net::pins::KnownHosts::at)
}

/// Un-pins `item`'s keys (those pinned for its host name or its address's
/// host, any port); the pins removed, as `(authority, fingerprint)`.
#[cfg(native)]
fn unpin(app: &mut Tern, item: &Item) -> Vec<(String, String)> {
	let Some(known) = known(app) else {
		return Vec::new();
	};
	let host = item
		.address
		.rsplit_once('@')
		.map_or(item.address.as_str(), |(_, host)| host);
	let host = host.rsplit_once(':').map_or(host, |(host, _)| host);
	let pins = hostview::pins_of(&known, &[host, item.name.as_str()]);
	for (authority, _) in &pins {
		if let Err(error) = known.forget(authority) {
			stencil_kit::toast_level(
				&mut app.ui,
				stencil_kit::ToastLevel::Error,
				&stencil_i18n::tr!("prefs.host.could_not_forget_the_key"),
				&error.to_string(),
			);
		}
	}
	pins
}

#[cfg(all(test, native))]
mod tests {
	use std::path::PathBuf;

	use super::*;
	use crate::{session::Session, settings::Settings, view::prefs};

	/// A host's page with a name and address that have no place to break
	/// stays inside a phone's width, its actions stacked full-width rows. No
	/// bottom sheet opened before it: the page brings the rows' styles itself.
	#[test]
	fn a_phone_host_page_wraps_a_long_address_and_stacks_its_actions() {
		let mut app = Tern::new(Session::new(Settings::default(), PathBuf::from("/tmp"), true));
		app.ui.set_viewport(390.0, 844.0, 3.0);
		crate::view::phone::Script::Phone(None)
			.run(&mut app)
			.expect("the phone shell");
		let id = app
			.session
			.stage_host(&format!("tester@{}.ts.net", "m".repeat(60)))
			.expect("host");
		app.session.set_host_state(id, HostState::Connected);
		prefs::open(&mut app, Some(prefs::Page::Hosts));
		app.render();
		prefs::push_host(&mut app.ui, app.prefs.kit, id);
		app.drain_deferred();
		app.render();
		app.ui.update(1000.0);
		app.ui.update(2000.0);

		let rects = |app: &mut Tern, selector: &str| {
			let nodes = app.ui.query_all(selector).expect("selector");
			nodes
				.into_iter()
				.map(|node| app.ui.rect(node).raw())
				.collect::<Vec<_>>()
		};
		let card = rects(&mut app, ".tn-hp-card")[0];
		let address = rects(&mut app, ".tn-hp-meta")[0];
		assert!(
			address.max().x <= card.max().x && address.max().y <= card.max().y,
			"the address {address:?} stays in its card {card:?}"
		);

		let headings = rects(&mut app, ".pf-doc .pf-sec-t:not(:empty)");
		let [connection, name] = [headings[0], *headings.last().expect("the name's heading")];
		assert!(name.h > connection.h, "the name {name:?} wraps under {connection:?}");

		let rows = rects(&mut app, ".pf-doc .ps-row");
		assert!(rows.len() >= 7, "every action shows: {rows:?}");
		assert!(rows.iter().all(|row| row.w >= card.w - 1.0), "full-width rows: {rows:?}");
		assert!(
			rows.array_windows().all(|[a, b]| b.y >= a.max().y - 0.5),
			"rows stack without overlap: {rows:?}"
		);
	}
}
