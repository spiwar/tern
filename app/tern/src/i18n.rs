//! Tern's compiled translations and startup language selection.

use stencil_i18n::LanguagePref;

stencil_i18n::catalog! {
	domain: "stencil-tern",
	files: [
		"locales/core.toml",
		"locales/prefs.toml",
		"locales/stage.toml",
		"locales/phone.toml",
		"locales/widgets.toml",
		"locales/sqlite.toml",
		"locales/disasm.toml",
		"locales/git.toml",
		"locales/github.toml",
		"locales/github_list.toml",
		"locales/github_pull.toml",
		"locales/github_run.toml",
		"locales/github_tabs.toml",
		"locales/blocks.toml",
		"locales/files_carly.toml",
		"locales/daemon.toml",
		"locales/cli.toml",
	],
}

/// Initializes localization for a live window or CLI, then applies its language
/// preference.
pub fn init_locale(language: &LanguagePref) {
	init();
	#[cfg(native)]
	{
		static INIT: std::sync::Once = std::sync::Once::new();
		INIT.call_once(|| {
			// Native tools do not go through stencil-window's locale bootstrap.
			if stencil_i18n::system_locales().is_empty() {
				stencil_i18n::set_system_locales(stencil_platform::preferred_languages());
				if let Some(fmt) = stencil_platform::number_format() {
					stencil_i18n::set_system_separators(Some(stencil_i18n::NumberSeparators {
						decimal: fmt.decimal,
						group:   fmt.group,
					}));
				}
			}
			if let Some(path) = crate::settings::config_dir().map(|dir| dir.join("locales"))
				&& let Err(error) = stencil_i18n::load_overlay_dir(&path)
				&& error.kind() != std::io::ErrorKind::NotFound
			{
				tracing::warn!(%error, path = %path.display(), "cannot load Tern locale overlays");
			}
		});
	}
	stencil_i18n::apply_preference(language);
}

#[cfg(test)]
mod tests {
	use stencil_i18n::{Locale, with_locale};

	#[test]
	fn catalog_validates() {
		super::CATALOG.validate().unwrap();
	}

	#[test]
	fn shipped_languages_translate_and_unshipped_falls_back_to_english() {
		let locales = super::CATALOG.locales();
		let shell: serde_json::Map<String, serde_json::Value> =
			serde_json::from_str(include_str!("../../tern-web/bootstrap.json")).unwrap();
		assert_eq!(locales.len(), shell.len());
		for locale in &locales {
			let tag = locale.tag();
			assert!(shell.contains_key(tag), "missing browser bootstrap for {tag}");
			assert!(locale.native_name().is_some(), "missing language name for {tag}");
			let label = super::t_for(locale, "language.label");
			assert!(!label.is_empty(), "empty label for {tag}");
			if tag != "en" {
				assert_ne!(label, "Language", "expected translated label for {tag}");
			}
		}
		let arabic = Locale::parse("ar").unwrap();
		assert!(arabic.is_rtl());
		let unshipped = Locale::parse("sw").unwrap();
		assert_eq!(with_locale(unshipped, || super::t("language.label")), "Language");
	}
}
