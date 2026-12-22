//! Which processes are scanners (refused instead of served). Portable, so the matching is tested on every OS.
use std::collections::HashSet;

/// Image names refused instead of restoring; config.toml `scanner_images` adds to these.
pub const DEFAULT_SCANNERS: &[&str] = &["searchindexer", "searchprotocolhost", "searchfilterhost", "msmpeng", "nissrv", "svchost", "ekrn", "eguiproxy", "egui", "everything", "everything64"];

/// Base name, lowercase, without `.exe`: how both sides are compared.
fn normal(image: &str) -> String {
    let n = image.trim().rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
    n.strip_suffix(".exe").map(str::to_string).unwrap_or(n)
}

pub fn scanner_set(configured: &[String]) -> HashSet<String> {
    DEFAULT_SCANNERS.iter().map(|s| s.to_string()).chain(configured.iter().map(|s| normal(s))).filter(|s| !s.is_empty()).collect()
}

pub fn is_scanner(set: &HashSet<String>, image: &str) -> bool { set.contains(&normal(image)) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configured_names_add_to_the_defaults_with_or_without_exe() {
        let s = scanner_set(&["svchost".into(), "WinAppMcp.EXE".into()]);
        for image in [r"\Device\HarddiskVolume3\Windows\SearchIndexer.exe", r"C:\Program Files\ESET\ekrn.exe", "winappmcp.exe", "Everything64.exe", "svchost.exe"] {
            assert!(is_scanner(&s, image), "{image}");
        }
        for image in ["pwsh.exe", "explorer.exe", "", "notekrn.exe"] { assert!(!is_scanner(&s, image), "{image}"); }
    }
}
