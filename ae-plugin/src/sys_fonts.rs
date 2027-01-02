//! Fast pure-Rust OpenType/TrueType font enumerator (`.ttf`, `.otf`, `.ttc`).
//!
//! Reads only the tiny SFNT directory + `name` table via `Seek` (typically 1–4 KB per file,
//! < 20 ms total across all installed Windows system & user fonts) to extract exact PostScript
//! names (`nameID = 6`, required by After Effects `TextDocument.font`) and human display names.
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SysFontEntry {
    pub display: String,
    pub postscript: String,
}

static SYS_FONTS: OnceLock<Vec<SysFontEntry>> = OnceLock::new();

/// Returns all installed system + per-user fonts sorted alphabetically by display name (cached).
pub fn installed_fonts() -> &'static [SysFontEntry] {
    SYS_FONTS.get_or_init(scan_installed_fonts)
}

/// Resolves a PostScript font name (e.g. `"CenturyGothic-Bold"`) to its human display name.
pub fn display_name_for_ps(ps: &str) -> String {
    if ps.is_empty() {
        return "Default".to_owned();
    }
    if let Some(found) = installed_fonts()
        .iter()
        .find(|f| f.postscript.eq_ignore_ascii_case(ps))
    {
        return found.display.clone();
    }
    ps.replace('-', " ")
}

fn scan_installed_fonts() -> Vec<SysFontEntry> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        if let Some(win) = std::env::var_os("WINDIR") {
            dirs.push(PathBuf::from(win).join("Fonts"));
        } else {
            dirs.push(PathBuf::from(r"C:\Windows\Fonts"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(
                PathBuf::from(local)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Fonts"),
            );
        }
    }
    #[cfg(not(windows))]
    {
        dirs.push(PathBuf::from("/usr/share/fonts"));
        dirs.push(PathBuf::from("/Library/Fonts"));
        dirs.push(PathBuf::from("/System/Library/Fonts"));
    }

    let mut out = Vec::new();
    let mut seen_ps: HashSet<String> = HashSet::new();
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase());
            if !matches!(ext.as_deref(), Some("ttf" | "otf" | "ttc")) {
                continue;
            }
            for f in parse_font_file(&path) {
                let key = f.postscript.to_ascii_lowercase();
                if !key.is_empty() && seen_ps.insert(key) {
                    out.push(f);
                }
            }
        }
    }
    out.sort_by(|a, b| {
        a.display
            .to_ascii_lowercase()
            .cmp(&b.display.to_ascii_lowercase())
            .then_with(|| a.postscript.cmp(&b.postscript))
    });
    out
}

fn read_u16(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(off)?, *b.get(off + 1)?]))
}

fn read_u32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *b.get(off)?,
        *b.get(off + 1)?,
        *b.get(off + 2)?,
        *b.get(off + 3)?,
    ]))
}

fn parse_font_file(path: &Path) -> Vec<SysFontEntry> {
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let mut hdr = [0u8; 12];
    if file.read_exact(&mut hdr).is_err() {
        return Vec::new();
    }
    if &hdr[0..4] == b"ttcf" {
        let Some(num_fonts) = read_u32(&hdr, 8) else {
            return Vec::new();
        };
        let count = (num_fonts as usize).min(32);
        let mut offsets_buf = vec![0u8; count * 4];
        if file.read_exact(&mut offsets_buf).is_err() {
            return Vec::new();
        }
        let mut res = Vec::new();
        for i in 0..count {
            if let Some(off) = read_u32(&offsets_buf, i * 4)
                && let Some(entry) = parse_sfnt_face(&mut file, off as u64)
            {
                res.push(entry);
            }
        }
        res
    } else {
        parse_sfnt_face(&mut file, 0).into_iter().collect()
    }
}

fn parse_sfnt_face(file: &mut File, face_offset: u64) -> Option<SysFontEntry> {
    file.seek(SeekFrom::Start(face_offset)).ok()?;
    let mut sfnt = [0u8; 12];
    file.read_exact(&mut sfnt).ok()?;
    let num_tables = read_u16(&sfnt, 4)? as usize;
    if num_tables == 0 || num_tables > 256 {
        return None;
    }
    let mut recs = vec![0u8; num_tables * 16];
    file.read_exact(&mut recs).ok()?;

    let mut name_off = None;
    let mut name_len = 0usize;
    for i in 0..num_tables {
        let base = i * 16;
        if &recs[base..base + 4] == b"name" {
            name_off = Some(read_u32(&recs, base + 8)? as u64);
            name_len = (read_u32(&recs, base + 12)? as usize).min(256 * 1024);
            break;
        }
    }
    let name_off = name_off?;
    if name_len < 6 {
        return None;
    }

    file.seek(SeekFrom::Start(name_off)).ok()?;
    let mut tbl = vec![0u8; name_len];
    file.read_exact(&mut tbl).ok()?;

    let count = read_u16(&tbl, 2)? as usize;
    let str_off = read_u16(&tbl, 4)? as usize;

    let mut ps_name: Option<(u8, String)> = None;
    let mut full_name: Option<(u8, String)> = None;
    let mut pref_fam: Option<(u8, String)> = None;
    let mut pref_sub: Option<(u8, String)> = None;
    let mut fam: Option<(u8, String)> = None;
    let mut sub: Option<(u8, String)> = None;

    for i in 0..count {
        let rec = 6 + i * 12;
        if rec + 12 > tbl.len() {
            break;
        }
        let platform_id = read_u16(&tbl, rec)?;
        let encoding_id = read_u16(&tbl, rec + 2)?;
        let lang_id = read_u16(&tbl, rec + 4)?;
        let name_id = read_u16(&tbl, rec + 6)?;
        if !matches!(name_id, 1 | 2 | 4 | 6 | 16 | 17) {
            continue;
        }
        let len = read_u16(&tbl, rec + 8)? as usize;
        let off = read_u16(&tbl, rec + 10)? as usize;
        let start = str_off.checked_add(off)?;
        let end = start.checked_add(len)?;
        let raw = tbl.get(start..end)?;

        // Prefer Windows Unicode BMP (English US 0x0409 -> prio 3, other -> 2), then Mac Roman (1).
        let (prio, decoded) = match (platform_id, encoding_id) {
            (3, 1 | 10) | (0, _) => {
                let p = if platform_id == 3 && lang_id == 0x0409 {
                    3
                } else {
                    2
                };
                (p, decode_utf16be(raw))
            }
            (1, 0) => (
                1,
                raw.iter()
                    .map(|&c| if c < 0x80 { c as char } else { ' ' })
                    .collect::<String>(),
            ),
            _ => continue,
        };
        let cleaned = decoded.trim().to_owned();
        if cleaned.is_empty() {
            continue;
        }
        let slot = match name_id {
            6 => &mut ps_name,
            4 => &mut full_name,
            16 => &mut pref_fam,
            17 => &mut pref_sub,
            1 => &mut fam,
            2 => &mut sub,
            _ => continue,
        };
        if slot.as_ref().is_none_or(|(p, _)| prio > *p) {
            *slot = Some((prio, cleaned));
        }
    }

    let postscript = ps_name?.1;
    let display = if let Some((_, f)) = pref_fam.or(fam) {
        let s = pref_sub.or(sub).map(|(_, v)| v).unwrap_or_default();
        if s.is_empty()
            || s.eq_ignore_ascii_case("Regular")
            || f.to_ascii_lowercase().ends_with(&s.to_ascii_lowercase())
        {
            full_name.map(|(_, v)| v).unwrap_or(f)
        } else {
            format!("{f} {s}")
        }
    } else if let Some((_, full)) = full_name {
        full
    } else {
        postscript.clone()
    };

    Some(SysFontEntry {
        display,
        postscript,
    })
}

fn decode_utf16be(raw: &[u8]) -> String {
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_be_bytes(c))
        .collect();
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_fonts_scans_windows_system_fonts() {
        let fonts = installed_fonts();
        #[cfg(windows)]
        {
            assert!(
                fonts.len() > 20,
                "expected Windows system fonts, found {}",
                fonts.len()
            );
            assert!(
                fonts
                    .iter()
                    .all(|f| !f.postscript.is_empty() && !f.display.is_empty()),
                "every entry must have non-empty PostScript and display names"
            );
        }
    }
}
