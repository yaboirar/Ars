//! Local interface translations. Filename indexes and user-entered paths stay literal.
use eframe::egui::{Context, FontData, FontDefinitions, FontFamily, FontTweak, Id};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
};
pub const LANGUAGES: &[(&str, &str)] = &[
    ("en-US", "English (US)"),
    ("hi", "Hindi"),
    ("ru", "Russian"),
    ("es", "Spanish"),
    ("pt", "Portuguese"),
    ("tr", "Turkish"),
    ("de", "German"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("zh-Hans", "Chinese (Simplified)"),
    ("ar", "Arabic (Modern Standard)"),
];
const CODES: &[&str] = &[
    "ru", "es", "pt", "tr", "de", "ja", "ko", "zh-Hans", "ar", "hi",
];
fn mirror_bidi_bracket(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        _ => c,
    }
}
fn arabic_display_line(shaped: &str) -> String {
    let bidi = unicode_bidi::BidiInfo::new(shaped, Some(unicode_bidi::Level::rtl()));
    let mut lines = Vec::with_capacity(bidi.paragraphs.len());
    for p in &bidi.paragraphs {
        let (levels, runs) = bidi.visual_runs(p, p.range.clone());
        let mut out = String::with_capacity(p.range.len());
        for run in runs {
            let slice = &bidi.text[run.clone()];
            if levels[run.start].is_rtl() {
                for ch in slice.chars().rev() {
                    out.push(mirror_bidi_bracket(ch));
                }
            } else {
                out.push_str(slice);
            }
        }
        lines.push(out);
    }
    lines.join("\n").replace(['\u{2066}', '\u{2069}'], "")
}
fn arabic_reshape(text: &str) -> String {
    arabic_reshaper::arabic_reshape(text).replace("{count}", "\u{2066}{count}\u{2069}")
}
fn arabic_display(text: &str) -> String {
    arabic_display_line(&arabic_reshape(text))
}
/// Visually reorder Devanagari short-i matra (`ि`, U+093F) before its preceding
/// consonant cluster so it displays readably without HarfBuzz shaping.
fn devanagari_display(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let is_dev_consonant =
        |c: char| ('\u{0915}'..='\u{0939}').contains(&c) || ('\u{0958}'..='\u{095F}').contains(&c);
    while i < chars.len() {
        if chars[i] == '\u{093F}' && !out.is_empty() {
            // Walk back across the preceding consonant (+ optional nukta) and any halant-linked conjuncts.
            let mut prefix: Vec<char> = out.chars().collect();
            let mut start = prefix.len();
            if start > 0 && prefix[start - 1] == '\u{093C}' {
                start -= 1;
            }
            if start > 0 && is_dev_consonant(prefix[start - 1]) {
                start -= 1;
                while start >= 2 && prefix[start - 1] == '\u{094D}' {
                    let mut c_pos = start - 2;
                    if c_pos > 0 && prefix[c_pos] == '\u{093C}' {
                        c_pos -= 1;
                    }
                    if is_dev_consonant(prefix[c_pos]) {
                        start = c_pos;
                    } else {
                        break;
                    }
                }
                prefix.insert(start, '\u{093F}');
                out = prefix.into_iter().collect();
                i += 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}
/// Reads the translations. In them `{@Clear}` stands for what the Clear button is called in that
/// language, so a text that mentions a button always says what is on the screen.
fn translations() -> HashMap<String, Vec<String>> {
    let table: HashMap<String, Vec<String>> =
        serde_json::from_str(include_str!("../assets/locales.json"))
            .expect("Embedded translations");
    let with_names = |text: &str, language: usize| {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some((before, tail)) = rest.split_once("{@") {
            let (name, after) = tail.split_once('}').unwrap_or((tail, ""));
            out.push_str(before);
            out.push_str(table.get(name).map_or(name, |names| &names[language]));
            rest = after;
        }
        out.push_str(rest);
        out
    };
    let translate = |texts: &Vec<String>| {
        let texts = texts.iter().enumerate();
        texts.map(|(i, text)| with_names(text, i)).collect()
    };
    let all = table.iter();
    all.map(|(key, texts)| (key.clone(), translate(texts)))
        .collect()
}
static ARABIC_LOGICAL: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    translations()
        .into_iter()
        .map(|(k, v)| (k, arabic_reshape(&v[8])))
        .collect()
});
static TEXT: LazyLock<HashMap<String, Vec<String>>> = LazyLock::new(|| {
    let mut table = translations();
    for values in table.values_mut() {
        values[8] = arabic_display(&values[8]);
        values[9] = devanagari_display(&values[9]);
    }
    table
});
const AR_LANGUAGE_ID: usize = 9; // "ar" is index 8 in CODES (1-based temp ID).
pub fn is_rtl(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<usize>(Id::new("interface_language"))) == Some(AR_LANGUAGE_ID)
}
pub fn tr_wrapped(
    painter: &eframe::egui::Painter,
    ctx: &Context,
    key: &str,
    font: eframe::egui::FontId,
    color: eframe::egui::Color32,
    max_width: f32,
) -> Arc<eframe::egui::Galley> {
    if !is_rtl(ctx) {
        return painter.layout(tr(ctx, key).to_owned(), font, color, max_width);
    }
    let Some(logical) = ARABIC_LOGICAL.get(key) else {
        return painter.layout(key.to_owned(), font, color, max_width);
    };
    let mut visual_lines = Vec::new();
    for para in logical.split('\n') {
        let words: Vec<&str> = para.split_whitespace().collect();
        if words.is_empty() {
            visual_lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in words {
            if current.is_empty() {
                current.push_str(word);
                continue;
            }
            let mut candidate = String::with_capacity(current.len() + 1 + word.len());
            candidate.push_str(&current);
            candidate.push(' ');
            candidate.push_str(word);
            let visual_candidate = arabic_display_line(&candidate);
            let width = painter
                .layout_no_wrap(visual_candidate, font.clone(), color)
                .size()
                .x;
            if width <= max_width {
                current = candidate;
            } else {
                visual_lines.push(arabic_display_line(&current));
                current = word.to_owned();
            }
        }
        if !current.is_empty() {
            visual_lines.push(arabic_display_line(&current));
        }
    }
    painter.layout(visual_lines.join("\n"), font, color, f32::INFINITY)
}
pub fn language_name(code: &str) -> &'static str {
    LANGUAGES
        .iter()
        .find(|(key, _)| *key == code)
        .unwrap_or(&LANGUAGES[0])
        .1
}
pub fn tr<'a>(ctx: &Context, key: &'a str) -> &'a str {
    let language = ctx
        .data(|d| d.get_temp::<usize>(Id::new("interface_language")))
        .unwrap_or(0);
    if language == 0 {
        return key;
    }
    TEXT.get(key)
        .and_then(|v| v.get(language - 1))
        .map(String::as_str)
        .unwrap_or(key)
}
/// Messages the video tools fill in before the app shows them.
const FILLED_IN: [&str; 20] = [
    "Subtitles will be adjusted for {format}.",
    "This file ends in .{ext}, but the video inside is a different type. Fix saves it properly.",
    "{format} can't hold this video. Try {other}.",
    "{format} can't hold this audio. Try {other}.",
    "{format} files cannot hold added subtitles. Change the format to MKV or MP4 first.",
    "Not enough free space in output folder (need {need}, have {have}).",
    "This video could not be processed. ({reason})",
    "The new video did not pass the check, so the original was kept. ({reason})",
    "The original could not go to the Recycle Bin. It was kept as {name}.",
    "{count} subtitle files saved.",
    "Track {count}",
    "The settings could not be saved. ({reason})",
    "Your change could not be saved. ({reason})",
    "Nothing was renamed. ({reason})",
    "Some files could not be renamed back. Click Undo last batch. ({reason})",
    "There is already a file called {name}.",
    "{count} new names are already taken.",
    "There is no tag called [{name}].",
    "{name} was changed or moved since, so nothing was undone.",
    "{name} is gone. Click refresh to update the list.",
];

/// Translates a message that may already have a name or a number in it.
pub fn tr_message(ctx: &Context, message: &str) -> String {
    for template in FILLED_IN {
        if let Some(values) = values_in(template, message) {
            let mut text = tr(ctx, template).to_owned();
            for (name, value) in values {
                text = text.replace(name, value);
            }
            return text;
        }
    }
    tr(ctx, message).to_owned()
}

/// The names in a template with what stands in their place in `message`, or `None` when the
/// message was not made from it.
fn values_in<'a>(template: &'a str, message: &'a str) -> Option<Vec<(&'a str, &'a str)>> {
    let mut values = Vec::new();
    let (mut pattern, mut rest) = (template, message);
    while let Some(open) = pattern.find('{') {
        rest = rest.strip_prefix(&pattern[..open])?;
        let close = open + pattern[open..].find('}')? + 1;
        let name = &pattern[open..close];
        pattern = &pattern[close..];
        let fixed = &pattern[..pattern.find('{').unwrap_or(pattern.len())];
        // The last one ends where the message does, whatever is written in it.
        let end = if fixed.len() == pattern.len() {
            rest.strip_suffix(fixed)?.len()
        } else {
            rest.find(fixed)?
        };
        values.push((name, &rest[..end]));
        rest = &rest[end..];
    }
    (rest == pattern).then_some(values)
}

pub const FAMILY_BRAND: &str = "brand";
pub const FAMILY_HEADING: &str = "heading";
pub const FAMILY_SEMIBOLD: &str = "semibold";

static ALLO_REGULAR: LazyLock<Arc<FontData>> = LazyLock::new(|| {
    Arc::new(FontData::from_static(include_bytes!(
        "../assets/fonts/allo/Allo-Regular.otf"
    )))
});
static ALLO_SEMIBOLD: LazyLock<Arc<FontData>> = LazyLock::new(|| {
    Arc::new(FontData::from_static(include_bytes!(
        "../assets/fonts/allo/Allo-SemiBold.otf"
    )))
});
static ALLO_BOLD: LazyLock<Arc<FontData>> = LazyLock::new(|| {
    Arc::new(FontData::from_static(include_bytes!(
        "../assets/fonts/allo/Allo-Bold.otf"
    )))
});
static ALLO_EXTRABOLD: LazyLock<Arc<FontData>> = LazyLock::new(|| {
    Arc::new(FontData::from_static(include_bytes!(
        "../assets/fonts/allo/Allo-ExtraBold.otf"
    )))
});
struct CachedScriptFonts {
    key: &'static str,
    regular: Arc<FontData>,
    bold: Option<Arc<FontData>>,
}
static SCRIPT_FONT: Mutex<Option<CachedScriptFonts>> = Mutex::new(None);
fn load_font_candidate(candidates: &[(&str, u32)], tweak: FontTweak) -> Option<Arc<FontData>> {
    #[cfg(windows)]
    let root = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("Fonts");
    candidates.iter().find_map(|(name, index)| {
        #[cfg(windows)]
        let path = root.join(name);
        #[cfg(target_os = "linux")]
        let path = PathBuf::from(name);
        let bytes = std::fs::read(path).ok()?;
        let mut data = FontData::from_owned(bytes);
        data.index = *index;
        data.tweak = tweak;
        Some(Arc::new(data))
    })
}
pub fn configure(ctx: &Context, code: &str) {
    let index = LANGUAGES.iter().position(|(c, _)| *c == code).unwrap_or(0);
    // Dictionary columns follow CODES, independently of chooser order.
    let language = CODES
        .iter()
        .position(|c| *c == code)
        .map(|i| i + 1)
        .unwrap_or(0);
    ctx.data_mut(|d| d.insert_temp(Id::new("interface_language"), language));
    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    fonts
        .font_data
        .insert("allo-regular".into(), Arc::clone(&ALLO_REGULAR));
    fonts
        .font_data
        .insert("allo-semibold".into(), Arc::clone(&ALLO_SEMIBOLD));
    fonts
        .font_data
        .insert("allo-bold".into(), Arc::clone(&ALLO_BOLD));
    fonts
        .font_data
        .insert("allo-extrabold".into(), Arc::clone(&ALLO_EXTRABOLD));

    let make_chain = |primary: &str| {
        let mut chain = Vec::with_capacity(fallback.len() + 1);
        chain.push(primary.to_owned());
        chain.extend(fallback.iter().cloned());
        chain
    };
    fonts
        .families
        .insert(FontFamily::Proportional, make_chain("allo-regular"));
    fonts.families.insert(
        FontFamily::Name(FAMILY_SEMIBOLD.into()),
        make_chain("allo-semibold"),
    );
    fonts.families.insert(
        FontFamily::Name(FAMILY_HEADING.into()),
        make_chain("allo-bold"),
    );
    fonts.families.insert(
        FontFamily::Name(FAMILY_BRAND.into()),
        make_chain("allo-extrabold"),
    );
    // Load one script font pair (regular + bold) only when needed.
    let script_key = match LANGUAGES[index].0 {
        "ja" => Some("ja"),
        "ko" => Some("ko"),
        "zh-Hans" => Some("zh-Hans"),
        "ar" => Some("ar"),
        "hi" => Some("hi"),
        #[cfg(target_os = "linux")]
        "ru" => Some("ru"),
        _ => None,
    };
    let mut cached_script = SCRIPT_FONT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(key) = script_key {
        let reuse = cached_script
            .as_ref()
            .filter(|c| c.key == key)
            .map(|c| (Arc::clone(&c.regular), c.bold.as_ref().map(Arc::clone)));
        let loaded = reuse.or_else(|| {
            let tweak = match key {
                "zh-Hans" => FontTweak {
                    scale: 1.03,
                    y_offset_factor: -0.01,
                    y_offset: 0.0,
                },
                "ja" | "ko" | "hi" | "ar" => FontTweak {
                    scale: 1.05,
                    y_offset_factor: -0.02,
                    y_offset: 0.0,
                },
                _ => FontTweak::default(),
            };
            type FontCandidates = &'static [(&'static str, u32)];
            #[cfg(windows)]
            let (reg_cands, bold_cands): (FontCandidates, FontCandidates) = match key {
                "ja" => (
                    &[("YuGothM.ttc", 1), ("meiryo.ttc", 0), ("YuGothR.ttc", 0)],
                    &[("YuGothB.ttc", 1), ("YuGothB.ttc", 2), ("meiryob.ttc", 0)],
                ),
                "ko" => (&[("malgun.ttf", 0)], &[("malgunbd.ttf", 0)]),
                "zh-Hans" => (
                    &[("msyh.ttc", 1), ("msyh.ttc", 0)],
                    &[("msyhbd.ttc", 1), ("msyhbd.ttc", 0)],
                ),
                "hi" => (
                    &[("Nirmala.ttc", 0), ("mangal.ttf", 0)],
                    &[("Nirmala.ttc", 1), ("mangalb.ttf", 0)],
                ),
                "ar" => (
                    &[("segoeui.ttf", 0), ("arial.ttf", 0)],
                    &[("segoeuib.ttf", 0), ("arialbd.ttf", 0)],
                ),
                _ => (&[], &[]),
            };
            #[cfg(target_os = "linux")]
            let (reg_cands, bold_cands): (FontCandidates, FontCandidates) = match key {
                "ja" | "ko" | "zh-Hans" => (
                    &[
                        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 0),
                        ("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 0),
                    ],
                    &[
                        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc", 0),
                        ("/usr/share/fonts/truetype/noto/NotoSansCJK-Bold.ttc", 0),
                    ],
                ),
                "hi" => (
                    &[
                        (
                            "/usr/share/fonts/truetype/noto/NotoSansDevanagari-Regular.ttf",
                            0,
                        ),
                        ("/usr/share/fonts/truetype/freefont/FreeSans.ttf", 0),
                    ],
                    &[
                        (
                            "/usr/share/fonts/truetype/noto/NotoSansDevanagari-Bold.ttf",
                            0,
                        ),
                        ("/usr/share/fonts/truetype/freefont/FreeSansBold.ttf", 0),
                    ],
                ),
                "ar" | "ru" => (
                    &[("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0)],
                    &[("/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf", 0)],
                ),
                _ => (&[], &[]),
            };
            let regular = load_font_candidate(reg_cands, tweak)?;
            let bold = load_font_candidate(bold_cands, tweak);
            Some((regular, bold))
        });
        if let Some((regular, bold)) = loaded {
            *cached_script = Some(CachedScriptFonts {
                key,
                regular: Arc::clone(&regular),
                bold: bold.as_ref().map(Arc::clone),
            });
            fonts
                .font_data
                .insert("interface-script-regular".into(), regular);
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts
                    .families
                    .get_mut(&family)
                    .unwrap()
                    .push("interface-script-regular".into());
            }
            let bold_name = if let Some(b) = bold {
                fonts.font_data.insert("interface-script-bold".into(), b);
                "interface-script-bold"
            } else {
                "interface-script-regular"
            };
            for family in [
                FontFamily::Name(FAMILY_SEMIBOLD.into()),
                FontFamily::Name(FAMILY_HEADING.into()),
                FontFamily::Name(FAMILY_BRAND.into()),
            ] {
                fonts
                    .families
                    .get_mut(&family)
                    .unwrap()
                    .push(bold_name.into());
            }
        } else {
            *cached_script = None;
        }
    } else {
        *cached_script = None;
    }
    ctx.set_fonts(fonts);
    ctx.request_repaint();
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installed_fonts_cover_translated_interface_glyphs() {
        for code in [
            "ru", "es", "pt", "tr", "de", "ja", "ko", "zh-Hans", "ar", "hi",
        ] {
            let ctx = Context::default();
            configure(&ctx, code);
            let characters: Vec<char> = TEXT
                .keys()
                .flat_map(|key| tr(&ctx, key).chars())
                .filter(|c| !c.is_control())
                .collect();
            let _ = ctx.run(Default::default(), |ctx| {
                ctx.fonts_mut(|fonts| {
                    let regular = eframe::egui::FontId::proportional(13.);
                    let bold = eframe::egui::FontId::new(
                        17.5,
                        eframe::egui::FontFamily::Name(FAMILY_HEADING.into()),
                    );
                    for ch in &characters {
                        assert!(
                            fonts.has_glyph(&regular, *ch),
                            "Missing regular {ch:?} in {code}"
                        );
                        assert!(fonts.has_glyph(&bold, *ch), "Missing bold {ch:?} in {code}");
                    }
                });
            });
        }
    }
    #[test]
    fn every_language_has_every_phrase_and_keeps_placeholders() {
        for (key, values) in TEXT.iter() {
            assert_eq!(values.len(), CODES.len(), "{key}");
            for value in values {
                assert!(!value.trim().is_empty(), "{key}");
                if key.contains("{count}") {
                    assert!(value.contains("{count}"), "{value}");
                }
            }
        }
    }
    #[test]
    fn texts_name_buttons_as_they_are_on_the_screen() {
        let raw: HashMap<String, Vec<String>> =
            serde_json::from_str(include_str!("../assets/locales.json")).unwrap();
        let mut named = 0;
        for (key, texts) in &raw {
            for text in texts {
                for part in text.split("{@").skip(1) {
                    let name = part.split_once('}').unwrap().0;
                    assert!(raw.contains_key(name), "{name:?} is not translated: {text}");
                    assert!(key.contains(name), "{key:?} does not mention {name:?}");
                    named += 1;
                }
            }
        }
        assert!(named > 100);
        // Where the English text names one of these, every other language has to as well.
        for name in [
            "Change Format",
            "Deep Scan",
            "Diagnose & Fix",
            "Find & Replace",
            "Match folder subtitles",
            "Naming rules",
            "Recover Video",
            "Replace original",
            "Undo last batch",
        ] {
            let tag = format!("{{@{name}}}");
            for (key, texts) in raw.iter().filter(|(k, _)| *k != name && k.contains(name)) {
                assert!(
                    texts.iter().all(|t| t.contains(&tag)),
                    "{key:?} on {name:?}"
                );
            }
        }
        assert!(!TEXT.values().flatten().any(|text| text.contains("{@")));
        let ctx = Context::default();
        configure(&ctx, "de");
        let answer = tr(
            &ctx,
            "Use Diagnose & Fix if the video still plays. Use Recover Video if it won't open at all.",
        );
        assert!(answer.contains(tr(&ctx, "Diagnose & Fix")), "{answer}");
        assert!(answer.contains(tr(&ctx, "Recover Video")), "{answer}");
    }
    #[test]
    fn arabic_is_joined_and_hindi_uses_devanagari() {
        let ctx = Context::default();
        configure(&ctx, "en-GB");
        // Legacy en-GB falls back cleanly to en-US.
        assert_eq!(tr(&ctx, "Compact mode"), "Compact mode");
        configure(&ctx, "hi");
        assert!(
            tr(&ctx, "Settings")
                .chars()
                .any(|c| ('\u{0900}'..='\u{097F}').contains(&c))
        );
        // Visual reordering places U+093F before its consonant cluster ("कि" -> "\u{093F}क").
        assert_eq!(devanagari_display("कि"), "\u{093F}क");
        assert_eq!(devanagari_display("फ़ि"), "\u{093F}फ़");
        assert_eq!(
            devanagari_display("क्ति"),
            "क\u{094D}ति".replace("क\u{094D}ति", "\u{093F}क\u{094D}त")
        );
        configure(&ctx, "ar");
        assert!(
            tr(&ctx, "Settings")
                .chars()
                .any(|c| ('\u{fe70}'..='\u{feff}').contains(&c))
        );
        // Rule L4 bracket mirroring: parens wrap (Windows ميزة) facing inward.
        let win_feature = arabic_display("قائمة النقر بالزر الأيمن الرئيسية (ميزة Windows)");
        assert!(
            win_feature.starts_with('('),
            "expected leading mirrored '(' in {win_feature:?}"
        );
        assert!(
            win_feature.contains("Windows") && win_feature.contains(')'),
            "expected mirrored ')' closing parenthetical in {win_feature:?}"
        );
        // Wrapped Arabic lines keep first logical word on line 0 and last word on the final line.
        let _ = ctx.run(Default::default(), |ctx| {
            let painter = ctx.layer_painter(eframe::egui::LayerId::background());
            let galley = tr_wrapped(
                &painter,
                ctx,
                "Clean uninstall: removes Ars, saved settings, caches, and right-click menus completely.",
                eframe::egui::FontId::proportional(11.5),
                eframe::egui::Color32::WHITE,
                220.,
            );
            assert!(galley.rows.len() >= 2, "expected wrapped Arabic rows");
            let first_line = galley.rows[0].text();
            let last_line = galley.rows.last().unwrap().text();
            assert!(
                first_line.contains("Ars"),
                "expected first logical sentence (with Ars) on line 0, got {first_line:?} / {last_line:?}"
            );
            assert!(
                !last_line.contains("Ars"),
                "did not expect Ars on the last wrapped line, got {last_line:?}"
            );
        });
    }
    #[test]
    fn language_round_trips_and_unknown_language_falls_back() {
        for (code, _) in LANGUAGES {
            let ctx = Context::default();
            configure(&ctx, code);
            assert!(!tr(&ctx, "Home").is_empty());
        }
        assert_eq!(language_name("unknown"), "English (US)");
    }
    #[test]
    fn messages_with_numbers_and_names_are_translated() {
        let ctx = Context::default();
        let english = "WebM can't hold this video. Try MKV.";
        assert_eq!(tr_message(&ctx, english), english);
        configure(&ctx, "de");
        let german = tr_message(&ctx, english);
        assert_eq!(german, "WebM kann dieses Video nicht speichern. Nimm MKV.");
        let space = "Not enough free space in output folder (need 3.1 GB, have 200 MB).";
        assert!(tr_message(&ctx, space).ends_with("(nötig 3.1 GB, frei 200 MB)."));
        let odd = "This video could not be processed. (Error (code 1). Stopped.)";
        assert!(tr_message(&ctx, odd).ends_with(" (Error (code 1). Stopped.)"));
        assert!(tr_message(&ctx, "3 subtitle files saved.").starts_with("3 "));
        let gone = tr_message(
            &ctx,
            "Episode 01.mkv is gone. Click refresh to update the list.",
        );
        assert!(gone.starts_with("Episode 01.mkv ist weg."), "{gone}");
        assert_eq!(tr_message(&ctx, "Something new."), "Something new.");
        for template in FILLED_IN {
            let names: Vec<&str> = values_in(template, template)
                .unwrap()
                .into_iter()
                .map(|v| v.0)
                .collect();
            for text in &TEXT[template] {
                assert!(names.iter().all(|n| text.contains(n)), "{text}");
            }
        }
    }
    #[test]
    fn all_ui_keys_are_translated() {
        let mut missing = Vec::new();
        let mut check = |source: &str, key: &str| {
            let is_name = matches!(key, "Ars" | "Windows");
            if !key.is_empty() && !is_name && !TEXT.contains_key(key) {
                missing.push(format!("{source}: {key:?}"));
            }
        };

        for (name, _) in crate::naming::EPISODE_PRESETS
            .iter()
            .chain(crate::naming::MOVIE_PRESETS)
        {
            check("naming preset", name);
        }
        for (_, description) in crate::naming::EPISODE_TAGS
            .iter()
            .chain(crate::naming::MOVIE_TAGS)
        {
            check("naming tag", description);
        }
        for key in ["S / Season", "E / Episode"] {
            check("legacy format label", key);
        }
        for item in crate::ui::FAQ_ITEMS {
            check("faq question", item.question);
            check("faq answer", item.answer);
            check("faq example", item.example);
        }

        // Match the literal key argument passed to UI translation helpers across ui.rs and ui/views.rs.
        let unescape = |raw: &str| -> String {
            let mut out = String::with_capacity(raw.len());
            let mut chars = raw.chars();
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    match chars.next() {
                        Some('"') => out.push('"'),
                        Some('\\') => out.push('\\'),
                        Some('n') => out.push('\n'),
                        Some('r') => out.push('\r'),
                        Some('t') => out.push('\t'),
                        Some(other) => {
                            out.push('\\');
                            out.push(other);
                        }
                        None => out.push('\\'),
                    }
                } else {
                    out.push(ch);
                }
            }
            out
        };
        let call_re = regex::Regex::new(
            r##"(?s)\b(?:tr|tr_wrapped|toggle|toggle_with_info|setting_row|setting_row_with_info|section_heading|section_heading_with_help|action_row_with_caption)\s*\((?:[^,()]|\([^()]*\))+,\s*(?:r#"(?P<raw1>.*?)"#|r"(?P<raw0>[^"]*)"|"(?P<lit>(?:\\.|[^"\\])*)")"##,
        )
        .expect("Valid key extraction regex");

        for (file, src) in [
            ("src/ui.rs", include_str!("ui.rs")),
            ("src/ui/views.rs", include_str!("ui/views.rs")),
            ("src/ui/media_views.rs", include_str!("ui/media_views.rs")),
            ("src/ui/media_pages.rs", include_str!("ui/media_pages.rs")),
            ("src/ui/media_parts.rs", include_str!("ui/media_parts.rs")),
        ] {
            for cap in call_re.captures_iter(src) {
                let key = if let Some(m) = cap.name("raw1") {
                    m.as_str().to_owned()
                } else if let Some(m) = cap.name("raw0") {
                    m.as_str().to_owned()
                } else if let Some(m) = cap.name("lit") {
                    unescape(m.as_str())
                } else {
                    continue;
                };
                check(file, &key);
            }
        }

        // The tool pages pass most of their text through helpers, so there every string that
        // reads like text has to be in the list, whatever it is passed to.
        let text_re = regex::Regex::new(r#""((?:\\.|[^"\\])*)""#).unwrap();
        let reads_like_text =
            regex::Regex::new(r"^(?:\+ )?(?:[A-Z][a-z]|\{count\} [a-z])").unwrap();
        for (file, src) in [
            ("src/ui/media_pages.rs", include_str!("ui/media_pages.rs")),
            ("src/ui/media_parts.rs", include_str!("ui/media_parts.rs")),
        ] {
            let code = src.lines().filter(|l| !l.trim_start().starts_with("//"));
            for line in code {
                for cap in text_re.captures_iter(line) {
                    let key = unescape(&cap[1]);
                    if reads_like_text.is_match(&key) {
                        check(file, &key);
                    }
                }
            }
        }
        check("recover.rs", crate::media::recover::NEEDS_GOOD_VIDEO);

        // Errors and row texts are kept in English and translated when they are shown. In the
        // engine only the row texts count: its errors are reasons shown after a plain sentence.
        let row_text = r#"\.(?:output|status|message) = "|\b(?:output|status): ""#;
        let message = r#"\bErr\("|\bok_or\("|\bconst [A-Z_]+: &str = ""#;
        let all_of_them = format!("{row_text}|{message}");
        for (file, src, starts) in [
            ("src/engine.rs", include_str!("engine.rs"), row_text),
            ("src/main.rs", include_str!("main.rs"), row_text),
            ("src/naming.rs", include_str!("naming.rs"), message),
            (
                "src/selection.rs",
                include_str!("selection.rs"),
                &all_of_them,
            ),
            (
                "src/integration.rs",
                include_str!("integration.rs"),
                &all_of_them,
            ),
            (
                "src/elevation.rs",
                include_str!("elevation.rs"),
                &all_of_them,
            ),
            (
                "src/uninstall.rs",
                include_str!("uninstall.rs"),
                &all_of_them,
            ),
        ] {
            let code = src.split("mod tests {").next().unwrap();
            let text = regex::Regex::new(&format!(r#"(?:{starts})((?:\\.|[^"\\])*)""#)).unwrap();
            for cap in text.captures_iter(code) {
                let key = unescape(&cap[1]);
                let is_style = key.starts_with('[');
                if !is_style {
                    check(file, &key);
                }
            }
        }

        missing.sort();
        missing.dedup();
        assert!(
            missing.is_empty(),
            "Missing translations in assets/locales.json:\n{}",
            missing.join("\n")
        );
    }
}
