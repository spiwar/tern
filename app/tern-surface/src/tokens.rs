//! Tones, span tokens and omp theme tokens (`docs/src/elements/text.md`)
//! resolved to the surface's CSS classes.
//!
//! Semantic tokens (`muted`, `path`, `ins`, …) become `sf-t-<token>`
//! classes. omp theme tokens (`toolTitle`, `statusLineModel`, …) map to the
//! nearest semantic token, and draw in the host theme's own color for the
//! token when it sets one ([`OmpToken::variable`]): Tern's themes are omp
//! themes, so a heading reads in its theme's `mdHeading`.

/// The tones a node's chrome can take (the common `tone` prop).
pub const TONES: &[&str] =
	&["neutral", "accent", "info", "success", "warning", "error", "pending", "muted", "user"];

macro_rules! semantic_tokens {
	(colored: [$($color:literal),+], plain: [$($plain:literal),+]) => {
		/// Semantic span tokens, each styled by `.sf-t-<token>`.
		pub const TOKENS: &[&str] = &[$($color,)+ $($plain,)+];

		/// The CSS class of a semantic token returned by [`span_classes`].
		pub(crate) fn class(token: &str) -> &'static str {
			match token {
				$($color => concat!("sf-t-", $color),)+
				$($plain => concat!("sf-t-", $plain),)+
				_ => unreachable!("not a semantic token"),
			}
		}

		fn semantic_color(token: &str) -> Option<&'static str> {
			match token {
				$($color => Some(concat!("var(--sf-c-", $color, ")")),)+
				_ => None,
			}
		}
	};
}

semantic_tokens! {
	colored: ["muted", "dim", "accent", "success", "warning", "error", "info", "code", "path", "key", "link", "num", "ins", "del"],
	plain: ["strong", "em", "strike", "pending", "mono", "mark", "typo", "icon", "hide", "title"]
}

/// A theme token and the semantic class its text falls back to.
pub struct OmpToken {
	/// The name in the omp theme.
	pub name:     &'static str,
	/// Its nearest semantic role, empty for an unstyled fallback.
	pub role:     &'static str,
	/// Custom property the host sets on the theme root.
	pub variable: &'static str,
	text:         &'static str,
	fill:         &'static str,
}

macro_rules! omp_tokens {
	(@color $token:literal, "", $fallback:literal) => { concat!("var(--omp-", $token, ", ", $fallback, ")") };
	(@color $token:literal, "strong", $fallback:literal) => { omp_tokens!(@color $token, "", $fallback) };
	(@color $token:literal, $role:literal, $fallback:literal) => {
		concat!("var(--omp-", $token, ", var(--sf-c-", $role, "))")
	};
	($(($token:literal, $role:tt)),+ $(,)?) => {
		/// ThemeColor and ThemeBg mappings, in the order used by theme palettes.
		pub const OMP_TOKENS: &[OmpToken] = &[$(OmpToken {
			name: $token,
			role: $role,
			variable: concat!("--omp-", $token),
			text: omp_tokens!(@color $token, $role, "inherit"),
			fill: omp_tokens!(@color $token, $role, "currentColor"),
		}),+];
	};
}

omp_tokens! {
	("text", ""),
	("accent", "accent"),
	("dim", "dim"),
	("muted", "muted"),
	("error", "error"),
	("success", "success"),
	("warning", "warning"),
	("border", "muted"),
	("borderAccent", "accent"),
	("borderMuted", "dim"),
	("bashMode", "warning"),
	("pythonMode", "info"),
	("btwMode", "accent"),
	("customMessageLabel", "accent"),
	("customMessageText", ""),
	("customMessageBg", ""),
	("mdCode", "code"),
	("mdCodeBlock", "code"),
	("mdCodeBlockBorder", "muted"),
	("mdHeading", "strong"),
	("mdHr", "muted"),
	("mdLink", "link"),
	("mdLinkUrl", "muted"),
	("mdExtensionLink", "link"),
	("mdListBullet", "accent"),
	("mdQuote", "muted"),
	("mdQuoteBorder", "muted"),
	("selectedBg", ""),
	("statusLineBg", ""),
	("statusLineContext", "info"),
	("statusLineCost", "success"),
	("statusLineDirty", "warning"),
	("statusLineGitClean", "success"),
	("statusLineGitDirty", "warning"),
	("statusLineModel", "accent"),
	("statusLineOutput", "muted"),
	("statusLinePath", "path"),
	("statusLineSep", "dim"),
	("statusLineSpend", "muted"),
	("statusLineStaged", "success"),
	("statusLineSubagents", "info"),
	("statusLineUntracked", "muted"),
	("syntaxComment", "muted"),
	("syntaxFunction", "accent"),
	("syntaxKeyword", "info"),
	("syntaxNumber", "num"),
	("syntaxOperator", "muted"),
	("syntaxPunctuation", "muted"),
	("syntaxString", "success"),
	("syntaxType", "info"),
	("syntaxVariable", ""),
	("thinkingText", "muted"),
	("thinkingOff", "dim"),
	("thinkingMinimal", "muted"),
	("thinkingLow", "info"),
	("thinkingMedium", "accent"),
	("thinkingHigh", "warning"),
	("thinkingXhigh", "error"),
	("thinkingMax", "error"),
	("thinkingPersistent", "accent"),
	("toolDiffAdded", "ins"),
	("toolDiffRemoved", "error"),
	("toolDiffContext", "muted"),
	("toolOutput", ""),
	("toolTitle", "strong"),
	("toolErrorBg", ""),
	("toolPendingBg", ""),
	("toolSuccessBg", ""),
	("userMessageBg", ""),
	("userMessageText", ""),
}

/// Whether omp token `token` is a fill (`ThemeBg`: `userMessageBg`,
/// `toolErrorBg`, …): a background, never a text color.
pub fn is_fill(token: &str) -> bool {
	token.ends_with("Bg")
}

/// Non-semantic text tokens use the theme color ahead of their class.
fn omp_token(style: &str) -> Option<&'static OmpToken> {
	style.split_ascii_whitespace().find_map(|name| {
		if is_fill(name) || TOKENS.contains(&name) {
			return None;
		}
		OMP_TOKENS.iter().find(|t| t.name == name)
	})
}

/// The theme's text color reference for the first omp text token.
pub fn theme_color(style: &str) -> Option<&'static str> {
	omp_token(style).map(|t| t.text)
}

fn semantic(token: &str) -> Option<&'static str> {
	TOKENS
		.iter()
		.copied()
		.find(|&t| t == token)
		.or_else(|| OMP_TOKENS.iter().find(|t| t.name == token).map(|t| t.role))
}

/// The classes for span style `s` (space-separated tokens): semantic tokens
/// as `sf-t-<token>`, omp theme tokens mapped to theirs. Unknown tokens are
/// dropped.
pub fn span_classes(style: &str) -> Vec<&'static str> {
	let mut out = Vec::new();
	for token in style.split_ascii_whitespace() {
		if let Some(s) = semantic(token).filter(|s| !s.is_empty())
			&& !out.contains(&s)
		{
			out.push(s);
		}
	}
	out
}

/// The color a span styled `style` draws its text in, as a fill value.
///
/// For `background-color`, `stroke`, a chart's `--chart-c`: a meter part or a
/// chart then reads as the legend swatch that names it. An omp text token
/// wins as it does for text ([`theme_color`], the text color behind it when
/// it maps to no semantic color), then the first semantic color token's
/// `--sf-c-<token>`; `None` when `style` names no color.
pub fn fill_color(style: &str) -> Option<&'static str> {
	omp_token(style).map(|t| t.fill).or_else(|| {
		style
			.split_ascii_whitespace()
			.filter_map(semantic)
			.find_map(semantic_color)
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn omp_tokens_map_to_semantic_classes_and_unknown_tokens_drop() {
		assert_eq!(span_classes("toolDiffAdded strong bogus"), ["ins", "strong"]);
		assert_eq!(span_classes("statusLineModel accent"), ["accent"]);
		assert!(span_classes("userMessageBg text").is_empty());
	}

	#[test]
	fn omp_tokens_take_the_themes_color_over_their_semantic_one() {
		assert_eq!(theme_color("toolDiffAdded"), Some("var(--omp-toolDiffAdded, var(--sf-c-ins))"));
		// `mdHeading` maps to `strong`, which names no color.
		assert_eq!(theme_color("mono mdHeading"), Some("var(--omp-mdHeading, inherit)"));
		assert_eq!(
			theme_color("statusLineModel icon"),
			Some("var(--omp-statusLineModel, var(--sf-c-accent))")
		);
		assert_eq!(theme_color("muted path"), None, "semantic tokens are colored by their classes");
		assert_eq!(theme_color("userMessageBg"), None, "fills never color text");
		assert_eq!(theme_color("x;color:red"), None);
	}

	#[test]
	fn fills_take_the_color_the_same_span_would() {
		assert_eq!(fill_color("warning"), Some("var(--sf-c-warning)"));
		assert_eq!(
			fill_color("customMessageLabel"),
			Some("var(--omp-customMessageLabel, var(--sf-c-accent))")
		);
		assert_eq!(
			fill_color("strong toolDiffAdded muted"),
			Some("var(--omp-toolDiffAdded, var(--sf-c-ins))"),
			"the omp token wins, as on text"
		);
		assert_eq!(
			fill_color("userMessageText"),
			Some("var(--omp-userMessageText, currentColor)"),
			"a token that maps to no color falls back to the text color, never `inherit`"
		);
		assert_eq!(fill_color("strong"), None);
		assert_eq!(fill_color("userMessageBg"), None);
	}
}
