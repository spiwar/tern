stencil_i18n::catalog! {
	domain: "stencil-net",
	files: ["locales/messages.toml"],
}

#[cfg(test)]
mod tests {
	use stencil_i18n::{Locale, with_locale};

	use super::CATALOG;
	use crate::{
		NetError, Way,
		relay::{RelayError, diag},
	};

	#[test]
	fn validates_catalog() {
		CATALOG.validate().unwrap();
	}

	#[test]
	fn english_and_pseudo_locale() {
		let reason = "raw peer reason";
		let error = NetError::Refused { reason: reason.into() };
		let way_error = "other".parse::<Way>().unwrap_err();
		with_locale(Locale::EN, || {
			assert_eq!(error.to_string(), "refused by the peer: raw peer reason");
			assert_eq!(way_error.to_string(), "a way is `udp:<host>:<port>` or `relay`");
		});
		with_locale(Locale::EN_XA, || {
			let text = error.to_string();
			assert!(text.starts_with("[řëƒüšëð"), "{text}");
			assert!(text.contains(reason), "{text}");
			let text = way_error.to_string();
			assert!(text.starts_with("[à ŵàÿ"), "{text}");
			assert!(text.contains("`udp:<host>:<port>`"), "{text}");
			assert_ne!(diag::hint_localized(&RelayError::NoRelay), diag::PROXY_HINT);
			assert_eq!(diag::hint(&RelayError::NoRelay), diag::PROXY_HINT);
		});
	}
}
