//! Reads text that was saved before everything was UTF-8.
use std::borrow::Cow;

/// How much text is enough to recognize a language.
pub const SAMPLE: usize = 32 * 1024;

/// One way to store the letters of some languages.
pub struct Charset {
    #[cfg_attr(not(windows), allow(dead_code))]
    page: u32,
    #[cfg_attr(windows, allow(dead_code))]
    name: &'static str,
    languages: &'static [&'static str],
    /// The most used letters outside of plain English.
    letters: &'static str,
    /// How many of those letters normal text has at least, from 0 to 1.
    share: f32,
}

const fn set(
    page: u32,
    name: &'static str,
    languages: &'static [&'static str],
    letters: &'static str,
    share: f32,
) -> Charset {
    Charset {
        page,
        name,
        languages,
        letters,
        share,
    }
}

const RUSSIAN: &str = "оеаинтсрвл";
const JAPANESE: &str =
    "のにはをたがでてとしれさるいなもかんらだうこよっりすまくきどあそけえちじろせわ";

/// The first of two that fit equally well wins.
const CHARSETS: [Charset; 30] = [
    set(1252, "CP1252", &["fre", "fra"], "éèàçêùâôîûëïœ", 1.0),
    set(1252, "CP1252", &["spa", "por"], "áéíóúñüãõçâêôàº", 1.0),
    set(1252, "CP1252", &["ger", "deu"], "äöüßé", 1.0),
    set(1252, "CP1252", &["ita", "cat"], "àèéìòùç", 1.0),
    set(1252, "CP1252", &["swe", "dan", "nor", "fin"], "åäöæøé", 1.0),
    set(1254, "CP1254", &["tur"], "çğıöşüâî", 1.0),
    set(1250, "CP1250", &["pol"], "ąćęłńóśźż", 1.0),
    set(
        1250,
        "CP1250",
        &["cze", "ces", "slo", "slk"],
        "áčďéěíňóřšťúůýžäôľĺŕ",
        1.0,
    ),
    set(1250, "CP1250", &["hun"], "áéíóöőúüű", 1.0),
    set(1250, "CP1250", &["rum", "ron"], "ăâîşţ", 1.0),
    set(1250, "CP1250", &["hrv", "slv"], "čćđšž", 1.0),
    set(28592, "ISO-8859-2", &["pol"], "ąćęłńóśźż", 1.0),
    set(
        28592,
        "ISO-8859-2",
        &["cze", "ces", "slo", "slk"],
        "áčďéěíňóřšťúůýžäôľĺŕ",
        1.0,
    ),
    set(1257, "CP1257", &["lit"], "ąčęėįšųūž", 1.0),
    set(1257, "CP1257", &["lav"], "āčēģīķļņšūž", 1.0),
    set(1257, "CP1257", &["est"], "äöõüšž", 1.0),
    set(1251, "CP1251", &["rus", "ukr", "bul", "srp"], RUSSIAN, 0.6),
    set(20866, "KOI8-R", &["rus", "ukr"], RUSSIAN, 0.6),
    set(866, "CP866", &["rus", "ukr"], RUSSIAN, 0.6),
    set(1253, "CP1253", &["gre", "ell"], "αοιετσςνηυρ", 0.7),
    set(1255, "CP1255", &["heb"], "יוהלאמרבתש", 0.6),
    set(1256, "CP1256", &["ara", "per", "fas"], "اليومنربتةعد", 0.65),
    set(874, "CP874", &["tha"], "านรอกเงมยลวดท่้", 0.6),
    set(932, "CP932", &["jpn"], JAPANESE, 0.35),
    set(20932, "EUC-JP", &["jpn"], JAPANESE, 0.35),
    set(
        936,
        "GB18030",
        &["chi", "zho"],
        "的一是不了在人有我他这个们中来上大为和国地到以说时要就出会可也你对生能而子那得于着下自之年过发后作里好么没什吗去",
        0.25,
    ),
    set(
        950,
        "BIG5",
        &["chi", "zho"],
        "的一是不了在人有我他這個們中來上大為和國地到以說時要就出會可也你對生能而子那得於著下自之年過發後作裡好麼沒什嗎去",
        0.25,
    ),
    set(
        949,
        "CP949",
        &["kor"],
        "이다는을가하고에의지를도나어아그사은기리한시자게로해니라내요네거있안너",
        0.35,
    ),
    set(
        1258,
        "CP1258",
        &["vie"],
        "đăâêôơưáàéèíóòúù\u{300}\u{301}\u{303}\u{309}\u{323}",
        1.0,
    ),
    set(1251, "CP1251", &["srp", "mkd"], "аиоенрстјкл", 0.65),
];

impl Charset {
    /// The one that makes the most sense of `bytes`. `language` is a guess from the file name.
    pub fn guess(bytes: &[u8], language: Option<&str>) -> &'static Self {
        let sample = &bytes[..bytes.len().min(SAMPLE)];
        let mut best = (&CHARSETS[0], f32::MIN);
        for charset in &CHARSETS {
            let hint = language.is_some_and(|l| charset.languages.contains(&l));
            let score = charset.score(&charset.decode(sample)) + if hint { 0.2 } else { 0.0 };
            if score > best.1 + 0.001 {
                best = (charset, score);
            }
        }
        best.0
    }

    fn score(&self, text: &str) -> f32 {
        let is_latin = self.share == 1.0;
        let (mut known, mut bad, mut all) = (0_u32, 0_u32, 0_u32);
        let mut before = [' '; 2];
        for c in text.chars() {
            let [second, first] = before;
            before = [first, c];
            if c.is_ascii() {
                continue;
            }
            match c {
                // The same marks in most of them.
                '“'
                | '”'
                | '‘'
                | '’'
                | '„'
                | '‚'
                | '…'
                | '–'
                | '—'
                | '•'
                | '«'
                | '»'
                | '¿'
                | '¡'
                | '°'
                | '·'
                | '♪'
                | '\u{a0}'
                | '\u{3000}'..='\u{303f}'
                | '\u{ff01}'..='\u{ff20}' => continue,
                '\u{80}'..='\u{9f}'
                | '\u{e000}'..='\u{f8ff}'
                | '\u{ff61}'..='\u{ff9f}'
                | '\u{fffd}' => bad += 1,
                // Words are either in plain letters or not, except after the `\N` of ASS.
                _ if !is_latin && first.is_ascii_alphabetic() && second != '\\' => bad += 1,
                _ => {
                    let c = is_latin
                        .then(|| c.to_lowercase().next())
                        .flatten()
                        .unwrap_or(c);
                    known += u32::from(self.letters.contains(c));
                }
            }
            all += 1;
        }
        let all = all.max(1) as f32;
        (known as f32 / all / self.share).min(1.0) - 3.0 * bad as f32 / all
    }

    #[cfg(windows)]
    pub fn decode(&self, bytes: &[u8]) -> String {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MultiByteToWideChar(
                page: u32,
                flags: u32,
                text: *const u8,
                len: i32,
                out: *mut u16,
                out_len: i32,
            ) -> i32;
        }
        let Ok(len) = i32::try_from(bytes.len()) else {
            return String::new();
        };
        if len == 0 {
            return String::new();
        }
        let mut wide = vec![0_u16; bytes.len()];
        let count = unsafe {
            MultiByteToWideChar(self.page, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), len)
        };
        if count <= 0 {
            return as_latin(bytes);
        }
        wide.truncate(count as usize);
        String::from_utf16_lossy(&wide)
    }

    #[cfg(not(windows))]
    pub fn decode(&self, bytes: &[u8]) -> String {
        let Ok(name) = std::ffi::CString::new(self.name) else {
            return as_latin(bytes);
        };
        unsafe {
            let table = libc::iconv_open(c"UTF-8".as_ptr(), name.as_ptr());
            if table as isize == -1 {
                return as_latin(bytes);
            }
            let mut out = Vec::with_capacity(bytes.len() * 2);
            let mut chunk = [0_u8; 4096];
            // `iconv` does not write to its input, it only asks for the pointer that way.
            let mut from = bytes.as_ptr().cast_mut().cast::<libc::c_char>();
            let mut left = bytes.len();
            while left > 0 {
                let mut to = chunk.as_mut_ptr().cast::<libc::c_char>();
                let mut room = chunk.len();
                let before = left;
                let done = libc::iconv(table, &mut from, &mut left, &mut to, &mut room);
                let written = chunk.len() - room;
                out.extend_from_slice(&chunk[..written]);
                if done == usize::MAX && written == 0 && left == before {
                    out.extend_from_slice("\u{fffd}".as_bytes());
                    from = from.add(1);
                    left -= 1;
                }
            }
            libc::iconv_close(table);
            String::from_utf8_lossy(&out).into_owned()
        }
    }
}

fn as_latin(bytes: &[u8]) -> String {
    bytes.iter().map(|b| char::from(*b)).collect()
}

/// A whole subtitle file as text, or `None` when it is not a text file.
pub fn read<'a>(bytes: &'a [u8], language: Option<&str>) -> Option<Cow<'a, str>> {
    match bytes {
        [0xef, 0xbb, 0xbf, rest @ ..] => return Some(String::from_utf8_lossy(rest)),
        [0xff, 0xfe, rest @ ..] => return Some(utf16(rest, u16::from_le_bytes).into()),
        [0xfe, 0xff, rest @ ..] => return Some(utf16(rest, u16::from_be_bytes).into()),
        _ => {}
    }
    let sample = &bytes[..bytes.len().min(SAMPLE)];
    let zeros = |odd: usize| {
        let bytes = sample.iter().skip(odd).step_by(2);
        bytes.filter(|b| **b == 0).count() * 100 / (sample.len() / 2).max(1)
    };
    match (zeros(0), zeros(1)) {
        (0, 0) if !sample.contains(&0) => {}
        (even, odd) if odd > 15 && even < 3 => {
            return Some(utf16(bytes, u16::from_le_bytes).into());
        }
        (even, odd) if even > 15 && odd < 3 => {
            return Some(utf16(bytes, u16::from_be_bytes).into());
        }
        _ => return None,
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Some(text.into());
    }
    if is_broken_utf8(bytes) {
        return Some(String::from_utf8_lossy(bytes));
    }
    let marked = lines_with_marks(bytes);
    Some(Charset::guess(&marked, language).decode(bytes).into())
}

fn utf16(bytes: &[u8], join: fn([u8; 2]) -> u16) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|pair| join(*pair));
    char::decode_utf16(units)
        .map(|c| c.unwrap_or('\u{fffd}'))
        .collect()
}

/// UTF-8 with a few damaged letters is still UTF-8.
fn is_broken_utf8(bytes: &[u8]) -> bool {
    let (mut good, mut bad) = (0_usize, 0_usize);
    for chunk in bytes.utf8_chunks() {
        good += chunk.valid().chars().filter(|c| !c.is_ascii()).count();
        bad += usize::from(!chunk.invalid().is_empty());
    }
    good > bad * 10
}

/// Only the parts that say something about the language.
fn lines_with_marks(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in bytes.split(|b| *b == b'\n').filter(|line| !line.is_ascii()) {
        out.extend_from_slice(&line[..line.len().min(SAMPLE)]);
        out.push(b'\n');
        if out.len() >= SAMPLE {
            break;
        }
    }
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A few lines as they could be in a film, for each kind.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub const LINES: [(u32, &str); 24] = [
        (
            1252,
            "Où étais-tu passé ?\nJe ne sais pas, peut-être à l'hôpital.",
        ),
        (
            1252,
            "Es ist schön, dich zu sehen.\nTschüß, mein Großer! Wir müssen gehen.",
        ),
        (
            1252,
            "¿Qué estás haciendo aquí, señor?\nMañana será otro día.",
        ),
        (
            1252,
            "Você não está aqui, não é?\nEu também não sei o que são.",
        ),
        (
            1252,
            "Perché non è più così?\nNon lo so, è già tardi, però andrò.",
        ),
        (1252, "Jag är här på ön, förstår du?\nVi måste gå nu."),
        (1252, "Caf\u{e9}"),
        (
            1250,
            "Gdzie jesteś? Muszę już iść, dziękuję.\nTo był błąd, proszę cię, źle się czuję.",
        ),
        (
            28592,
            "Gdzie jesteś? Muszę już iść, dziękuję.\nTo był błąd, proszę cię, źle się czuję.",
        ),
        (
            1250,
            "Kde jsi byl? Říkal jsem ti, že přijdu později.\nTo není možné, děkuji.",
        ),
        (
            1250,
            "Hol voltál? Nem tudom, hogy őt hová vitték.\nKöszönöm, de sietnünk kell, gyűlölöm.",
        ),
        (
            1250,
            "Unde ai fost? Nu ştiu, dar îţi mulţumesc.\nTrebuie să plec acasă.",
        ),
        (
            1254,
            "Neredeydin? Bilmiyorum, şimdi gitmem lazım.\nTeşekkür ederim, çok güzel, doğru.",
        ),
        (
            1251,
            "Где ты был? Я не знаю, но мне нужно идти.\nСпасибо, что пришли сегодня.",
        ),
        (
            20866,
            "Где ты был? Я не знаю, но мне нужно идти.\nСпасибо, что пришли сегодня.",
        ),
        (
            866,
            "Где ты был? Я не знаю, но мне нужно идти.\nСпасибо, что пришли сегодня.",
        ),
        (
            1251,
            "Де ти був? Я не знаю, але мені треба йти.\nДякую, що ви прийшли сьогодні.",
        ),
        (
            1253,
            "Πού ήσουν; Δεν ξέρω, αλλά πρέπει να φύγω.\nΣε ευχαριστώ που ήρθες σήμερα.",
        ),
        (
            1255,
            "איפה היית? אני לא יודע, אבל אני צריך ללכת.\nתודה שבאת היום.",
        ),
        (
            1256,
            "أين كنت؟ لا أعرف، لكن يجب أن أذهب الآن.\nشكرا لك على المجيء اليوم.",
        ),
        (874, "คุณไปอยู่ที่ไหนมา ฉันไม่รู้ แต่ฉันต้องไปแล้ว\nขอบคุณที่มาวันนี้"),
        (
            932,
            "どこにいたの?わからない、でも行かなきゃ。\n今日は来てくれてありがとう。",
        ),
        (
            936,
            "你去哪里了?我不知道,但是我得走了。\n谢谢你今天来看我,这是一个好日子。",
        ),
        (
            949,
            "어디 있었어? 모르겠어, 하지만 난 가야 해.\n오늘 와 주셔서 감사합니다. 그는 이 도시를 떠났다.",
        ),
    ];

    #[cfg(windows)]
    pub fn encode(page: u32, text: &str) -> Vec<u8> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn WideCharToMultiByte(
                page: u32,
                flags: u32,
                text: *const u16,
                len: i32,
                out: *mut u8,
                out_len: i32,
                default: *const u8,
                used: *mut i32,
            ) -> i32;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut out = vec![0_u8; wide.len() * 4];
        let mut used = 0;
        let count = unsafe {
            WideCharToMultiByte(
                page,
                0,
                wide.as_ptr(),
                wide.len() as i32,
                out.as_mut_ptr(),
                out.len() as i32,
                std::ptr::null(),
                &mut used,
            )
        };
        assert!(count > 0 && used == 0, "page {page} cannot hold {text}");
        out.truncate(count as usize);
        out
    }

    #[test]
    #[cfg(windows)]
    fn recognizes_old_files_by_their_language() {
        let mut wrong = Vec::new();
        let taiwan = (
            950,
            "你去哪裡了?我不知道,但是我得走了。\n謝謝你今天來看我,這是一個好日子。",
        );
        let euc = (
            20932,
            "どこにいたの?わからない、でも行かなきゃ。\n今日は来てくれてありがとう。",
        );
        for (page, text) in LINES.into_iter().chain([taiwan, euc]) {
            let bytes = encode(page, text);
            let found = read(&bytes, None).unwrap();
            if found != text {
                wrong.push(format!("{page}: {found}"));
            }
            // One damaged letter must not change anything else.
            let mut bytes = encode(page, &format!("{text}\n{text}\n{text}"));
            bytes.push(0xff);
            let found = read(&bytes, None).unwrap();
            assert!(found.starts_with(text), "{page}: {found}");
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn unicode_files() {
        let text = "1\r\n00:00:01,000 --> 00:00:02,000\r\nHéllo ąę 字\r\n";
        let little: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let big: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        for bytes in [
            text.as_bytes().to_vec(),
            [b"\xef\xbb\xbf", text.as_bytes()].concat(),
            [b"\xff\xfe", little.as_slice()].concat(),
            [b"\xfe\xff", big.as_slice()].concat(),
            little,
            big,
        ] {
            assert_eq!(read(&bytes, None).unwrap(), text);
        }
        let mut broken = text.repeat(20).into_bytes();
        broken.insert(100, 0xc3);
        assert!(read(&broken, None).unwrap().ends_with(text));
    }

    #[test]
    fn nonsense_is_no_problem() {
        assert_eq!(read(b"", None).unwrap(), "");
        assert!(read(&[0; 100], None).is_none());
        assert!(read(b"\x1a\x45\xdf\xa3\0\0\x01\x02\0\x03", None).is_none());
        let mut seed = 7_u32;
        for len in 0..200 {
            let bytes: Vec<u8> = (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8 | 1
                })
                .collect();
            read(&bytes, Some("jpn"));
        }
        for bytes in [
            &b"\xff\xfe"[..],
            b"\xff\xfe\x00",
            b"\xfe\xff\xd8\x00",
            b"\x81",
        ] {
            read(bytes, None);
        }
    }
}
