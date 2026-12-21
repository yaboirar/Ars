//! Pure-Rust ISO/IEC 14496-3 AAC-LC `raw_data_block()` length parser.
//!
//! MP4 stores raw AAC-LC frames inside `mdat` without ADTS headers or length prefixes.
//! Walking the bitstream syntax lets recovery split concatenated AAC frames accurately.

use super::aac_tables as tab;
use std::sync::OnceLock;

const ID_SCE: u8 = 0;
const ID_CPE: u8 = 1;
const ID_CCE: u8 = 2;
const ID_LFE: u8 = 3;
const ID_DSE: u8 = 4;
const ID_PCE: u8 = 5;
const ID_FIL: u8 = 6;
const ID_END: u8 = 7;

const ZERO_HCB: u8 = 0;
const NOISE_HCB: u8 = 13;
const INTENSITY_HCB2: u8 = 14;
const INTENSITY_HCB: u8 = 15;

struct HuffTable {
    next: Vec<[i32; 2]>,
    sym: Vec<i16>,
}

impl HuffTable {
    fn build(codes: &[u32], bits: &[u8]) -> Self {
        let mut next = vec![[-1, -1]];
        let mut sym = vec![-1i16];
        for (i, (&code, &blen)) in codes.iter().zip(bits.iter()).enumerate() {
            if blen == 0 {
                continue;
            }
            let mut node = 0usize;
            for shift in (0..blen).rev() {
                let b = ((code >> shift) & 1) as usize;
                let nxt = next[node][b];
                if nxt < 0 {
                    let id = next.len() as i32;
                    next.push([-1, -1]);
                    sym.push(-1);
                    next[node][b] = id;
                    node = id as usize;
                } else {
                    node = nxt as usize;
                }
            }
            sym[node] = i as i16;
        }
        Self { next, sym }
    }

    fn build_u16(codes: &[u16], bits: &[u8]) -> Self {
        let wide: Vec<u32> = codes.iter().map(|&c| u32::from(c)).collect();
        Self::build(&wide, bits)
    }

    #[inline]
    fn decode(&self, br: &mut BitReader<'_>) -> Option<usize> {
        let mut node = 0usize;
        for _ in 0..24 {
            let b = br.read_bit()? as usize;
            let nxt = self.next[node][b];
            if nxt < 0 {
                return None;
            }
            node = nxt as usize;
            let s = self.sym[node];
            if s >= 0 {
                return Some(s as usize);
            }
        }
        None
    }
}

struct AacTables {
    sf: HuffTable,
    spectral: [HuffTable; 11],
}

fn tables() -> &'static AacTables {
    static TABLES: OnceLock<AacTables> = OnceLock::new();
    TABLES.get_or_init(|| AacTables {
        sf: HuffTable::build(&tab::SF_CODES, &tab::SF_BITS),
        spectral: std::array::from_fn(|i| {
            HuffTable::build_u16(tab::SPECTRAL_CODES[i], tab::SPECTRAL_BITS[i])
        }),
    })
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    len_bits: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            len_bits: data.len().saturating_mul(8),
        }
    }

    #[inline]
    fn read_bit(&mut self) -> Option<u8> {
        if self.pos >= self.len_bits {
            return None;
        }
        let byte = self.data[self.pos >> 3];
        let shift = 7 - (self.pos & 7);
        self.pos += 1;
        Some((byte >> shift) & 1)
    }

    #[inline]
    fn read_bits(&mut self, n: usize) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        if n > 32 || self.pos.saturating_add(n) > self.len_bits {
            return None;
        }
        let mut val = 0u32;
        let mut rem = n;
        while rem > 0 {
            let byte_idx = self.pos >> 3;
            let bit_off = self.pos & 7;
            let avail = 8 - bit_off;
            let take = rem.min(avail);
            let mask = ((1u16 << take) - 1) as u8;
            let bits = (self.data[byte_idx] >> (avail - take)) & mask;
            val = (val << take) | u32::from(bits);
            self.pos += take;
            rem -= take;
        }
        Some(val)
    }

    #[inline]
    fn skip_bits(&mut self, n: usize) -> Option<()> {
        let next = self.pos.checked_add(n)?;
        if next > self.len_bits {
            return None;
        }
        self.pos = next;
        Some(())
    }

    #[inline]
    fn byte_align(&mut self) {
        let rem = self.pos & 7;
        if rem != 0 {
            self.pos = self.pos.saturating_add(8 - rem);
        }
    }
}

#[derive(Clone, Copy)]
struct IcsInfo {
    eight_short: bool,
    max_sfb: usize,
    num_windows: usize,
    num_window_groups: usize,
    window_group_length: [u8; 8],
    swb_offset: &'static [u16],
}

fn parse_ics_info(br: &mut BitReader<'_>, sr_idx: usize) -> Option<IcsInfo> {
    if br.read_bit()? != 0 {
        return None;
    }
    let window_sequence = br.read_bits(2)?;
    let _window_shape = br.read_bit()?;
    if window_sequence == 2 {
        let max_sfb = br.read_bits(4)? as usize;
        let max_allowed = usize::from(tab::NUM_SWB_128[sr_idx]);
        if max_sfb > max_allowed {
            return None;
        }
        let grouping = br.read_bits(7)? as u8;
        let mut num_window_groups = 1usize;
        let mut window_group_length = [0u8; 8];
        window_group_length[0] = 1;
        for i in 0..7 {
            if ((grouping >> (6 - i)) & 1) != 0 {
                window_group_length[num_window_groups - 1] += 1;
            } else {
                num_window_groups += 1;
                window_group_length[num_window_groups - 1] = 1;
            }
        }
        let swb_offset = tab::SWB_OFFSET_128[sr_idx];
        if max_sfb >= swb_offset.len() {
            return None;
        }
        Some(IcsInfo {
            eight_short: true,
            max_sfb,
            num_windows: 8,
            num_window_groups,
            window_group_length,
            swb_offset,
        })
    } else {
        let max_sfb = br.read_bits(6)? as usize;
        let max_allowed = usize::from(tab::NUM_SWB_1024[sr_idx]);
        if max_sfb > max_allowed {
            return None;
        }
        // AAC-LC forbids LTP/Main prediction data.
        if br.read_bit()? != 0 {
            return None;
        }
        let swb_offset = tab::SWB_OFFSET_1024[sr_idx];
        if max_sfb >= swb_offset.len() {
            return None;
        }
        Some(IcsInfo {
            eight_short: false,
            max_sfb,
            num_windows: 1,
            num_window_groups: 1,
            window_group_length: [1, 0, 0, 0, 0, 0, 0, 0],
            swb_offset,
        })
    }
}

#[derive(Clone, Copy)]
struct Section {
    group: u8,
    start_sfb: u8,
    end_sfb: u8,
    cb: u8,
}

fn parse_ics(
    br: &mut BitReader<'_>,
    sr_idx: usize,
    shared_info: Option<IcsInfo>,
    tab: &AacTables,
) -> Option<()> {
    let _global_gain = br.read_bits(8)?;
    let info = match shared_info {
        Some(i) => i,
        None => parse_ics_info(br, sr_idx)?,
    };

    // section_data
    let sect_esc = if info.eight_short { 7usize } else { 31usize };
    let sect_len_bits = if info.eight_short { 3usize } else { 5usize };
    let mut sections = Vec::with_capacity(info.num_window_groups * 8);
    for g in 0..info.num_window_groups {
        let mut k = 0usize;
        while k < info.max_sfb {
            let cb = br.read_bits(4)? as u8;
            if cb == 12 {
                return None;
            }
            let mut sect_len = 0usize;
            loop {
                let incr = br.read_bits(sect_len_bits)? as usize;
                sect_len = sect_len.checked_add(incr)?;
                if incr != sect_esc {
                    break;
                }
            }
            if sect_len == 0 || k.checked_add(sect_len)? > info.max_sfb {
                return None;
            }
            sections.push(Section {
                group: g as u8,
                start_sfb: k as u8,
                end_sfb: (k + sect_len) as u8,
                cb,
            });
            k += sect_len;
        }
    }

    // scale_factor_data
    let mut noise_pcm_flag = true;
    for sec in &sections {
        if sec.cb == ZERO_HCB {
            continue;
        }
        for _sfb in sec.start_sfb..sec.end_sfb {
            if sec.cb == NOISE_HCB {
                if noise_pcm_flag {
                    noise_pcm_flag = false;
                    br.skip_bits(9)?;
                } else {
                    tab.sf.decode(br)?;
                }
            } else if sec.cb == INTENSITY_HCB || sec.cb == INTENSITY_HCB2 || sec.cb <= 11 {
                tab.sf.decode(br)?;
            }
        }
    }

    // pulse_data
    if br.read_bit()? != 0 {
        if info.eight_short {
            return None;
        }
        let number_pulse = br.read_bits(2)? as usize;
        let _pulse_start_sfb = br.read_bits(6)?;
        for _ in 0..=number_pulse {
            br.skip_bits(9)?; // pulse_offset(5) + pulse_amp(4)
        }
    }

    // tns_data
    if br.read_bit()? != 0 {
        let n_filt_bits = if info.eight_short { 1 } else { 2 };
        let len_bits = if info.eight_short { 4 } else { 6 };
        let order_bits = if info.eight_short { 3 } else { 5 };
        for _ in 0..info.num_windows {
            let n_filt = br.read_bits(n_filt_bits)? as usize;
            if n_filt > 0 {
                let coef_res = br.read_bit()?;
                let base_coef_bits = if coef_res == 0 { 3usize } else { 4usize };
                for _ in 0..n_filt {
                    let _length = br.read_bits(len_bits)?;
                    let order = br.read_bits(order_bits)? as usize;
                    if order > 0 {
                        let _direction = br.read_bit()?;
                        let coef_compress = br.read_bit()? as usize;
                        if coef_compress >= base_coef_bits {
                            return None;
                        }
                        br.skip_bits(order.checked_mul(base_coef_bits - coef_compress)?)?;
                    }
                }
            }
        }
    }

    // gain_control_data (must be 0 in AAC-LC)
    if br.read_bit()? != 0 {
        return None;
    }

    // spectral_data
    for sec in &sections {
        if sec.cb == ZERO_HCB || sec.cb >= 12 {
            continue;
        }
        let cb = sec.cb as usize;
        let huff = &tab.spectral[cb - 1];
        let start = usize::from(info.swb_offset[usize::from(sec.start_sfb)]);
        let end = usize::from(info.swb_offset[usize::from(sec.end_sfb)]);
        let group_len = usize::from(info.window_group_length[usize::from(sec.group)]);
        let width = end.checked_sub(start)?;
        if !width.is_multiple_of(if cb <= 4 { 4 } else { 2 }) {
            return None;
        }
        let dim = if cb <= 4 { 4usize } else { 2usize };
        let total = width.checked_mul(group_len)?;
        let mut rem = total;
        while rem > 0 {
            if rem < dim {
                return None;
            }
            let idx = huff.decode(br)?;
            match cb {
                // 4-tuple signed (LAV=1), no extra sign bits
                1 | 2 => {}
                // 4-tuple unsigned (LAV=2), 1 sign bit per non-zero value
                3 | 4 => {
                    let mut v = idx;
                    let mut nz = 0usize;
                    for _ in 0..4 {
                        if v % 3 != 0 {
                            nz += 1;
                        }
                        v /= 3;
                    }
                    br.skip_bits(nz)?;
                }
                // 2-tuple signed (LAV=4), no extra sign bits
                5 | 6 => {}
                // 2-tuple unsigned (base 8 / LAV=7)
                7 | 8 => {
                    let mut nz = 0usize;
                    if idx / 8 != 0 {
                        nz += 1;
                    }
                    if idx % 8 != 0 {
                        nz += 1;
                    }
                    br.skip_bits(nz)?;
                }
                // 2-tuple unsigned (base 13 / LAV=12)
                9 | 10 => {
                    let mut nz = 0usize;
                    if idx / 13 != 0 {
                        nz += 1;
                    }
                    if idx % 13 != 0 {
                        nz += 1;
                    }
                    br.skip_bits(nz)?;
                }
                // 2-tuple unsigned with escape (base 17 / LAV=16)
                11 => {
                    let a = idx / 17;
                    let b = idx % 17;
                    let nz = usize::from(a != 0) + usize::from(b != 0);
                    br.skip_bits(nz)?;
                    for mag in [a, b] {
                        if mag == 16 {
                            let mut n = 0usize;
                            while br.read_bit()? == 1 {
                                n += 1;
                                if n > 9 {
                                    return None;
                                }
                            }
                            br.skip_bits(n + 4)?;
                        }
                    }
                }
                _ => return None,
            }
            rem -= dim;
        }
    }

    Some(())
}

fn parse_pce(br: &mut BitReader<'_>) -> Option<()> {
    let _element_instance_tag = br.read_bits(4)?;
    let _object_type = br.read_bits(2)?;
    let _sampling_frequency_index = br.read_bits(4)?;
    let num_front = br.read_bits(4)? as usize;
    let num_side = br.read_bits(4)? as usize;
    let num_back = br.read_bits(4)? as usize;
    let num_lfe = br.read_bits(2)? as usize;
    let num_assoc = br.read_bits(3)? as usize;
    let num_cc = br.read_bits(4)? as usize;
    if br.read_bit()? != 0 {
        br.skip_bits(4)?; // mono_mixdown_element_number
    }
    if br.read_bit()? != 0 {
        br.skip_bits(4)?; // stereo_mixdown_element_number
    }
    if br.read_bit()? != 0 {
        br.skip_bits(3)?; // matrix_mixdown_idx(2) + pseudo_surround_enable(1)
    }
    br.skip_bits((num_front + num_side + num_back) * 5)?;
    br.skip_bits(num_lfe * 4)?;
    br.skip_bits(num_assoc * 4)?;
    br.skip_bits(num_cc * 5)?;
    br.byte_align();
    let comment_len = br.read_bits(8)? as usize;
    br.skip_bits(comment_len * 8)?;
    Some(())
}

/// Parses one ISO/IEC 14496-3 AAC-LC `raw_data_block()` starting at `data[0]`.
/// Returns its exact byte-aligned length on success, or `None` if `data` does not
/// start with a valid AAC-LC frame.
pub fn parse_aac_lc_frame_len(
    data: &[u8],
    sample_rate_idx: u8,
    channel_config: u8,
) -> Option<usize> {
    if data.len() < 4 || usize::from(sample_rate_idx) >= tab::NUM_SWB_1024.len() {
        return None;
    }
    let sr_idx = usize::from(sample_rate_idx);
    let tab = tables();
    let mut br = BitReader::new(data);
    let mut audio_elements = 0usize;

    const MAX_ELEMENTS: usize = 32;
    let mut elements = 0usize;
    loop {
        elements += 1;
        if elements > MAX_ELEMENTS {
            return None;
        }
        let id = br.read_bits(3)? as u8;
        match id {
            ID_SCE | ID_LFE => {
                let _tag = br.read_bits(4)?;
                parse_ics(&mut br, sr_idx, None, tab)?;
                audio_elements += 1;
            }
            ID_CPE => {
                let _tag = br.read_bits(4)?;
                let common_window = br.read_bit()? != 0;
                let shared = if common_window {
                    let info = parse_ics_info(&mut br, sr_idx)?;
                    let ms_mask_present = br.read_bits(2)?;
                    if ms_mask_present == 1 {
                        br.skip_bits(info.num_window_groups.checked_mul(info.max_sfb)?)?;
                    } else if ms_mask_present == 3 {
                        return None;
                    }
                    Some(info)
                } else {
                    None
                };
                parse_ics(&mut br, sr_idx, shared, tab)?;
                parse_ics(&mut br, sr_idx, shared, tab)?;
                audio_elements += 1;
            }
            ID_CCE => return None,
            ID_DSE => {
                let _tag = br.read_bits(4)?;
                let align_flag = br.read_bit()? != 0;
                let mut count = br.read_bits(8)? as usize;
                if count == 255 {
                    count = count.checked_add(br.read_bits(8)? as usize)?;
                }
                if align_flag {
                    br.byte_align();
                }
                br.skip_bits(count.checked_mul(8)?)?;
            }
            ID_PCE => {
                parse_pce(&mut br)?;
            }
            ID_FIL => {
                let mut count = br.read_bits(4)? as usize;
                if count == 15 {
                    count = count
                        .checked_add(br.read_bits(8)? as usize)?
                        .checked_sub(1)?;
                }
                br.skip_bits(count.checked_mul(8)?)?;
            }
            ID_END => {
                if audio_elements == 0 {
                    return None;
                }
                // Guard against absurdly mismatched channel config on mono/stereo noise hits.
                if channel_config == 1 && audio_elements > 2 {
                    return None;
                }
                br.byte_align();
                let len = br.pos / 8;
                return (len > 0 && len <= data.len()).then_some(len);
            }
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::ffmpeg::ffmpeg_file_arg;
    use crate::media::install::discover_ffmpeg;
    use crate::media::process::run_command_cancelable;
    use std::ffi::OsString;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    fn read_mp4_audio_samples(path: &Path) -> (u8, u8, Vec<Vec<u8>>) {
        let bytes = fs::read(path).unwrap();
        let mut samples = Vec::new();
        let mut sr_idx = 3u8;
        let mut ch_cfg = 2u8;
        let mut sizes = Vec::new();
        let mut offsets = Vec::new();

        fn walk(
            data: &[u8],
            sizes: &mut Vec<u32>,
            offsets: &mut Vec<u64>,
            sr_idx: &mut u8,
            ch_cfg: &mut u8,
        ) {
            let mut pos = 0usize;
            while pos + 8 <= data.len() {
                let sz32 = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as u64;
                let kind = &data[pos + 4..pos + 8];
                let (sz, hdr) = if sz32 == 1 {
                    if pos + 16 > data.len() {
                        break;
                    }
                    (
                        u64::from_be_bytes(data[pos + 8..pos + 16].try_into().unwrap()),
                        16usize,
                    )
                } else if sz32 == 0 {
                    ((data.len() - pos) as u64, 8usize)
                } else {
                    (sz32, 8usize)
                };
                if sz < hdr as u64 || pos + sz as usize > data.len() {
                    break;
                }
                let payload = &data[pos + hdr..pos + sz as usize];
                match kind {
                    b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => {
                        walk(payload, sizes, offsets, sr_idx, ch_cfg);
                    }
                    b"stsd" => {
                        if payload.len() >= 16 {
                            let mut p = 8usize;
                            while p + 8 <= payload.len() {
                                let esz = u32::from_be_bytes(payload[p..p + 4].try_into().unwrap())
                                    as usize;
                                if esz < 8 || p + esz > payload.len() {
                                    break;
                                }
                                if &payload[p + 4..p + 8] == b"mp4a"
                                    && esz > 36
                                    && let Some(asc) = super::super::recover::parse_esds_asc(
                                        &payload[p + 36..p + esz],
                                    )
                                {
                                    *sr_idx = asc.sample_rate_idx;
                                    *ch_cfg = asc.channel_config;
                                }
                                p += esz;
                            }
                        }
                    }
                    b"stsz" if payload.len() >= 12 => {
                        let sample_size = u32::from_be_bytes(payload[4..8].try_into().unwrap());
                        let count = u32::from_be_bytes(payload[8..12].try_into().unwrap()) as usize;
                        if sample_size > 0 {
                            sizes.extend(std::iter::repeat_n(sample_size, count));
                        } else {
                            for i in 0..count {
                                let o = 12 + i * 4;
                                if o + 4 <= payload.len() {
                                    sizes.push(u32::from_be_bytes(
                                        payload[o..o + 4].try_into().unwrap(),
                                    ));
                                }
                            }
                        }
                    }
                    b"stco" if payload.len() >= 8 => {
                        let count = u32::from_be_bytes(payload[4..8].try_into().unwrap()) as usize;
                        for i in 0..count {
                            let o = 8 + i * 4;
                            if o + 4 <= payload.len() {
                                offsets.push(u64::from(u32::from_be_bytes(
                                    payload[o..o + 4].try_into().unwrap(),
                                )));
                            }
                        }
                    }
                    _ => {}
                }
                pos += sz as usize;
            }
        }

        walk(&bytes, &mut sizes, &mut offsets, &mut sr_idx, &mut ch_cfg);
        assert!(!sizes.is_empty() && !offsets.is_empty());
        if sizes.len() == offsets.len() {
            for (off, sz) in offsets.into_iter().zip(sizes) {
                let start = off as usize;
                samples.push(bytes[start..start + sz as usize].to_vec());
            }
        } else {
            // Audio-only M4A places all samples contiguously in the first chunk.
            let mut cur = offsets[0] as usize;
            for sz in sizes {
                samples.push(bytes[cur..cur + sz as usize].to_vec());
                cur += sz as usize;
            }
        }
        (sr_idx, ch_cfg, samples)
    }

    #[test]
    fn parses_real_ffmpeg_aac_lc_frames_exact_stereo_and_mono() {
        let Some(paths) = discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let root = std::env::temp_dir().join(format!("ars-aac-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let cancel = AtomicBool::new(false);

        for (name, rate, ch) in [("stereo48.m4a", "48000", "2"), ("mono44.m4a", "44100", "1")] {
            let out = root.join(name);
            let args = vec![
                OsString::from("-nostdin"),
                OsString::from("-y"),
                OsString::from("-v"),
                OsString::from("error"),
                OsString::from("-f"),
                OsString::from("lavfi"),
                OsString::from("-i"),
                OsString::from(format!("sine=frequency=523:sample_rate={rate}:duration=2")),
                OsString::from("-c:a"),
                OsString::from("aac"),
                OsString::from("-ac"),
                OsString::from(ch),
                OsString::from("-b:a"),
                OsString::from("128k"),
                ffmpeg_file_arg(&out),
            ];
            let res = run_command_cancelable(&paths.ffmpeg, &args, &cancel, None).unwrap();
            assert!(res.success, "{name} failed: {}", res.stderr);

            let (sr_idx, ch_cfg, samples) = read_mp4_audio_samples(&out);
            assert!(samples.len() > 50, "expected >50 AAC frames in {name}");
            let mut concat = Vec::new();
            for (idx, frame) in samples.iter().enumerate() {
                let got = parse_aac_lc_frame_len(frame, sr_idx, ch_cfg);
                assert_eq!(
                    got,
                    Some(frame.len()),
                    "{name} frame {idx}: expected {}, got {got:?}",
                    frame.len()
                );
                concat.extend_from_slice(frame);
            }
            // Walk concatenated frames end-to-end.
            let mut pos = 0usize;
            let mut walked = 0usize;
            while pos < concat.len() {
                let step = parse_aac_lc_frame_len(&concat[pos..], sr_idx, ch_cfg)
                    .unwrap_or_else(|| panic!("{name} concat failed at byte {pos}"));
                pos += step;
                walked += 1;
            }
            assert_eq!(walked, samples.len());
            assert_eq!(pos, concat.len());
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn repeated_zero_length_fil_elements_bail_out_early() {
        // ID_FIL = 6 (0b110), count = 0 (0b0000) -> 7 bits per element.
        // Fill 4 KB with repeated 0-byte ID_FIL elements; MAX_ELEMENTS must reject it cleanly.
        let mut buf = vec![0u8; 4096];
        let mut bit_pos = 0usize;
        while bit_pos + 7 <= buf.len() * 8 {
            for (i, b) in [1u8, 1, 0, 0, 0, 0, 0].into_iter().enumerate() {
                if b == 1 {
                    let p = bit_pos + i;
                    buf[p >> 3] |= 1 << (7 - (p & 7));
                }
            }
            bit_pos += 7;
        }
        assert_eq!(parse_aac_lc_frame_len(&buf, 3, 2), None);
    }
}
