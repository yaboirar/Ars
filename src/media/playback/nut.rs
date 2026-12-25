//! Reads pictures and their times from FFmpeg.
//!
//! NUT is the simplest format of FFmpeg that keeps the exact time of every raw picture. Only
//! what its own writer makes for a single stream is understood here.
use std::io::{self, BufReader, Read};

const FILE_ID: &[u8] = b"nut/multimedia container\0";
const MAIN: u64 = 0x4E4D_7A56_1F5F_04AD;
const STREAM: u64 = 0x4E53_1140_5BF2_F9DB;
const SYNCPOINT: u64 = 0x4E4B_E4AD_EECA_4569;
const INDEX: u64 = 0x4E58_DD67_2F23_E64E;
const INFO: u64 = 0x4E49_AB68_B596_BA78;

const CODED_PTS: u64 = 8;
const STREAM_ID: u64 = 16;
const SIZE_MSB: u64 = 32;
const CHECKSUM: u64 = 64;
const RESERVED: u64 = 128;
const SIDE_DATA: u64 = 256;
const HEADER_IDX: u64 = 1024;
const MATCH_TIME: u64 = 2048;
const CODED: u64 = 4096;
const INVALID: u64 = 8192;

/// The parts between the pictures are tiny.
const MAX_HEADER: u64 = 1024 * 1024;
const MAX_SMALL: usize = 4096;

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

fn varint(r: &mut impl Read) -> io::Result<u64> {
    let mut value = 0u64;
    loop {
        let byte = read_byte(r)?;
        if value >> 57 != 0 {
            return Err(bad("number too big"));
        }
        value = value << 7 | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
}

fn signed(r: &mut impl Read) -> io::Result<i64> {
    let value = varint(r)? as i64 + 1;
    Ok(if value & 1 == 1 {
        -(value >> 1)
    } else {
        value >> 1
    })
}

fn read_byte(r: &mut impl Read) -> io::Result<u8> {
    let mut byte = [0];
    r.read_exact(&mut byte)?;
    Ok(byte[0])
}

#[derive(Clone, Copy, Default)]
struct FrameCode {
    flags: u64,
    pts_delta: i64,
    size_mul: u64,
    size_lsb: u64,
    reserved: u64,
    header: u64,
}

pub struct NutReader<R> {
    input: BufReader<R>,
    is_open: bool,
    codes: Vec<FrameCode>,
    /// The first bytes of small pictures can be left out and are kept here.
    headers: Vec<Vec<u8>>,
    /// Seconds per step, as a fraction.
    bases: Vec<(u64, u64)>,
    base: (u64, u64),
    pts_shift: u32,
    last_pts: i64,
}

impl<R: Read> NutReader<R> {
    pub fn new(input: R) -> Self {
        Self {
            input: BufReader::with_capacity(4096, input),
            is_open: false,
            codes: Vec::new(),
            headers: Vec::new(),
            bases: Vec::new(),
            base: (1, 1),
            pts_shift: 0,
            last_pts: 0,
        }
    }

    /// Fills `picture` with the next one and returns its time in seconds. `None` at the end.
    pub fn next(&mut self, picture: &mut [u8]) -> io::Result<Option<f64>> {
        if !self.is_open {
            let mut id = [0; FILE_ID.len()];
            match self.input.read_exact(&mut id) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(e) => return Err(e),
            }
            if id != FILE_ID {
                return Err(bad("not NUT"));
            }
            self.is_open = true;
        }
        loop {
            let first = match read_byte(&mut self.input) {
                Ok(byte) => byte,
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(e) => return Err(e),
            };
            if first != b'N' {
                return self.frame(first, picture).map(Some);
            }
            let mut code = [first; 8];
            self.input.read_exact(&mut code[1..])?;
            self.packet(u64::from_be_bytes(code))?;
        }
    }

    fn packet(&mut self, code: u64) -> io::Result<()> {
        if ![MAIN, STREAM, SYNCPOINT, INDEX, INFO].contains(&code) {
            return Err(bad("unknown part"));
        }
        let len = varint(&mut self.input)?;
        if len > MAX_HEADER {
            return Err(bad("part too big"));
        }
        if len > 4096 {
            self.input.read_exact(&mut [0; 4])?;
        }
        let mut data = vec![0; len as usize];
        self.input.read_exact(&mut data)?;
        let mut data = &data[..];
        match code {
            MAIN => self.main_header(&mut data),
            STREAM => self.stream_header(&mut data),
            SYNCPOINT => self.syncpoint(&mut data),
            _ => Ok(()),
        }
    }

    fn main_header(&mut self, r: &mut &[u8]) -> io::Result<()> {
        let version = varint(r)?;
        if !(3..=4).contains(&version) {
            return Err(bad("unknown version"));
        }
        if version > 3 {
            varint(r)?;
        }
        if varint(r)? != 1 {
            return Err(bad("not one stream"));
        }
        varint(r)?;
        let bases = varint(r)?;
        if !(1..=64).contains(&bases) {
            return Err(bad("time bases"));
        }
        self.bases.clear();
        for _ in 0..bases {
            let base = (varint(r)?, varint(r)?);
            if base.0 == 0 || base.1 == 0 || base.0 > 1 << 31 || base.1 > 1 << 31 {
                return Err(bad("time base"));
            }
            self.bases.push(base);
        }
        self.codes.clear();
        let mut code = FrameCode {
            size_mul: 1,
            ..Default::default()
        };
        while self.codes.len() < 256 {
            code.flags = varint(r)?;
            let fields = varint(r)?;
            if fields > 64 {
                return Err(bad("frame codes"));
            }
            if fields > 0 {
                code.pts_delta = signed(r)?;
            }
            if fields > 1 {
                code.size_mul = varint(r)?;
            }
            if fields > 2 {
                varint(r)?;
            }
            let size = if fields > 3 { varint(r)? } else { 0 };
            code.reserved = if fields > 4 { varint(r)? } else { 0 };
            let count = if fields > 5 {
                varint(r)?
            } else {
                code.size_mul.saturating_sub(size)
            };
            if fields > 6 {
                signed(r)?;
            }
            if fields > 7 {
                code.header = varint(r)?;
            }
            for _ in 8..fields {
                varint(r)?;
            }
            if count == 0 || count > 256 {
                return Err(bad("frame codes"));
            }
            for i in 0..count {
                if self.codes.len() == usize::from(b'N') {
                    self.codes.push(FrameCode {
                        flags: INVALID,
                        ..Default::default()
                    });
                }
                if self.codes.len() < 256 {
                    self.codes.push(FrameCode {
                        size_lsb: size.saturating_add(i),
                        ..code
                    });
                }
            }
        }
        let headers = varint(r)?;
        if headers >= 128 {
            return Err(bad("headers"));
        }
        self.headers = vec![Vec::new()];
        for _ in 0..headers {
            let len = varint(r)?;
            if len > 256 {
                return Err(bad("header"));
            }
            let mut header = vec![0; len as usize];
            r.read_exact(&mut header)?;
            self.headers.push(header);
        }
        Ok(())
    }

    fn stream_header(&mut self, r: &mut &[u8]) -> io::Result<()> {
        varint(r)?;
        varint(r)?;
        let len = varint(r)?;
        if len > 256 {
            return Err(bad("codec"));
        }
        r.read_exact(&mut vec![0; len as usize])?;
        let base = varint(r)?;
        let base = usize::try_from(base).ok().and_then(|i| self.bases.get(i));
        self.base = *base.ok_or_else(|| bad("time base"))?;
        self.pts_shift = u32::try_from(varint(r)?).unwrap_or(u32::MAX);
        if self.pts_shift >= 32 {
            return Err(bad("time bits"));
        }
        Ok(())
    }

    fn syncpoint(&mut self, r: &mut &[u8]) -> io::Result<()> {
        let value = varint(r)?;
        let count = self.bases.len() as u64;
        if count == 0 {
            return Err(bad("no header"));
        }
        let from = self.bases[(value % count) as usize];
        let up = u128::from(value / count) * u128::from(from.0) * u128::from(self.base.1);
        let pts = up / (u128::from(from.1) * u128::from(self.base.0));
        self.last_pts = i64::try_from(pts).map_err(|_| bad("time"))?;
        Ok(())
    }

    fn frame(&mut self, code: u8, picture: &mut [u8]) -> io::Result<f64> {
        let code = *self
            .codes
            .get(usize::from(code))
            .ok_or_else(|| bad("no header"))?;
        let r = &mut self.input;
        let mut flags = code.flags;
        if flags & INVALID != 0 {
            return Err(bad("frame"));
        }
        if flags & CODED != 0 {
            flags ^= varint(r)?;
        }
        if flags & STREAM_ID != 0 {
            varint(r)?;
        }
        let pts = if flags & CODED_PTS != 0 {
            let coded = i64::try_from(varint(r)?).map_err(|_| bad("time"))?;
            let bit = 1i64 << self.pts_shift;
            if coded < bit {
                let mask = bit - 1;
                let delta = self.last_pts.wrapping_sub(mask / 2);
                (coded.wrapping_sub(delta) & mask).wrapping_add(delta)
            } else {
                coded - bit
            }
        } else {
            self.last_pts.wrapping_add(code.pts_delta)
        };
        let mut size = code.size_lsb;
        if flags & SIZE_MSB != 0 {
            size = code
                .size_mul
                .checked_mul(varint(r)?)
                .and_then(|v| v.checked_add(size))
                .ok_or_else(|| bad("size"))?;
        }
        if flags & MATCH_TIME != 0 {
            varint(r)?;
        }
        let mut header = code.header;
        if flags & HEADER_IDX != 0 {
            header = varint(r)?;
        }
        let mut reserved = code.reserved;
        if flags & RESERVED != 0 {
            reserved = varint(r)?;
        }
        if reserved > 256 || flags & SIDE_DATA != 0 {
            return Err(bad("frame"));
        }
        for _ in 0..reserved {
            varint(r)?;
        }
        if flags & CHECKSUM != 0 {
            r.read_exact(&mut [0; 4])?;
        }
        if size != picture.len() as u64 {
            return Err(bad("picture size"));
        }
        let left_out = if picture.len() > MAX_SMALL {
            &[][..]
        } else {
            let header = usize::try_from(header).ok();
            header
                .and_then(|i| self.headers.get(i))
                .filter(|header| header.len() <= picture.len())
                .ok_or_else(|| bad("header"))?
        };
        let (start, rest) = picture.split_at_mut(left_out.len());
        start.copy_from_slice(left_out);
        r.read_exact(rest)?;
        self.last_pts = pts;
        Ok(pts as f64 * self.base.0 as f64 / self.base.1 as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nut_numbers_are_read_like_ffmpeg_writes_them() {
        assert_eq!(varint(&mut &[0x7f][..]).unwrap(), 127);
        assert_eq!(varint(&mut &[0x81, 0x00][..]).unwrap(), 128);
        assert!(varint(&mut &[0xff; 20][..]).is_err());
        assert!(varint(&mut &[0x81][..]).is_err());
        for (byte, value) in [(0u8, 0i64), (1, 1), (2, -1), (3, 2), (4, -2)] {
            assert_eq!(signed(&mut &[byte][..]).unwrap(), value);
        }
    }

    #[test]
    fn nut_damage_ends_in_an_error_and_never_in_a_panic() {
        let mut picture = vec![0; 600];
        assert!(
            NutReader::new(&b""[..])
                .next(&mut picture)
                .unwrap()
                .is_none()
        );
        assert!(NutReader::new(&[7u8; 100][..]).next(&mut picture).is_err());
        // Random bytes after a real start.
        let mut seed = 1u32;
        for _ in 0..2000 {
            let mut data = FILE_ID.to_vec();
            for part in [MAIN, STREAM, SYNCPOINT] {
                data.extend(part.to_be_bytes());
                data.push(60);
                for _ in 0..80 {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    data.push((seed >> 24) as u8);
                }
            }
            let mut reader = NutReader::new(&data[..]);
            for _ in 0..10 {
                if !matches!(reader.next(&mut picture), Ok(Some(_))) {
                    break;
                }
            }
        }
    }
}
