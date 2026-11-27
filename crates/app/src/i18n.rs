//! Localización en inglés (base) y español.

use roostly_core::LocalePreference;

/// Aplica el locale persistido/detectado a rust-i18n.
pub fn apply(preference: LocalePreference) -> &'static str {
    let locale = preference.resolve();
    rust_i18n::set_locale(locale);
    locale
}

/// Traduce una clave dinámica (las claves literales también funcionan).
pub fn t(key: &str) -> String {
    rust_i18n::t!(key).to_string()
}

/// Traduce con un detalle técnico añadido al final.
pub fn with_detail(key: &str, detail: impl std::fmt::Display) -> String {
    format!("{}: {detail}", t(key))
}

/// Traduce una plantilla e interpola variables `%{name}`.
pub fn t_args(key: &str, args: &[(&str, &str)]) -> String {
    let mut text = t(key);
    for (name, value) in args {
        text = text.replace(&format!("%{{{name}}}"), value);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn leaf_keys(value: &serde_yaml::Value, prefix: &str, out: &mut BTreeSet<String>) {
        match value {
            serde_yaml::Value::Mapping(map) => {
                for (key, value) in map {
                    let key = key.as_str().unwrap_or_default();
                    if key.starts_with('_') {
                        continue;
                    }
                    let path = if prefix.is_empty() {
                        key.to_owned()
                    } else {
                        format!("{prefix}.{key}")
                    };
                    leaf_keys(value, &path, out);
                }
            }
            _ => {
                out.insert(prefix.to_owned());
            }
        }
    }

    fn keys(input: &str) -> BTreeSet<String> {
        let value: serde_yaml::Value = serde_yaml::from_str(input).unwrap();
        let mut out = BTreeSet::new();
        leaf_keys(&value, "", &mut out);
        out
    }

    #[test]
    fn locale_key_sets_match() {
        let en = keys(include_str!("../locales/en.yml"));
        let es = keys(include_str!("../locales/es.yml"));
        let missing_es: Vec<_> = en.difference(&es).collect();
        let missing_en: Vec<_> = es.difference(&en).collect();
        assert!(missing_es.is_empty(), "faltan en es: {missing_es:?}");
        assert!(missing_en.is_empty(), "faltan en en: {missing_en:?}");
    }

    #[test]
    fn explicit_locales_resolve() {
        assert_eq!(LocalePreference::En.resolve(), "en");
        assert_eq!(LocalePreference::Es.resolve(), "es");
    }

    #[test]
    fn known_keys_translate() {
        apply(LocalePreference::Es);
        assert_eq!(t("menu.file"), "Archivo");
        apply(LocalePreference::En);
        assert_eq!(t("menu.file"), "File");
    }
}
