//! What the TV's EDID says: its timings, its CTA-861 data blocks, and whether it takes a mode of display-modes.txt.

/// A detailed timing descriptor's width, height, Hz and pixel clock in kHz; none for an interlaced one or
/// another descriptor.
pub fn dtd(d: &[u8]) -> Option<(u64, u64, u64, u64)> {
    let b = |i: usize| *d.get(i).unwrap_or(&0) as u64;
    let clk = b(0) | b(1) << 8;
    if clk == 0 || d.len() < 18 || b(17) & 0x80 != 0 {
        return None;
    }
    let (w, h) = (b(2) | b(4) >> 4 << 8, b(5) | b(7) >> 4 << 8);
    let total = (w + (b(3) | (b(4) & 15) << 8)) * (h + (b(6) | (b(7) & 15) << 8));
    (total != 0).then(|| (w, h, (clk * 10_000 + total / 2) / total, clk * 10))
}

/// The header's 00 in place of the bridge's flags (HDCP 2.2, the FRL rate), and the base block's checksum set
/// again, as spcie's fix_edid.
pub fn fix(edid: &mut [u8]) {
    if let Some(base) = edid.get_mut(..128) {
        base[0] = 0;
        base[127] = 0u8.wrapping_sub(base[..127].iter().fold(0u8, |s, &x| s.wrapping_add(x)));
    }
}

/// How much of what the bridge sent is EDID: the base block if its header holds (byte 0 is the bridge's flags,
/// and the bridge leaves the checksum wrong: fix() sets it again), then the extensions it counts
/// while their checksums hold; 0 for none. An HDMI Forum EEODB, the first data block of a first CTA extension of
/// revision 3 or later, counts the extensions in place of the base block, unless it says 0.
pub fn len(e: &[u8]) -> usize {
    let sum = |b: &[u8]| b.iter().fold(0u8, |s, &x| s.wrapping_add(x));
    let Some(base) = e.get(..128) else { return 0 };
    if base[1..8] != [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0] {
        return 0;
    }
    let count = match e.get(128..135) {
        Some(&[2, rev, d, _, h, 0x78, c @ 1..=255])
            if base[126] != 0 && rev >= 3 && d >= 7 && h >> 5 == 7 && h & 31 >= 2 =>
        {
            c
        }
        _ => base[126],
    };
    let mut n = 128;
    while n < 128 * (1 + count as usize) && e.get(n..n + 128).is_some_and(|b| sum(b) == 0) {
        n += 128;
    }
    n
}

/// The CTA-861 data blocks of the EDID's extensions: tag (the extended tag + 8 for tag 7) and payload.
pub fn cta_blocks(edid: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    edid.chunks_exact(128).skip(1).filter(|x| x[0] == 2).flat_map(|x| {
        let end = (x[2] as usize).clamp(4, 127);
        let mut at = 4;
        core::iter::from_fn(move || {
            let h = *x.get(at)?;
            // Not past the data blocks, where the timings start.
            let p = x.get(at + 1..at + 1 + (h & 31) as usize).filter(|p| at + 1 + p.len() <= end)?;
            at += 1 + p.len();
            match h >> 5 {
                7 => Some((p.first().map_or(0, |&e| e.saturating_add(8)), p.get(1..).unwrap_or(&[]))),
                t => Some((t, p)),
            }
        })
    })
}

/// The EDID's timings as descriptors: the base block's, then the extensions'.
pub fn dtds(edid: &[u8]) -> impl Iterator<Item = (u64, u64, u64, u64)> {
    let base = edid.get(54..126).unwrap_or(&[]).chunks_exact(18);
    let ext = edid
        .chunks_exact(128)
        .skip(1)
        // Offset 0: no timings.
        .filter(|x| x[0] == 2 && x[2] >= 4)
        .flat_map(|x| x.get(x[2] as usize..127).unwrap_or(&[]).chunks_exact(18));
    base.chain(ext).filter_map(dtd)
}

/// Whether the TV takes the mode: as a VIC or a timing, within its TMDS rate (an HDMI 1.x TV says it in its
/// HDMI block, 2.x in its HDMI Forum VSDB or SCDB; 165 MHz without any, as Linux). A mode without a VIC is the bridge's
/// setting for one timing, so only a timing of its clock (Linux takes 241.5 and 241.7 MHz for 1440p).
pub fn takes(edid: &[u8], v: &[u64; 5]) -> bool {
    let mut tmds = 165_000;
    let mut vic = false;
    for (tag, p) in cta_blocks(edid) {
        match (tag, p) {
            // An SVD of 0 is no VIC: not the table's modes without one.
            (2, _) if v[3] != 0 => {
                vic |= p.iter().any(|&s| (if (129..=192).contains(&s) { s & 0x7f } else { s }) as u64 == v[3])
            }
            // The SCDB (extended tag 0x79) has the VSDB's layout from its version on.
            (3, [0x03, 0x0c, 0x00, _, _, _, t, ..]) | (3, [0xd8, 0x5d, 0xc4, _, t, ..]) | (0x81, [_, _, _, t, ..]) => {
                tmds = tmds.max(*t as u64 * 5000)
            }
            _ => {}
        }
    }
    let timing = dtds(edid).any(|d| (d.0, d.1, d.2) == (v[0], v[1], v[2]) && (v[3] != 0 || d.3.abs_diff(v[4]) <= 250));
    (vic || timing) && v[4] <= tmds
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A detailed timing: pixel clock in 10 kHz, then active and blanking, across and down.
    pub fn timing(clk: u16, w: u16, hblank: u16, h: u16, vblank: u16) -> [u8; 18] {
        let mut d = [0; 18];
        d[..2].copy_from_slice(&clk.to_le_bytes());
        (d[2], d[3], d[4]) = (w as u8, hblank as u8, (w >> 8 << 4 | hblank >> 8) as u8);
        (d[5], d[6], d[7]) = (h as u8, vblank as u8, (h >> 8 << 4 | vblank >> 8) as u8);
        d
    }

    pub const P1080: [u8; 18] =
        [0x02, 0x3a, 0x80, 0x18, 0x71, 0x38, 0x2d, 0x40, 0x58, 0x2c, 0x45, 0, 0, 0, 0, 0, 0, 0x1e];
    /// HDMI 1.x's block with a 300 MHz TMDS rate, and HDMI Forum's with 600 MHz.
    pub const HDMI: &[u8] = &[0x03, 0x0c, 0x00, 0x10, 0x00, 0x00, 60];
    pub const HDMI_FORUM: &[u8] = &[0xd8, 0x5d, 0xc4, 1, 120];

    fn close(block: &mut [u8]) {
        block[127] = 0u8.wrapping_sub(block[..127].iter().fold(0u8, |s, &x| s.wrapping_add(x)));
    }

    /// An EDID as the shim keeps it: the preferred timing, then one CTA extension with the data blocks (tag,
    /// payload) and timings.
    pub fn edid(preferred: [u8; 18], blocks: &[(u8, &[u8])], timings: &[[u8; 18]]) -> Vec<u8> {
        let mut e = vec![0u8; 256];
        e[..8].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
        e[54..72].copy_from_slice(&preferred);
        e[126] = 1;
        close(&mut e[..128]);
        (e[128], e[129]) = (2, 3);
        let mut at = 132;
        for (tag, p) in blocks {
            e[at] = tag << 5 | p.len() as u8;
            e[at + 1..at + 1 + p.len()].copy_from_slice(p);
            at += 1 + p.len();
        }
        e[130] = (at - 128) as u8;
        for t in timings {
            e[at..at + 18].copy_from_slice(t);
            at += 18;
        }
        close(&mut e[128..]);
        e
    }

    #[test]
    fn a_timing() {
        assert_eq!(dtd(&P1080), Some((1920, 1080, 60, 148_500)));
        assert_eq!(dtd(&timing(59400, 3840, 560, 2160, 90)), Some((3840, 2160, 60, 594_000)));
        assert_eq!(dtd(&timing(24150, 2560, 160, 1440, 41)), Some((2560, 1440, 60, 241_500)));
        let mut interlaced = P1080;
        interlaced[17] |= 0x80;
        assert_eq!(dtd(&interlaced), None);
        // A monitor descriptor: no pixel clock.
        assert_eq!(dtd(&[0, 0, 0, 0xfc, 0, b'T', b'V', b'\n', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), None);
        assert_eq!(dtd(&P1080[..17]), None);
    }

    #[test]
    fn how_much_is_edid() {
        let e = edid(P1080, &[(2, &[16])], &[]);
        assert_eq!(len(&e), 256);
        assert_eq!(len(&e[..128]), 128);
        assert_eq!(len(&e[..127]), 0);
        assert_eq!(len(&[0; 512]), 0);

        // The bridge's flags in byte 0 and its wrong checksum are the base block's still.
        let mut bridge = e.clone();
        (bridge[0], bridge[127]) = (0x83, bridge[127].wrapping_add(1));
        assert_eq!(len(&bridge), 256);
        fix(&mut bridge);
        assert_eq!(bridge, e);

        let mut bad_extension = e.clone();
        bad_extension[200] ^= 1;
        assert_eq!(len(&bad_extension), 128);
        let mut no_header = e;
        no_header[3] = 0;
        assert_eq!(len(&no_header), 0);
    }

    #[test]
    fn data_blocks() {
        let e = edid(P1080, &[(2, &[16, 0x90]), (3, HDMI), (7, &[0, 1, 2])], &[P1080]);
        let got: Vec<_> = cta_blocks(&e).collect();
        assert_eq!(got, [(2, &[16, 0x90][..]), (3, HDMI), (8, &[1, 2][..])]);

        // A block that says it goes on into the timings ends the list.
        let mut long = edid(P1080, &[(2, &[16])], &[P1080]);
        long[132] = 2 << 5 | 20;
        assert_eq!(cta_blocks(&long).count(), 0);
        // No data blocks when the timings start right away, and none in a block that is no CTA extension.
        assert_eq!(cta_blocks(&edid(P1080, &[], &[P1080])).count(), 0);
        let mut other = edid(P1080, &[(2, &[16])], &[]);
        other[128] = 0x70;
        assert_eq!(cta_blocks(&other).count(), 0);
        assert_eq!(dtds(&edid(P1080, &[], &[P1080])).count(), 2);
    }

    const M1080: [u64; 5] = [1920, 1080, 60, 16, 148_500];
    const M2160: [u64; 5] = [3840, 2160, 60, 97, 594_000];
    const M1440: [u64; 5] = [2560, 1440, 60, 0, 241_500];

    #[test]
    fn a_vic_within_the_tmds_rate() {
        // 165 MHz without an HDMI block.
        let plain = edid(P1080, &[(2, &[16, 97])], &[]);
        assert!(takes(&plain, &M1080) && !takes(&plain, &M2160));
        let hdmi = edid(P1080, &[(2, &[4, 97]), (3, HDMI)], &[]);
        assert!(!takes(&hdmi, &M2160));
        // By its preferred timing, without the VIC.
        assert!(takes(&hdmi, &M1080));
        assert!(takes(&edid(P1080, &[(2, &[97]), (3, HDMI), (3, HDMI_FORUM)], &[]), &M2160));
        // A native mode's bit 7.
        assert!(takes(&edid(timing(2520, 640, 160, 480, 45), &[(2, &[0x90])], &[]), &M1080));
        assert!(!takes(&edid(timing(2520, 640, 160, 480, 45), &[(2, &[4])], &[]), &M1080));
    }

    #[test]
    fn hdmi_forum_scdb() {
        let scdb: &[u8] = &[0x79, 0, 0, 1, 120];
        assert!(takes(&edid(P1080, &[(2, &[97]), (3, HDMI), (7, scdb)], &[]), &M2160));
    }

    #[test]
    fn hdmi_forum_eeodb() {
        let mut e = edid(P1080, &[(7, &[0x78, 2]), (2, &[16]), (3, HDMI), (3, HDMI_FORUM)], &[]);
        e.extend_from_slice(&edid(P1080, &[(2, &[97])], &[])[128..]);
        assert_eq!(len(&e), 384);
        assert!(takes(&e, &M2160) && !takes(&e[..256], &M2160));
        // A count of 0 leaves the base block's 1.
        let mut zero = e.clone();
        (zero[134], zero[255]) = (0, zero[255].wrapping_add(2));
        assert_eq!(len(&zero), 256);
        // Not in an extension of revision 2.
        let mut rev2 = e.clone();
        (rev2[129], rev2[255]) = (2, rev2[255].wrapping_add(1));
        assert_eq!(len(&rev2), 256);
        e.truncate(256);
        assert_eq!(len(&e), 256);
    }

    #[test]
    fn a_mode_without_a_vic_only_by_its_timing() {
        // An SVD of 0 is not the mode's "no VIC".
        assert!(!takes(&edid(P1080, &[(2, &[16, 0, 4]), (3, HDMI)], &[]), &M1440));
        for (clk, taken) in [(24150, true), (24170, true), (24100, false), (31225, false)] {
            let e = edid(P1080, &[(2, &[16]), (3, HDMI)], &[timing(clk, 2560, 160, 1440, 41)]);
            assert_eq!(takes(&e, &M1440), taken, "{clk}");
        }
        // Not past the TMDS rate.
        assert!(!takes(&edid(P1080, &[(2, &[16])], &[timing(24150, 2560, 160, 1440, 41)]), &M1440));
    }
}
