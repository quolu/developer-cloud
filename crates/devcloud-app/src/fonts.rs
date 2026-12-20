//! OS-installed fallback fonts for egui, so no script renders as boxes. Only egui's small default fonts are bundled (licences: packaging/notices/).
//! Only the fonts for the active language are loaded (the language picker also loads every script so each native name is readable).
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Script { Latin, Ja, Hans, Hant, Ko, Thai, Vi, Deva, Beng, Taml, Telu, Gujr, Knda, Mlym, Guru }

const ALL: [Script; 14] = [Script::Ja, Script::Hans, Script::Hant, Script::Ko, Script::Thai, Script::Vi, Script::Deva, Script::Beng, Script::Taml, Script::Telu, Script::Gujr, Script::Knda, Script::Mlym, Script::Guru];

/// Other Latin, Cyrillic and Greek are covered by egui's built-in font.
pub fn script_of(locale: &str) -> Script {
    match locale { "ja" => Script::Ja, "zh-Hans" => Script::Hans, "zh-Hant" => Script::Hant, "ko" => Script::Ko, "th" => Script::Thai, "vi" => Script::Vi, // egui's built-in font lacks Vietnamese's stacked-mark letters (U+1EA0..U+1EF9)
     "hi" | "mr" => Script::Deva, "bn" => Script::Beng, "ta" => Script::Taml, "te" => Script::Telu, "gu" => Script::Gujr, "kn" => Script::Knda, "ml" => Script::Mlym, "pa" => Script::Guru, _ => Script::Latin }
}

/// (lowercase file-name prefix, face index inside a .ttc). Earlier entries win.
type Want = (&'static str, u32);

fn wanted(s: Script) -> Vec<Want> {
    if cfg!(target_os = "macos") { wanted_mac(s) } else if cfg!(windows) { wanted_win(s) } else { wanted_linux(s) }
}

fn wanted_mac(s: Script) -> Vec<Want> {
        match s {
            // APFS stores the name decomposed (NFD): ギ = キ + U+3099, so list both spellings
            Script::Ja => vec![("ヒラキ\u{3099}ノ角コ\u{3099}シック w3", 0), ("ヒラギノ角ゴシック w3", 0), ("hiragino sans w3", 0), ("hiragino sans gb", 0)],
            Script::Hans => vec![("hiragino sans gb", 0), ("pingfang", 0), ("stheiti light", 0)],
            Script::Hant => vec![("pingfang", 0), ("stheiti medium", 0), ("hiragino sans gb", 0)],
            Script::Ko => vec![("applesdgothicneo", 0), ("applegothic", 0)],
            Script::Thai => vec![("thonburi", 0), ("ayuthaya", 0)],
            Script::Vi | Script::Latin => vec![("sfns.ttf", 0), ("helvetica.ttc", 0), ("arial.ttf", 0)],
            Script::Deva => vec![("kohinoor.ttc", 0), ("devanagari sangam mn", 0), ("itfdevanagari", 0)],
            Script::Beng => vec![("kohinoorbangla", 0), ("bangla sangam mn", 0)],
            Script::Taml => vec![("tamil sangam mn", 0), ("inaimathi", 0)],
            Script::Telu => vec![("kohinoortelugu", 0), ("telugu sangam mn", 0)],
            Script::Gujr => vec![("kohinoorgujarati", 0), ("gujarati sangam mn", 0)],
            Script::Knda => vec![("notosanskannada", 0), ("kannada sangam mn", 0)],
            Script::Mlym => vec![("malayalam sangam mn", 0)],
            Script::Guru => vec![("gurmukhi sangam mn", 0), ("gurmukhi mn", 0)],
        }
}

fn wanted_win(s: Script) -> Vec<Want> {
        match s {
            Script::Ja => vec![("yugothr", 0), ("meiryo.ttc", 0), ("msgothic", 0)],
            Script::Hans => vec![("msyh", 0), ("simsun", 0)],
            Script::Hant => vec![("msjh", 0), ("mingliu", 0)],
            Script::Ko => vec![("malgun.ttf", 0), ("gulim", 0)],
            Script::Thai => vec![("leelawui", 0), ("tahoma.ttf", 0)],
            Script::Vi | Script::Latin => vec![("segoeui.ttf", 0), ("arial.ttf", 0)],
            _ => vec![("nirmala.ttc", 0), ("nirmala.ttf", 0), ("segoeui.ttf", 0)], // Nirmala UI covers every Indic script
        }
}

fn wanted_linux(s: Script) -> Vec<Want> {
    let noto = |p: &'static str| (p, 0);
        match s {
            Script::Vi | Script::Latin => vec![("notosans-regular", 0), ("notosans-", 0), ("dejavusans.ttf", 0), ("ubuntu-", 0)],
            Script::Ja => vec![("notosanscjkjp", 0), ("notosanscjk-", 0), ("notosansjp", 0), ("sourcehansansjp", 0), ("ipag", 0), ("takao", 0), ("wqy-", 0), ("droidsansfallback", 0)],
            Script::Hans => vec![("notosanscjksc", 0), ("notosanscjk-", 2), ("notosanssc", 0), ("sourcehansanssc", 0), ("wqy-", 0), ("droidsansfallback", 0)],
            Script::Hant => vec![("notosanscjktc", 0), ("notosanscjk-", 3), ("notosanstc", 0), ("sourcehansanstc", 0), ("wqy-", 0), ("droidsansfallback", 0)],
            Script::Ko => vec![("notosanscjkkr", 0), ("notosanscjk-", 1), ("notosanskr", 0), ("nanumgothic", 0), ("undotum", 0)],
            Script::Thai => vec![noto("notosansthai-"), noto("notosansthai["), noto("notosansthaiui"), noto("garuda"), noto("loma"), noto("waree")],
            Script::Deva => vec![noto("notosansdevanagari-"), noto("notosansdevanagari["), noto("notosansdevanagariui"), noto("lohit-devanagari"), noto("mukta-")],
            Script::Beng => vec![noto("notosansbengali-"), noto("notosansbengali["), noto("notosansbengaliui"), noto("lohit-bengali")],
            Script::Taml => vec![noto("notosanstamil-"), noto("notosanstamil["), noto("notosanstamilui"), noto("lohit-tamil")],
            Script::Telu => vec![noto("notosanstelugu-"), noto("notosanstelugu["), noto("notosansteluguui"), noto("lohit-telugu")],
            Script::Gujr => vec![noto("notosansgujarati-"), noto("notosansgujarati["), noto("notosansgujaratiui"), noto("lohit-gujarati")],
            Script::Knda => vec![noto("notosanskannada-"), noto("notosanskannada["), noto("notosanskannadaui"), noto("lohit-kannada")],
            Script::Mlym => vec![noto("notosansmalayalam-"), noto("notosansmalayalam["), noto("notosansmalayalamui"), noto("lohit-malayalam")],
            Script::Guru => vec![noto("notosansgurmukhi-"), noto("notosansgurmukhi["), noto("notosansgurmukhiui"), noto("lohit-gurmukhi")],
        }
}

fn font_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if cfg!(target_os = "macos") {
        let mut v: Vec<PathBuf> = ["/System/Library/Fonts", "/System/Library/Fonts/Supplemental", "/Library/Fonts"].iter().map(PathBuf::from).collect();
        v.extend(home.map(|h| h.join("Library/Fonts")));
        v
    } else if cfg!(windows) {
        vec![PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts")]
    } else {
        let mut v: Vec<PathBuf> = ["/usr/share/fonts", "/usr/local/share/fonts"].iter().map(PathBuf::from).collect();
        if let Some(h) = home { v.push(h.join(".local/share/fonts")); v.push(h.join(".fonts")); }
        v
    }
}

/// Every .ttf/.otf/.ttc under the font folders (bounded walk, no extra dependency).
fn scan(dirs: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let (mut out, mut stack) = (vec![], dirs.iter().map(|d| (d.clone(), 0)).collect::<Vec<_>>());
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() { if depth < 6 { stack.push((p, depth + 1)); } continue; }
            let name = e.file_name().to_string_lossy().to_lowercase();
            if [".ttf", ".otf", ".ttc"].iter().any(|x| name.ends_with(x)) && out.len() < 50_000 { out.push((name, p)); }
        }
    }
    out.sort();
    out
}

const WEIGHTS: [&str; 9] = ["bold", "italic", "oblique", "thin", "black", "medium", "semi", "extra", "condensed"];

fn pick(files: &[(String, PathBuf)], script: Script) -> Option<(PathBuf, u32)> {
    for (pre, idx) in wanted(script) {
        let regular = |n: &str| !WEIGHTS.iter().any(|w| n.contains(w)) && !n.contains("light");
        let hit = files.iter().find(|(n, _)| n.starts_with(pre) && regular(n)).or_else(|| files.iter().find(|(n, _)| n.starts_with(pre)));
        if let Some((n, p)) = hit { return Some((p.clone(), if n.ends_with(".ttc") { idx } else { 0 })); }
    }
    None
}

/// Fonts to add for `locale` (and for every script when `all`), each file once.
pub fn plan(locale: &str, all: bool, dirs: &[PathBuf]) -> Vec<(Script, PathBuf, u32)> {
    let scripts: Vec<Script> = if all { let mut v = vec![script_of(locale)]; v.extend(ALL); v } else { vec![script_of(locale)] };
    let files = scan(dirs);
    let mut out: Vec<(Script, PathBuf, u32)> = vec![];
    for s in scripts {
        if let Some((p, i)) = pick(&files, s) { if !out.iter().any(|o| o.1 == p) { out.push((s, p, i)); } }
    }
    out
}

/// Replaces the context's fonts: egui's defaults plus the planned OS fonts as the end of the Proportional and Monospace chains.
pub fn install(ctx: &egui::Context, locale: &str, all: bool) {
    let mut defs = egui::FontDefinitions::default();
    let mut primary: Option<Script> = None;
    for (s, path, index) in plan(locale, all, &font_dirs()) {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let name = format!("os-{s:?}");
        let mut data = egui::FontData::from_owned(bytes);
        data.index = index;
        defs.font_data.insert(name.clone(), std::sync::Arc::new(data));
        // The locale's own UI font goes first so Latin, digits and CJK share one baseline and weight; egui's fonts stay behind it for symbols and emoji.
        let first = primary.is_none();
        primary.get_or_insert(s);
        let prop = defs.families.entry(egui::FontFamily::Proportional).or_default();
        if first { prop.insert(0, name.clone()); } else { prop.push(name.clone()); }
        defs.families.entry(egui::FontFamily::Monospace).or_default().push(name.clone());
    }
    ctx.set_fonts(defs);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_locale_maps_to_a_script_and_cjk_picks_the_right_face() {
        assert_eq!(script_of("en"), Script::Latin);
        assert_eq!(script_of("ru"), Script::Latin);
        assert_eq!(script_of("zh-Hant"), Script::Hant);
        assert_eq!(script_of("mr"), Script::Deva);
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("sub");
        std::fs::create_dir(&f).unwrap();
        for n in ["NotoSansCJK-Bold.ttc", "NotoSansCJK-Regular.ttc", "NotoSansThai-Regular.ttf", "NotoSansDevanagari[wdth,wght].ttf"] { std::fs::write(f.join(n), b"x").unwrap(); }
        if cfg!(not(any(target_os = "macos", windows))) {
            let p = plan("zh-Hant", false, &[d.path().into()]);
            assert_eq!((p.len(), p[0].2), (1, 3), "Traditional Chinese = face 3 of Noto CJK, regular weight");
            assert!(p[0].1.ends_with("NotoSansCJK-Regular.ttc"));
            let all = plan("en", true, &[d.path().into()]);
            let names: Vec<_> = all.iter().map(|x| x.1.file_name().unwrap().to_string_lossy().into_owned()).collect();
            assert_eq!(names.len(), 3, "one CJK file, Thai and Devanagari: {names:?}");
        }
        assert!(plan("en", false, &[d.path().into()]).is_empty());
    }

    fn files(names: &[&str]) -> Vec<(String, PathBuf)> { names.iter().map(|n| (n.to_lowercase(), PathBuf::from(n))).collect() }

    #[test]
    fn vietnamese_has_its_own_script_in_every_os_table() {
        assert_eq!(script_of("vi"), Script::Vi);
        assert!(ALL.contains(&Script::Vi));
        for w in [wanted_mac(Script::Vi), wanted_win(Script::Vi), wanted_linux(Script::Vi)] { assert!(!w.is_empty()); }
    }

    #[test]
    fn mac_names_match_nfd_japanese_and_each_kohinoor_file_serves_one_script() {
        let on_disk = files(&["ヒラキ\u{3099}ノ角コ\u{3099}シック W3.ttc", "Hiragino Sans GB.ttc", "Kohinoor.ttc", "KohinoorBangla.ttc", "KohinoorGujarati.ttc", "KohinoorTelugu.ttc"]);
        let pick_mac = |s| wanted_mac(s).into_iter().find_map(|(pre, _)| on_disk.iter().find(|(n, _)| n.starts_with(pre)).map(|(_, p)| p.display().to_string()));
        assert_eq!(pick_mac(Script::Ja).unwrap(), "ヒラキ\u{3099}ノ角コ\u{3099}シック W3.ttc", "Hiragino Kaku Gothic, not the Chinese GB font");
        let picked: Vec<_> = [Script::Deva, Script::Beng, Script::Telu, Script::Gujr].map(|s| pick_mac(s).unwrap()).into();
        assert_eq!(picked, ["Kohinoor.ttc", "KohinoorBangla.ttc", "KohinoorTelugu.ttc", "KohinoorGujarati.ttc"]);
    }

    #[test]
    fn install_never_panics_on_this_machine() {
        let ctx = egui::Context::default();
        for l in ["ja", "ko", "th", "hi", "en"] { install(&ctx, l, l == "hi"); }
    }
}
