//! Firmware container format (reverse-engineered from CRET 5.23.6.0, verified against a USB capture).
//!
//! Layout: 0x100-byte header, then the stage payloads back to back.
//!   0x00  magic "rdhm" (72 64 68 6d), u32 version(=1)
//!   0x08  u16 VID, u16 PID, u16 major, u16 minor, u32 build
//!   0x1c  u32 stage count (entries start at 0x40, 0x40 bytes each; payloads start after the table)
//!   0x40  `count` entries of 0x40 bytes each:
//!         u32 stage (Windows: ComponentId), u32 flags (bit 0 = critical: Windows never writes it),
//!         u32 file_offset, u32 length, u32 flash_addr, u32 used,
//!         u16 major, u16 minor, u32 build (the component version), u16 x4 minimum version, ...
//!   Windows (Windows.Gaming.Input.dll) also requires: header version 1, at most 10 components, and
//!   0x40 + count * 0x40 + sum of all lengths == file size exactly.
//! Every payload byte is sent to the controller unchanged (no encryption on the wire).

use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub struct Stage {
    pub stage: u32,
    /// Entry flags. Bit 0 = critical (the boot part): the Windows update engine skips these ("Skipping critical component").
    pub flags: u32,
    pub file_offset: u32,
    pub length: u32,
    pub flash_addr: u32,
    pub used: u32,
    pub major: u16,
    pub minor: u16,
    pub build: u32,
}

impl Stage {
    /// Windows skips every component whose flag bit 0 is set. XPadZap does the same, and never decides by the stage number.
    pub fn critical(&self) -> bool { self.flags & 1 != 0 }
}

#[derive(Debug)]
pub struct Image {
    pub vid: u16,
    pub pid: u16,
    pub major: u16,
    pub minor: u16,
    pub build: u32,
    pub stages: Vec<Stage>,
}

fn u16le(b: &[u8], o: usize) -> u16 { u16::from_le_bytes([b[o], b[o + 1]]) }
fn u32le(b: &[u8], o: usize) -> u32 { u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) }

pub fn parse(data: &[u8]) -> Result<Image, String> {
    if data.len() < 0x100 { return Err("file too small".into()); }
    if &data[0..4] != b"rdhm" { return Err("not a firmware image (bad magic)".into()); }
    let count = u32le(data, 0x1c) as usize;
    if u32le(data, 4) != 1 { return Err(format!("unsupported manifest version {} (Windows accepts only 1)", u32le(data, 4))); }
    if count == 0 || count > 10 { return Err(format!("implausible stage count {count} (Windows accepts 1 to 10)")); }
    let mut stages = Vec::new();
    for i in 0..count {
        let o = 0x40 + i * 0x40;
        if o + 0x30 > data.len() { return Err("stage table overflows file".into()); }
        let s = Stage {
            stage: u32le(data, o),
            flags: u32le(data, o + 4),
            file_offset: u32le(data, o + 8),
            length: u32le(data, o + 12),
            flash_addr: u32le(data, o + 16),
            used: u32le(data, o + 20),
            major: u16le(data, o + 24),
            minor: u16le(data, o + 26),
            build: u32le(data, o + 28),
        };
        if (s.file_offset as usize) < 0x40 + count * 0x40 {
            return Err(format!("stage {} starts inside the header or stage table instead of after it", s.stage));
        }
        if (s.file_offset as usize).checked_add(s.length as usize).map_or(true, |e| e > data.len()) {
            return Err(format!("stage {} lies outside the file", s.stage));
        }
        stages.push(s);
    }
    // The same consistency rule Windows applies: header + table + every payload must add up to the file size exactly.
    let expected = 0x40u64 + count as u64 * 0x40 + stages.iter().map(|s| s.length as u64).sum::<u64>();
    if expected != data.len() as u64 {
        return Err(format!("inconsistent image: header, table and parts add up to {expected} bytes but the file has {} (Windows refuses such a file too)", data.len()));
    }
    Ok(Image {
        vid: u16le(data, 8),
        pid: u16le(data, 10),
        major: u16le(data, 12),
        minor: u16le(data, 14),
        build: u32le(data, 16),
        stages,
    })
}

/// File names look like `CRET_045E_02EA_v_5_23_6_0_h_<base64url sha256>.bin`.
pub fn expected_sha256_from_name(name: &str) -> Option<[u8; 32]> {
    let stem = name.strip_suffix(".bin")?;
    let h = stem.rsplit_once("_h_")?.1;
    let h = h.trim_end_matches('=');
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in h.chars() {
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            'a'..='z' => c as u32 - 'a' as u32 + 26,
            '0'..='9' => c as u32 - '0' as u32 + 52,
            '-' => 62,
            '_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 { bits -= 8; out.push((acc >> bits) as u8); acc &= (1 << bits) - 1; }
    }
    out.try_into().ok()
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

pub fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

pub fn is_4k_aligned(s: &Stage) -> bool { s.length % 0x1000 == 0 && s.flash_addr % 0x1000 == 0 }

/// The part of the controller's flash that firmware stages may be written to. Every real image seen so far
/// (CRET, MERL, DELP, ZEPH; versions 3.1 to 5.23) keeps its stages inside it. The boot part (0x10000000) carries the
/// "critical" flag in the image; XPadZap and Windows never write it. A stage that is not flagged must lie inside the window.
pub const FLASH_LO: u32 = 0x1000_5000;
pub const FLASH_HI: u32 = 0x100A_5000;

/// Everything wrong with an image that makes it unsafe to write, as plain sentences. Empty = layout is acceptable.
/// `name` is the file name (its version and ids must agree with the header); pass "" to skip that comparison.
pub fn layout_problems(img: &Image, name: &str) -> Vec<String> {
    let mut v = Vec::new();
    if img.vid != 0x045e { v.push(format!("vendor id {:04x} is not Microsoft's", img.vid)); }
    let mut writable = 0;
    for s in &img.stages {
        if s.critical() { continue; } // flagged critical (boot): never written, same as Windows
        writable += 1;
        if !is_4k_aligned(s) { v.push(format!("stage {} is not 4 KB aligned", s.stage)); continue; }
        let end = s.flash_addr as u64 + s.length as u64;
        if s.length == 0 || s.flash_addr < FLASH_LO || end > FLASH_HI as u64 {
            v.push(format!("stage {} would write 0x{:08x}..0x{:08x}, outside the allowed flash window 0x{:08x}..0x{:08x}", s.stage, s.flash_addr, end, FLASH_LO, FLASH_HI));
        }
    }
    if writable == 0 { v.push("the image has no writable stages".into()); }
    if !name.is_empty() {
        match crate::catalogue::parse_name(name) {
            Some(n) => {
                if (n.vid, n.pid) != (img.vid, img.pid) { v.push(format!("the file name says {:04x}:{:04x} but the file is for {:04x}:{:04x}", n.vid, n.pid, img.vid, img.pid)); }
                if (n.major, n.minor, n.build) != (img.major, img.minor, img.build) {
                    v.push(format!("the file name says {}.{}.{} but the file contains {}.{}.{}", n.major, n.minor, n.build, img.major, img.minor, img.build));
                }
            }
            None => v.push("the file name is not in Microsoft's format (NAME_VID_PID_v_a_b_c_d_h_checksum.bin), so it cannot be compared with what is inside".into()),
        }
    }
    v
}

pub fn stage_bytes<'a>(data: &'a [u8], s: &Stage) -> &'a [u8] {
    &data[s.file_offset as usize..s.file_offset as usize + s.length as usize]
}

#[cfg(test)]
mod tests {
    fn tiny_image(offset: u32) -> Vec<u8> {
        let mut d = vec![0u8; 0x100];
        d[0..4].copy_from_slice(b"rdhm");
        d[4..8].copy_from_slice(&1u32.to_le_bytes());
        d[0x1c..0x20].copy_from_slice(&1u32.to_le_bytes());
        let o = 0x40;
        d[o..o + 4].copy_from_slice(&2u32.to_le_bytes());
        d[o + 8..o + 12].copy_from_slice(&offset.to_le_bytes());
        d[o + 12..o + 16].copy_from_slice(&0x80u32.to_le_bytes()); // 0x40 + 0x40 + 0x80 = 0x100 = the file size
        d
    }

    #[test]
    fn a_stage_must_start_after_the_header_and_table() {
        assert!(parse(&tiny_image(0x80)).is_ok());
        assert!(parse(&tiny_image(0x40)).is_err(), "payload starting inside the stage table");
        assert!(parse(&tiny_image(0)).is_err(), "payload starting at the file start");
    }

    use super::*;
    #[test]
    fn name_hash_decodes() {
        let h = expected_sha256_from_name("CRET_045E_02EA_v_5_23_6_0_h_AZDo_HtQUW8EyQpUwUP66UomNyKFDktVpGrJvaXjcR0=.bin").unwrap();
        assert_eq!(hex(&h), "0190e8fc7b50516f04c90a54c143fae94a263722850e4b55a46ac9bda5e3711d");
    }
    fn fake(stages: &[(u32, u32, u32)], vid: u16) -> Image {
        Image { vid, pid: 0x0b12, major: 5, minor: 13, build: 3146,
            stages: stages.iter().map(|&(st, addr, len)| Stage { stage: st, flags: if st == 1 { 1 } else { 0 }, file_offset: 0x100, length: len, flash_addr: addr, used: len, major: 5, minor: 13, build: 3146 }).collect() }
    }
    #[test]
    fn real_layouts_pass_window() {
        // the stage tables of the shipped images (CRET 3.1.1221, CRET/MERL/DELP 5.23.6, MERL 5.13.3146, ZEPH 5.23.6)
        for t in [
            vec![(2, 0x1000_5000, 122_880), (1, 0x1000_0000, 20_480), (4, 0x1002_3000, 532_480), (3, 0x1002_3000, 532_480)],
            vec![(4, 0x1002_7000, 516_096), (3, 0x1002_7000, 516_096), (2, 0x1000_5000, 139_264)],
            vec![(4, 0x1002_7000, 516_096), (3, 0x1002_7000, 516_096), (2, 0x1000_5000, 139_264), (1, 0x1000_0000, 20_480)],
        ] { assert!(layout_problems(&fake(&t, 0x045e), "").is_empty(), "{t:?}"); }
    }
    #[test]
    fn bad_layouts_rejected() {
        assert!(!layout_problems(&fake(&[(3, 0x1000_0000, 4096)], 0x045e), "").is_empty());          // would overwrite the boot part
        assert!(!layout_problems(&fake(&[(3, 0x1002_7000, 0x80000)], 0x045e), "").is_empty());      // runs past the window end
        assert!(!layout_problems(&fake(&[(3, 0x0800_4000, 4096)], 0x045e), "").is_empty());         // other family's flash
        assert!(!layout_problems(&fake(&[(3, 0x1002_7001, 4096)], 0x045e), "").is_empty());         // not aligned
        assert!(!layout_problems(&fake(&[(1, 0x1000_0000, 20_480)], 0x045e), "").is_empty());       // only a boot stage
        assert!(!layout_problems(&fake(&[(3, 0x1002_7000, 4096)], 0x1234), "").is_empty());         // not Microsoft
        assert!(!layout_problems(&fake(&[(3, 0xFFFF_F000, 0x2000)], 0x045e), "").is_empty());       // overflow
    }
    #[test]
    fn name_must_agree_with_header() {
        let img = fake(&[(3, 0x1002_7000, 4096)], 0x045e);
        assert!(layout_problems(&img, "MERL_045E_0B12_v_5_13_3146_0_h_x=.bin").is_empty());
        assert!(!layout_problems(&img, "MERL_045E_0B12_v_5_23_6_0_h_x=.bin").is_empty());
        assert!(!layout_problems(&img, "CRET_045E_02EA_v_5_13_3146_0_h_x=.bin").is_empty());
    }
    #[test]
    fn rejects_garbage() { assert!(parse(&[0u8; 0x200]).is_err()); }

    /// A well-formed synthetic image: `parts` = (stage, flags, flash address, length).
    fn synth(parts: &[(u32, u32, u32, u32)]) -> Vec<u8> {
        let table = 0x40 + parts.len() * 0x40;
        let total = table + parts.iter().map(|p| p.3 as usize).sum::<usize>();
        let mut d = vec![0u8; total];
        d[0..4].copy_from_slice(b"rdhm");
        d[4..8].copy_from_slice(&1u32.to_le_bytes());
        d[8..10].copy_from_slice(&0x045eu16.to_le_bytes());
        d[10..12].copy_from_slice(&0x0b12u16.to_le_bytes());
        d[0x1c..0x20].copy_from_slice(&(parts.len() as u32).to_le_bytes());
        let mut off = table;
        for (i, &(st, fl, addr, len)) in parts.iter().enumerate() {
            let o = 0x40 + i * 0x40;
            for (k, v) in [st, fl, off as u32, len, addr, len].iter().enumerate() { d[o + k * 4..o + k * 4 + 4].copy_from_slice(&v.to_le_bytes()); }
            off += len as usize;
        }
        d
    }
    #[test]
    fn a_well_formed_image_parses_and_the_flag_marks_the_boot_part() {
        let img = parse(&synth(&[(2, 0, 0x1000_5000, 0x1000), (1, 1, 0x1000_0000, 0x1000), (4, 0, 0x1002_7000, 0x2000)])).unwrap();
        assert_eq!(img.stages.iter().map(|s| s.critical()).collect::<Vec<_>>(), vec![false, true, false]);
        assert!(layout_problems(&img, "").is_empty());
    }
    #[test]
    fn the_flag_decides_not_the_stage_number() {
        // a flagged part with another number is skipped like Windows does ...
        let img = parse(&synth(&[(9, 1, 0x1000_0000, 0x1000), (3, 0, 0x1002_7000, 0x1000)])).unwrap();
        assert!(layout_problems(&img, "").is_empty());
        // ... and a part numbered 1 that is NOT flagged is treated as a normal part, so the boot address is refused
        let img = parse(&synth(&[(1, 0, 0x1000_0000, 0x1000), (3, 0, 0x1002_7000, 0x1000)])).unwrap();
        assert!(!layout_problems(&img, "").is_empty());
    }
    #[test]
    fn size_must_add_up_exactly_like_in_windows() {
        let mut d = synth(&[(3, 0, 0x1002_7000, 0x1000)]);
        d.push(0); // one stray byte
        assert!(parse(&d).unwrap_err().contains("inconsistent"));
        let mut d = synth(&[(3, 0, 0x1002_7000, 0x1000)]);
        d.pop(); // one byte missing
        assert!(parse(&d).is_err());
    }
    #[test]
    fn header_version_and_part_count_limits_match_windows() {
        let mut d = synth(&[(3, 0, 0x1002_7000, 0x1000)]);
        d[4] = 2;
        assert!(parse(&d).unwrap_err().contains("manifest version"));
        let eleven: Vec<(u32, u32, u32, u32)> = (2..13).map(|i| (i, 0, 0x1002_7000, 0x1000)).collect();
        assert!(parse(&synth(&eleven)).is_err());
        let ten: Vec<(u32, u32, u32, u32)> = (2..12).map(|i| (i, 0, 0x1002_7000, 0x1000)).collect();
        assert!(parse(&synth(&ten)).is_ok());
    }
}
