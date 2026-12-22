//! Built-in EN/RU localization tables embedded directly in the binary and parsed once.

use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;

const RU_JSON: &str = include_str!("../assets/locales/ru.json");
const EN_JSON: &str = include_str!("../assets/locales/en.json");

static RU_MAP: OnceLock<HashMap<String, String>> = OnceLock::new();
static EN_MAP: OnceLock<HashMap<String, String>> = OnceLock::new();

fn parse_locale(raw: &str) -> HashMap<String, String> {
    serde_json::from_str::<HashMap<String, Value>>(raw)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| Some((k, v.as_str()?.to_string())))
        .collect()
}

fn cached_map(lang: &str) -> &'static HashMap<String, String> {
    match lang {
        "ru" => RU_MAP.get_or_init(|| parse_locale(RU_JSON)),
        _ => EN_MAP.get_or_init(|| parse_locale(EN_JSON)),
    }
}

pub fn locale_map(lang: &str) -> HashMap<String, String> {
    cached_map(lang).clone()
}

pub fn tr(lang: &str, key: &str) -> String {
    cached_map(lang)
        .get(key)
        .cloned()
        .unwrap_or_else(|| key.to_string())
}
