// SPDX-License-Identifier: GPL-3.0-or-later

//! Localized UI strings for Japanese and English.
//!
//! Locale data is embedded in the binary as flat dotted TOML keys. Lookups
//! fall back to the key itself so a missing translation is visible but never
//! fatal.

use std::collections::HashMap;

pub use crate::config::Language;

const JA_TOML: &str = include_str!("../locales/ja.toml");
const EN_TOML: &str = include_str!("../locales/en.toml");

/// Localized strings for the active language.
#[derive(Debug, Clone)]
pub struct I18n {
    ja: HashMap<String, String>,
    en: HashMap<String, String>,
    language: Language,
}

impl Language {
    /// Resolve the configured language against an OS locale string.
    ///
    /// `Auto` selects Japanese when the locale starts with `ja` (for example
    /// `ja_JP.UTF-8` or `ja-JP`) and English otherwise. An explicit `Ja` or
    /// `En` setting always wins.
    pub fn resolve(setting: Language, os_locale: Option<&str>) -> Language {
        match setting {
            Language::Ja | Language::En => setting,
            Language::Auto => match os_locale {
                Some(locale) if locale_is_japanese(locale) => Language::Ja,
                _ => Language::En,
            },
        }
    }
}

impl I18n {
    /// Load the embedded locales. `Auto` is treated as English because OS
    /// detection belongs to the caller (`Language::resolve`).
    pub fn new(language: Language) -> I18n {
        I18n {
            ja: parse_locale(JA_TOML, "ja"),
            en: parse_locale(EN_TOML, "en"),
            language: normalize(language),
        }
    }

    /// Switch the active language without reloading the locale data.
    pub fn set_language(&mut self, language: Language) {
        self.language = normalize(language);
    }

    /// The active language. Never `Auto`.
    pub fn language(&self) -> Language {
        self.language
    }

    /// Look up a key, returning the key itself when the translation is missing.
    pub fn t<'a>(&'a self, key: &'a str) -> &'a str {
        self.map().get(key).map(String::as_str).unwrap_or(key)
    }

    /// Look up a key and replace `{name}` placeholders with `args`.
    ///
    /// Placeholders without a matching argument are left unchanged.
    pub fn tf(&self, key: &str, args: &[(&str, &str)]) -> String {
        let template = self.t(key);
        let mut out = String::with_capacity(template.len());
        let mut rest = template;

        while let Some(open) = rest.find('{') {
            out.push_str(&rest[..open]);
            let after_open = &rest[open + 1..];
            let Some(close) = after_open.find('}') else {
                out.push_str(&rest[open..]);
                return out;
            };
            let name = &after_open[..close];
            match args.iter().find(|(arg, _)| *arg == name) {
                Some((_, value)) => out.push_str(value),
                None => {
                    out.push('{');
                    out.push_str(name);
                    out.push('}');
                }
            }
            rest = &after_open[close + 1..];
        }

        out.push_str(rest);
        out
    }

    /// All keys of the active language in sorted order.
    pub fn keys(&self) -> impl Iterator<Item = &str> + '_ {
        let mut keys: Vec<&str> = self.map().keys().map(String::as_str).collect();
        keys.sort_unstable();
        keys.into_iter()
    }

    fn map(&self) -> &HashMap<String, String> {
        match self.language {
            Language::Ja => &self.ja,
            Language::En | Language::Auto => &self.en,
        }
    }
}

fn normalize(language: Language) -> Language {
    match language {
        Language::Auto => Language::En,
        explicit => explicit,
    }
}

fn locale_is_japanese(locale: &str) -> bool {
    locale
        .get(..2)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("ja"))
}

fn parse_locale(text: &str, name: &str) -> HashMap<String, String> {
    toml::from_str(text).unwrap_or_else(|err| panic!("embedded {name} locale is invalid: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn japanese_and_english_have_same_keys() {
        let ja = I18n::new(Language::Ja);
        let en = I18n::new(Language::En);
        assert_eq!(ja.keys().collect::<Vec<_>>(), en.keys().collect::<Vec<_>>());
    }

    #[test]
    fn language_resolution_uses_os_locale_for_auto() {
        assert_eq!(
            Language::resolve(Language::Auto, Some("ja_JP.UTF-8")),
            Language::Ja
        );
        assert_eq!(
            Language::resolve(Language::Auto, Some("en_US.UTF-8")),
            Language::En
        );
        assert_eq!(
            Language::resolve(Language::En, Some("ja_JP.UTF-8")),
            Language::En
        );
        assert_eq!(
            Language::resolve(Language::Ja, Some("en_US.UTF-8")),
            Language::Ja
        );
        assert_eq!(
            Language::resolve(Language::Auto, Some("ja-JP")),
            Language::Ja
        );
    }

    #[test]
    fn missing_key_returns_key() {
        let i = I18n::new(Language::En);
        assert_eq!(i.t("does.not.exist"), "does.not.exist");
    }

    #[test]
    fn format_replaces_placeholders() {
        let i = I18n::new(Language::En);
        assert_eq!(
            i.tf("notify.disk_low", &[("gb", "3.2")]),
            "Free space is low (3.2 GB). Recording stopped."
        );
    }

    #[test]
    fn unknown_placeholders_are_left_untouched() {
        let i = I18n::new(Language::En);
        assert_eq!(
            i.tf("notify.disk_low", &[]),
            "Free space is low ({gb} GB). Recording stopped."
        );
        assert_eq!(
            i.tf("notify.disk_low", &[("other", "x")]),
            "Free space is low ({gb} GB). Recording stopped."
        );
    }

    #[test]
    fn japanese_disk_low_keeps_placeholder() {
        let i = I18n::new(Language::Ja);
        assert!(i.t("notify.disk_low").contains("{gb}"));
        assert!(i.tf("notify.disk_low", &[("gb", "3.2")]).contains("3.2"));
    }

    #[test]
    fn required_keys_exist_in_both_languages() {
        const KEYS: &[&str] = &[
            "app.name",
            "tray.idle",
            "tray.recording",
            "tray.error",
            "tray.start",
            "tray.stop",
            "tray.settings",
            "tray.open_folder",
            "tray.quit",
            "notify.start_failed",
            "notify.input_lost",
            "notify.disk_low",
            "notify.disk_check_failed",
            "notify.finalize_failed",
            "notify.other_error",
            "notify.already_recording",
            "notify.busy",
            "notify.invalid_config",
            "notify.save_failed",
            "notify.osc_unavailable",
            "chatbox.start",
            "chatbox.stop",
        ];
        for language in [Language::Ja, Language::En] {
            let i = I18n::new(language);
            for key in KEYS {
                assert_ne!(i.t(key), *key, "{key} is missing for {language:?}");
            }
        }
    }

    #[test]
    fn keys_are_sorted() {
        let i = I18n::new(Language::En);
        let keys: Vec<_> = i.keys().collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        assert_eq!(keys, sorted);
        assert!(keys.contains(&"app.name"));
    }

    #[test]
    fn switching_language_updates_lookup() {
        let mut i = I18n::new(Language::En);
        assert_eq!(i.language(), Language::En);
        assert_eq!(i.t("tray.idle"), "Idle");
        i.set_language(Language::Ja);
        assert_eq!(i.language(), Language::Ja);
        assert_eq!(i.t("tray.idle"), "待機中");
    }

    #[test]
    fn auto_language_defaults_to_english() {
        let i = I18n::new(Language::Auto);
        assert_eq!(i.language(), Language::En);
        assert_eq!(Language::resolve(Language::Auto, None), Language::En);
        assert_eq!(
            Language::resolve(Language::Auto, Some("fr_FR.UTF-8")),
            Language::En
        );
    }
}
