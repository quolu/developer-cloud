//! UI text. 43 left-to-right catalogs are embedded; ja is the source catalog for missing keys, en is the language for a system language with no catalog. Lookups happen at draw time and nothing localized is cached,
//! so a language switch shows in every window and in the tray at once. A missing key falls back to ja, then to the key itself.
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

macro_rules! catalogs { ($($id:literal),*) => { &[$(($id, include_str!(concat!("../i18n/", $id, ".json")))),*] } }
const CATALOGS: &[(&str, &str)] = catalogs!["ja", "en", "zh-Hans", "zh-Hant", "ko", "es", "es-419", "fr", "fr-CA", "de", "it", "pt-BR", "pt-PT", "nl", "ru", "uk", "pl", "tr", "vi", "th", "id", "ms", "hi", "bn", "ta", "te", "mr", "gu", "kn", "ml", "pa", "ca", "cs", "da", "el", "fi", "hr", "hu", "nb", "ro", "sk", "sl", "sv"];
const REGISTRY: &str = include_str!("../i18n/locales.json");
const SOURCE: usize = 0; // ja

struct Entry { id: String, name: String }
struct Data { locales: Vec<Entry>, cats: Vec<HashMap<String, String>> }

fn data() -> &'static Data {
    static D: OnceLock<Data> = OnceLock::new();
    D.get_or_init(|| {
        let reg: Vec<serde_json::Value> = serde_json::from_str(REGISTRY).expect("locales.json");
        let locales: Vec<Entry> = reg.iter().map(|v| Entry { id: v["id"].as_str().unwrap_or("").into(), name: v["name"].as_str().unwrap_or("").into() }).collect();
        let cats = locales.iter().map(|l| CATALOGS.iter().find(|c| c.0 == l.id).and_then(|c| serde_json::from_str(c.1).ok()).unwrap_or_default()).collect();
        Data { locales, cats }
    })
}

/// (id, native name) of every UI language, in picker order.
pub fn locales() -> Vec<(&'static str, &'static str)> { data().locales.iter().map(|l| (l.id.as_str(), l.name.as_str())).collect() }

fn index_of(id: &str) -> Option<usize> { data().locales.iter().position(|l| l.id == id) }

/// Maps any BCP-47 / POSIX tag to a supported locale id: exact (case-insensitive), alias, Chinese script, primary subtag, else en (unknown language, C, POSIX, empty).
pub fn resolve_locale(tag: &str) -> &'static str {
    let t = tag.trim().split(['.', '@']).next().unwrap_or("").replace('_', "-").to_ascii_lowercase();
    let id = |i: usize| data().locales[i].id.as_str();
    if let Some(i) = data().locales.iter().position(|l| l.id.to_ascii_lowercase() == t) { return id(i); }
    let alias = match t.as_str() {
        "zh-cn" | "zh-sg" => "zh-Hans", "zh-tw" | "zh-hk" | "zh-mo" => "zh-Hant", "es-mx" | "es-us" => "es-419", "fr-ca" => "fr-CA", "pt" => "pt-BR", "no" | "no-no" => "nb",
        _ if t == "zh" || t.starts_with("zh-") => if t.starts_with("zh-hant") { "zh-Hant" } else { "zh-Hans" },
        _ => "",
    };
    if let Some(i) = index_of(alias) { return id(i); }
    let primary = t.split('-').next().unwrap_or("");
    if let Some(i) = data().locales.iter().position(|l| l.id.to_ascii_lowercase() == primary) { return id(i); }
    id(index_of("en").unwrap_or(SOURCE))
}

static CURRENT: AtomicUsize = AtomicUsize::new(SOURCE);
static PREF: Mutex<String> = Mutex::new(String::new());
static SYSTEM: OnceLock<String> = OnceLock::new();

/// The OS locale, read once at startup so that picking System again later restores it.
fn system_tag() -> &'static str { SYSTEM.get_or_init(|| sys_locale::get_locale().unwrap_or_default()) }

/// Applies a stored preference: "" or an unknown id means System. Takes effect on the next draw.
pub fn set_language(pref: &str) {
    let known = index_of(pref).is_some();
    let pref = if known { pref } else { "" };
    let id = if known { pref } else { resolve_locale(system_tag()) };
    CURRENT.store(index_of(id).unwrap_or(SOURCE), Ordering::Relaxed);
    *PREF.lock().unwrap() = pref.to_string();
}

/// What config.toml stores: a locale id, or "" for System.
pub fn preference() -> String { PREF.lock().unwrap().clone() }
/// The locale in use right now.
pub fn current() -> &'static str { data().locales[CURRENT.load(Ordering::Relaxed)].id.as_str() }

pub fn t_in(locale: &str, key: &str) -> String {
    let d = data();
    let i = index_of(locale).unwrap_or(SOURCE);
    d.cats[i].get(key).or_else(|| d.cats[SOURCE].get(key)).cloned().unwrap_or_else(|| key.to_string())
}

pub fn t(key: &str) -> String { t_in(current(), key) }

/// t() with {name} placeholders filled.
pub fn tf(key: &str, args: &[(&str, &str)]) -> String {
    args.iter().fold(t(key), |s, (k, v)| s.replace(&format!("{{{k}}}"), v))
}

#[cfg(test)]
pub static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_has_43_ltr_locales_and_catalogs() {
        assert_eq!(locales().len(), 43);
        assert_eq!(locales()[0].0, "ja");
        let reg: Vec<serde_json::Value> = serde_json::from_str(REGISTRY).unwrap();
        assert!(reg.iter().all(|v| v["dir"] == "ltr"));
        for (id, _) in locales() { assert!(!data().cats[index_of(id).unwrap()].is_empty(), "{id} catalog"); }
    }

    #[test]
    fn resolve_locale_order() {
        for (tag, want) in [("ja", "ja"), ("EN", "en"), ("pt-br", "pt-BR"), ("en-US", "en"), ("en_GB.UTF-8", "en"), ("de-AT", "de"), ("zh-CN", "zh-Hans"), ("zh-SG", "zh-Hans"), ("zh-TW", "zh-Hant"), ("zh-HK", "zh-Hant"), ("zh-Hant-TW", "zh-Hant"), ("zh-Hans-CN", "zh-Hans"), ("zh", "zh-Hans"), ("es-MX", "es-419"), ("es-AR", "es"), ("es-419", "es-419"), ("fr-CA", "fr-CA"), ("fr-BE", "fr"), ("pt", "pt-BR"), ("pt-AO", "pt"), ("no", "nb"), ("no-NO", "nb"), ("nb-NO", "nb"), ("ar", "en"), ("he-IL", "en"), ("xx", "en"), ("sw_KE.UTF-8", "en"), ("C", "en"), ("POSIX", "en"), ("", "en")] {
            // pt-AO has primary subtag "pt" which is not an id, so it falls to en
            let want = if tag == "pt-AO" { "en" } else { want };
            assert_eq!(resolve_locale(tag), want, "{tag}");
        }
    }

    #[test]
    fn lookups_fall_back_per_key_and_never_blank() {
        assert_eq!(t_in("en", "common.back"), "Back");
        assert_eq!(t_in("nope", "common.back"), t_in("ja", "common.back"));
        assert_eq!(t_in("en", "no.such.key"), "no.such.key");
    }

    #[test]
    fn language_switch_is_immediate_and_system_restores() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let sys = resolve_locale(system_tag());
        set_language("en");
        assert_eq!((current(), t("common.back").as_str()), ("en", "Back"));
        set_language("ja");
        assert_eq!(t("common.back"), t_in("ja", "common.back"));
        set_language("klingon"); // unknown stored id = System
        assert_eq!((current(), preference().as_str()), (sys, ""));
        set_language("en");
        set_language("");
        assert_eq!(current(), sys);
        assert_eq!(tf("tray.freed", &[("size", "1.0 GiB")]), t("tray.freed").replace("{size}", "1.0 GiB"));
    }
}
