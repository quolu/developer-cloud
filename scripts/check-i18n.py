#!/usr/bin/env python3
"""i18n gate for devcloud-app: registry, catalogs, placeholders, leaks, hardcoded UI text, missing/dead keys. Exit 1 on any problem."""
import json, re, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
APP = ROOT / "crates" / "devcloud-app"
I18N, SRC = APP / "i18n", APP / "src"
EXPECTED = ["ja", "en", "zh-Hans", "zh-Hant", "ko", "es", "es-419", "fr", "fr-CA", "de", "it", "pt-BR", "pt-PT", "nl", "ru", "uk", "pl", "tr", "vi", "th", "id", "ms", "hi", "bn", "ta", "te", "mr", "gu", "kn", "ml", "pa", "ca", "cs", "da", "el", "fi", "hr", "hu", "nb", "ro", "sk", "sl", "sv"]
KANA = re.compile("[\u3040-\u30ff]")
HAN = re.compile("[\u3400-\u9fff]")
PH = re.compile(r"\{([A-Za-z_][A-Za-z0-9_]*)\}")
problems = []
def bad(m): problems.append(m)

# 1. registry
reg = json.loads((I18N / "locales.json").read_text(encoding="utf-8"))
ids = [r["id"] for r in reg]
if ids != EXPECTED: bad(f"locales.json ids differ from the 43 canonical locales: {set(ids) ^ set(EXPECTED) or 'order'}")
if any(r.get("dir") != "ltr" for r in reg): bad("locales.json: every locale must be dir=ltr (0 RTL)")
if any(not r.get("name", "").strip() for r in reg): bad("locales.json: a native name is empty")
rs = (SRC / "i18n.rs").read_text(encoding="utf-8")
m = re.search(r"catalogs!\[([^\]]*)\]", rs)
if not m or re.findall(r'"([^"]+)"', m.group(1)) != ids: bad("i18n.rs catalogs![...] list differs from locales.json")
files = sorted(p.stem for p in I18N.glob("*.json") if p.stem != "locales")
if files != sorted(ids): bad(f"i18n/*.json files differ from the registry: {set(files) ^ set(ids)}")

# 2-4. catalogs
cats = {}
for i in ids:
    try: cats[i] = json.loads((I18N / f"{i}.json").read_text(encoding="utf-8"))
    except Exception as e: bad(f"{i}.json unreadable: {e}")
ja = cats.get("ja", {})
for i, c in cats.items():
    miss, extra = sorted(set(ja) - set(c)), sorted(set(c) - set(ja))
    if miss: bad(f"{i}: missing keys {miss[:5]}{'...' if len(miss) > 5 else ''} ({len(miss)})")
    if extra: bad(f"{i}: extra keys {extra[:5]}")
    for k, v in c.items():
        if not isinstance(v, str) or not v.strip() or v != v.strip(): bad(f"{i}.{k}: empty or untrimmed value")
        elif k in ja and sorted(PH.findall(v)) != sorted(PH.findall(ja[k])): bad(f"{i}.{k}: placeholders {sorted(PH.findall(v))} != ja {sorted(PH.findall(ja[k]))}")
        if i != "ja" and isinstance(v, str):
            if KANA.search(v): bad(f"{i}.{k}: Japanese kana in a non-ja catalog")
            if not i.startswith("zh") and HAN.search(v): bad(f"{i}.{k}: Han characters in a non-ja, non-zh catalog")
        if i not in ("ja", "en") and k in cats.get("en", {}) and isinstance(v, str) and v == cats["en"][k] and re.search(r"[A-Za-z]{4,}", PH.sub("", v)) and k not in ("app.name", "common.failed", "tray.title", "tray.setup_needed", "settings.version", "log.state_changed", "log.error") and i.split("-")[0] not in ("en", "ms", "id", "nl", "de", "fr", "es", "it", "pt", "ca", "da", "nb", "sv", "fi", "ro", "pl", "cs", "sk", "sl", "hr", "hu", "tr", "vi"):
            bad(f"{i}.{k}: identical to English (untranslated?)")

# 5. hardcoded UI text and 6. key usage in Rust sources
UI_CALL = re.compile(r'(?:\.label|\.button|small_button|\.heading|colored_label|selectable_value|radio_value|\.checkbox|selectable_label|hover_text|with_title|set_title|set_text|with_tooltip|Button::new|RichText::new|MenuItem::new)\s*\(?\s*(?:[^()"]*,\s*){0,2}(?:format!\(|if [^{]*\{\s*)?"([^"]*)"')
KEYLIT = re.compile(r'"((?:app|common|tab|wizard|status|dashboard|project|time|settings|logs|tray|err|log)\.[a-z0-9_]+)"')
used, refs = set(), set()
for p in sorted(SRC.glob("*.rs")):
    if p.name == "i18n.rs": continue
    lines = p.read_text(encoding="utf-8").splitlines()
    for n, line in enumerate(lines, 1):
        if line.strip() == "#[cfg(test)]": break
        code = line.split("//")[0] if not re.search(r'"[^"]*//[^"]*"', line) else line
        # fonts.rs holds an OS font file name
        if p.name != "fonts.rs" and (HAN.search(code) or KANA.search(code) or any(ord(ch) > 0x2e80 and ch.isalpha() for ch in code)):  bad(f"{p.name}:{n}: non-ASCII letters in code (use a catalog key)")
        stripped = re.sub(r'\b(?:t|tf)\("[^"]*"', "t(", code)
        stripped = KEYLIT.sub('""', stripped)
        for lit in UI_CALL.findall(stripped):
            if re.search(r"[A-Za-z]{2}", PH.sub("", re.sub(r"\{[^}]*\}", "", lit))): bad(f"{p.name}:{n}: hardcoded UI text {lit!r}")
        for k in KEYLIT.findall(code): used.add(k)
    for k in KEYLIT.findall("\n".join(lines)): refs.add(k)
for k in sorted(refs - set(ja)): bad(f"missing key in ja: {k}")
for k in sorted(set(ja) - used): bad(f"dead key (never referenced in Rust code): {k}")

if problems:
    print("\n".join(problems[:80])); print(f"check-i18n: {len(problems)} problem(s)"); sys.exit(1)
print(f"check-i18n: OK ({len(ids)} LTR locales, {len(ja)} keys each, 0 RTL)")
