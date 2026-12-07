//! The recipe (display-replay.txt) and the modes it can become (display-modes.txt).

use crate::edid::{dtd, takes};

pub const TRACE: &str = include_str!("../display-replay.txt");
const MODES: &str = include_str!("../display-modes.txt");

/// `<seconds>.<fraction>` in microseconds.
fn micros(t: &str) -> Option<u64> {
    let (s, f) = t.split_once('.')?;
    let mut us = s.parse::<u64>().ok()? * 1_000_000;
    let mut scale = 100_000;
    for c in f.bytes().take(6) {
        us += (c as char).to_digit(10)? as u64 * scale;
        scale /= 10;
    }
    Some(us)
}

/// The trace's steps: when in microseconds, the op, and its fields, without the comments.
pub fn steps() -> impl Iterator<Item = (u64, &'static str, core::str::SplitAsciiWhitespace<'static>)> {
    TRACE.lines().filter_map(|l| {
        let mut f = l.split('#').next()?.split_ascii_whitespace();
        Some((micros(f.next()?)?, f.next()?, f))
    })
}

pub fn hex8(s: &[u8], k: usize) -> u8 {
    let d = |c: Option<&u8>| c.and_then(|&c| (c as char).to_digit(16)).unwrap_or(0) as u8;
    d(s.get(2 * k)) << 4 | d(s.get(2 * k + 1))
}

pub fn hex32(s: Option<&str>) -> Option<u32> {
    u32::from_str_radix(s?, 16).ok()
}

/// A mode from display-modes.txt: its values in place of the data's last writes to their registers, and its
/// video messages. The recipe's own (2160p60) has neither.
pub struct Mode {
    pub name: &'static str,
    /// Register, value, the step of the data's last write to it.
    regs: &'static mut [(u32, u32, u64); 128],
    pub n: usize,
    pub video: Video,
}

/// The messages in place of the data's `video` ones, in turn.
#[derive(Clone, Copy)]
pub struct Video([&'static str; 2]);

impl Video {
    /// What an `i` step sends; `k` counts the video ones gone by.
    pub fn message(
        &self,
        m: &'static str,
        mut tags: core::str::SplitAsciiWhitespace<'static>,
        k: &mut usize,
    ) -> &'static str {
        if !tags.any(|t| t == "video") {
            return m;
        }
        *k += 1;
        self.0.get(*k - 1).copied().filter(|v| !v.is_empty()).unwrap_or(m)
    }
}

/// display-modes.txt's lines without comments: the mode's name, the op and its fields.
fn mode_lines() -> impl Iterator<Item = (&'static str, &'static str, core::str::SplitAsciiWhitespace<'static>)> {
    MODES.lines().filter_map(|l| {
        let mut f = l.split('#').next()?.split_ascii_whitespace();
        Some((f.next()?, f.next()?, f))
    })
}

/// The modes' `m` lines: name, then width, height, Hz, VIC and pixel clock in kHz.
pub fn table() -> impl Iterator<Item = (&'static str, [u64; 5])> {
    mode_lines().filter(|l| l.1 == "m").map(|(name, _, mut f)| {
        let mut v = [0; 5];
        for e in &mut v {
            *e = f.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        }
        (name, v)
    })
}

/// Above HDMI 1.4's 340 MHz the link is scrambled (HDMI 2.0, and the bridge's HDCP 2.2): the mode named, or the
/// recipe's (the table's first) for "".
pub fn scrambled(name: &str) -> bool {
    table().find(|(n, _)| name.is_empty() || *n == name).is_some_and(|(_, v)| v[4] > 340_000)
}

/// Mode's registers, out of the shim's 16 KB stack.
static mut MODE_REGS: [(u32, u32, u64); 128] = [(0, 0, 0); 128];

impl Mode {
    /// The one Mode, on MODE_REGS.
    pub unsafe fn new() -> Mode {
        Mode { name: "", regs: &mut *(&raw mut MODE_REGS), n: 0, video: Video([""; 2]) }
    }

    /// Becomes the mode named `want`; the recipe's when the table has none.
    pub fn load(&mut self, want: &[u8]) {
        let m = self;
        (m.name, m.n, m.video) = ("", 0, Video([""; 2]));
        let mut k = 0;
        for (name, op, mut f) in mode_lines() {
            if name.as_bytes() != want {
                continue;
            }
            m.name = name;
            match op {
                "w" => {
                    if let (Some(a), Some(v)) = (hex32(f.next()), hex32(f.next()))
                        && let Some(e) = m.regs.get_mut(m.n)
                    {
                        *e = (a, v, 0);
                        m.n += 1;
                    }
                }
                "i" => {
                    if let Some(v) = m.video.0.get_mut(k) {
                        *v = f.next().unwrap_or("");
                        k += 1;
                    }
                }
                _ => {}
            }
        }
        for (i, (_, op, mut f)) in steps().enumerate() {
            if op == "w"
                && let Some(a) = hex32(f.next())
                && let Some(e) = m.regs.iter_mut().take(m.n).find(|e| e.0 == a)
            {
                e.2 = i as u64 + 1;
            }
        }
    }

    /// What step `step`, a write of `v` to `a`, writes.
    pub fn value(&self, step: u64, a: u32, v: u32) -> u32 {
        self.regs.iter().take(self.n).find(|e| e.0 == a && e.2 == step).map_or(v, |e| e.1)
    }
}

/// The TV's preferred mode if the table has it, else the biggest it takes, then the fastest; the smallest
/// when it takes none.
pub fn pick(edid: &[u8]) -> Option<&'static str> {
    let preferred = edid.get(54..72).and_then(dtd);
    let size = |v: &[u64; 5]| (v[0] * v[1], v[2]);
    let (mut best, mut least) = (None::<(&'static str, [u64; 5])>, None::<(&'static str, [u64; 5])>);
    for (name, v) in table() {
        if least.is_none_or(|(_, l)| size(&v) < size(&l)) {
            least = Some((name, v));
        }
        if !takes(edid, &v) {
            continue;
        }
        if preferred.is_some_and(|p| (p.0, p.1, p.2) == (v[0], v[1], v[2])) {
            return Some(name);
        }
        if best.is_none_or(|(_, b)| size(&v) > size(&b)) {
            best = Some((name, v));
        }
    }
    best.or(least).map(|b| b.0)
}

/// HUBP0's buffer as the steps leave it: address, pitch in pixels; the picture's width and height (DPG's); and
/// the steps.
pub fn surface(mode: &Mode) -> (u64, u64, u64, u64, u64) {
    let (mut lo, mut hi, mut pitch, mut dim, mut n) = (0, 0, 0, 0, 0);
    for (_, op, mut f) in steps() {
        n += 1;
        if op != "w" {
            continue;
        }
        let (Some(a), Some(v)) = (hex32(f.next()), hex32(f.next())) else { continue };
        match (a, mode.value(n, a, v)) {
            (0x3aca, v) => lo = v as u64,
            (0x3acb, v) => hi = v as u64,
            (0x3ac7, v) => pitch = v as u64 + 1,
            (0x4d16, v) => dim = v as u64,
            _ => {}
        }
    }
    (hi << 32 | lo, pitch, dim >> 16 & 0x3fff, dim & 0x3fff, n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edid::tests::{HDMI, HDMI_FORUM, P1080, edid, timing};

    #[test]
    fn scrambled_modes() {
        assert!(scrambled("") && scrambled("2160p60"));
        assert!(!scrambled("1080p60") && !scrambled("1080p120") && !scrambled("1440p60"));
    }

    /// Not Mode::new(): tests run side by side.
    fn mode(name: &str) -> Mode {
        let mut m = Mode { name: "", regs: Box::leak(Box::new([(0, 0, 0); 128])), n: 0, video: Video([""; 2]) };
        m.load(name.as_bytes());
        m
    }

    #[test]
    fn a_time() {
        assert_eq!(micros("12.345678"), Some(12_345_678));
        assert_eq!(micros("1.5"), Some(1_500_000));
        assert_eq!(micros("3.0000019"), Some(3_000_001));
        assert_eq!(micros("7"), None);
        assert_eq!(micros("1.x"), None);
    }

    #[test]
    fn the_recipe_parses() {
        let mut ops: Vec<&str> = steps().map(|s| s.1).collect();
        assert_eq!(
            ops.len(),
            TRACE.lines().filter(|l| !l.trim_start().starts_with('#') && !l.trim().is_empty()).count()
        );
        ops.sort();
        ops.dedup();
        assert!(ops.iter().all(|o| ["a", "e", "g", "i", "p", "s", "w"].contains(o)), "{ops:?}");
        assert!(steps().zip(steps().skip(1)).all(|(a, b)| a.0 <= b.0), "steps go forward in time");
    }

    #[test]
    fn every_mode_loads_whole() {
        let names: Vec<_> = table().map(|t| t.0).collect();
        assert_eq!(names, ["2160p60", "1080p60", "1080p120", "1440p60"]);
        for (name, v) in table() {
            assert!(v[0] != 0 && v[1] != 0 && v[2] != 0 && v[4] != 0, "{name}: {v:?}");
            let lines = |op| mode_lines().filter(|l| l.0 == name && l.1 == op).count();
            let m = mode(name);
            assert_eq!(m.name, name);
            assert_eq!(m.n, lines("w"), "{name}: its registers fit");
            assert!(lines("i") <= m.video.0.len(), "{name}: its video messages fit");
            // A register the recipe never writes would never be set.
            for e in &m.regs[..m.n] {
                assert!(e.2 != 0, "{name}: the recipe has no write to {:05x}", e.0);
            }
            let (fb, pitch, w, h, steps) = surface(&m);
            assert_eq!((w, h), (v[0], v[1]), "{name}");
            assert!(fb != 0 && pitch >= w && steps != 0, "{name}");
        }
    }

    #[test]
    fn a_mode_the_table_lacks_is_the_recipe() {
        for name in ["", "1080p", "720p60", "2160P60"] {
            let m = mode(name);
            assert_eq!((m.name, m.n), ("", 0), "{name}");
            assert_eq!(surface(&m).2, 3840);
        }
    }

    #[test]
    fn a_mode_s_value_at_the_last_write_only() {
        let m = mode("1080p60");
        let (a, v, step) = m.regs[0];
        assert_eq!(m.value(step, a, 1), v);
        assert_eq!(m.value(step - 1, a, 1), 1);
        assert_eq!(m.value(step, a + 1, 1), 1);
    }

    #[test]
    fn video_messages_in_turn() {
        let v = Video(["aa", ""]);
        let tags = |t: &'static str| t.split_ascii_whitespace();
        let mut k = 0;
        assert_eq!(v.message("m0", tags("replug"), &mut k), "m0");
        assert_eq!(v.message("m1", tags("video replug"), &mut k), "aa");
        assert_eq!(v.message("m2", tags("video"), &mut k), "m2");
        assert_eq!(v.message("m3", tags("video"), &mut k), "m3");
    }

    #[test]
    fn the_mode_for_a_tv() {
        let p2160 = timing(59400, 3840, 560, 2160, 90);
        let all = [16, 63, 97];
        assert_eq!(pick(&edid(p2160, &[(2, &all), (3, HDMI), (3, HDMI_FORUM)], &[])), Some("2160p60"));
        // Its preferred mode past its TMDS rate: the biggest it takes, then the fastest.
        assert_eq!(pick(&edid(p2160, &[(2, &all), (3, HDMI)], &[])), Some("1080p120"));
        assert_eq!(pick(&edid(P1080, &[(2, &all), (3, HDMI), (3, HDMI_FORUM)], &[])), Some("1080p60"));
        // A preferred mode the table lacks.
        let p1440 = timing(24150, 2560, 160, 1440, 41);
        assert_eq!(pick(&edid(timing(8550, 1366, 426, 768, 30), &[(2, &[16, 4])], &[])), Some("1080p60"));
        assert_eq!(pick(&edid(p1440, &[(2, &[16]), (3, HDMI)], &[])), Some("1440p60"));
        // An SVD of 0 does not make it a 1440p TV.
        assert_eq!(pick(&edid(P1080, &[(2, &[16, 0, 4]), (3, HDMI)], &[])), Some("1080p60"));
        assert_eq!(pick(&edid(timing(8550, 1366, 426, 768, 30), &[(2, &[0, 4]), (3, HDMI)], &[])), Some("1080p60"));
        // None it takes: the smallest.
        assert_eq!(pick(&edid(timing(2520, 640, 160, 480, 45), &[], &[])), Some("1080p60"));
        assert_eq!(pick(&[]), Some("1080p60"));
    }
}
