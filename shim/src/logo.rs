//! The logo, logo.bmp (8-bit, RLE or not, bottom-up), on a screen: about a quarter of its height, every s-th
//! pixel of it below 4K, its middle at 38.2% from the top as Windows asks of a BGRT and Plymouth's bgrt theme
//! puts it (its spinner is at 70%).

pub const LOGO: &[u8] = include_bytes!("../logo.bmp");

/// Where the logo goes on a screen: its top left corner and its size there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub x: u64,
    pub y: u64,
    pub w: u64,
    pub h: u64,
    s: u64,
}

fn le(b: &[u8], at: usize, n: usize) -> u64 {
    (0..n).rev().fold(0, |v, i| v << 8 | *b.get(at + i).unwrap_or(&0) as u64)
}

/// The logo's place on a w x h screen; none when it does not fit even at an eighth.
pub fn place(w: u64, h: u64) -> Option<Place> {
    let b = LOGO;
    let (lw, lh, bpp, rle) = (le(b, 18, 4), le(b, 22, 4), le(b, 28, 2), le(b, 30, 4));
    if b.get(..2) != Some(b"BM") || bpp != 8 || rle > 1 {
        return None;
    }
    let near = (8 * lh / h.max(1)).div_ceil(2).max(1);
    let s = (near..9).find(|s| lw.div_ceil(*s) * 5 <= w * 2 && lh.div_ceil(*s) * 5 <= h * 2)?;
    let (pw, ph) = (lw.div_ceil(s), lh.div_ceil(s));
    Some(Place { x: (w - pw) / 2, y: h * 382 / 1000 - ph / 2, w: pw, h: ph, s })
}

/// The logo's pixels at p's size: column and row from its top left, and 0x00RRGGBB. What the BMP skips is not
/// given.
pub fn paint(p: &Place, mut put: impl FnMut(u64, u64, u32)) {
    let b = LOGO;
    let (data, lw, lh, rle) = (le(b, 10, 4) as usize, le(b, 18, 4), le(b, 22, 4), le(b, 30, 4));
    let s = p.s;
    // The palette's B, G, R.
    let mut px = |x: u64, y: u64, i: u8| {
        if x < lw && y < lh && x.is_multiple_of(s) && y.is_multiple_of(s) {
            put(x / s, p.h - 1 - y / s, le(b, 54 + i as usize * 4, 3) as u32);
        }
    };
    let byte = |i: usize| *b.get(i).unwrap_or(&0);
    if rle == 0 {
        let stride = (lw as usize + 3) & !3;
        for y in 0..lh {
            for x in 0..lw {
                px(x, y, byte(data + y as usize * stride + x as usize));
            }
        }
        return;
    }
    let (mut x, mut y, mut i) = (0u64, 0u64, data);
    while i + 1 < b.len() {
        let (n, c) = (b[i], b[i + 1]);
        i += 2;
        match (n, c) {
            (0, 0) => (x, y) = (0, y + 1),
            (0, 1) => break,
            (0, 2) => {
                (x, y) = (x + byte(i) as u64, y + byte(i + 1) as u64);
                i += 2;
            }
            (0, k) => {
                for j in 0..k as usize {
                    px(x, y, byte(i + j));
                    x += 1;
                }
                i += (k as usize + 1) & !1;
            }
            (n, c) => {
                for _ in 0..n {
                    px(x, y, c);
                    x += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn pixels(p: &Place) -> HashMap<(u64, u64), u32> {
        let mut m = HashMap::new();
        paint(p, |c, r, v| {
            assert!(c < p.w && r < p.h, "({c}, {r}) outside {}x{}", p.w, p.h);
            m.insert((c, r), v);
        });
        m
    }

    #[test]
    fn whole_at_4k_halved_at_1080p() {
        let big = place(3840, 2160).unwrap();
        let small = place(1920, 1080).unwrap();
        assert_eq!((big.s, small.s), (1, 2));
        assert_eq!((small.w, small.h), (big.w.div_ceil(2), big.h.div_ceil(2)));
        assert_eq!(big.h * 4, 2160);
        // Where Plymouth's two-step puts a BGRT image whose offsets do not centre it.
        assert_eq!((big.x, big.y), ((3840 - big.w) / 2, 2160 * 382 / 1000 - big.h / 2));
        assert_eq!(place(1280, 720).unwrap().s, 3);
        assert_eq!(place(2560, 1440).unwrap().s, 2);
        assert_eq!(place(10, 10), None);
    }

    #[test]
    fn halved_is_every_other_pixel_from_the_bottom() {
        let (big, small) = (place(3840, 2160).unwrap(), place(1920, 1080).unwrap());
        let (b, s) = (pixels(&big), pixels(&small));
        assert!(!s.is_empty());
        for (&(c, r), &v) in &s {
            // Row r from the top at half size is BMP row 2 * (h - 1 - r) from the bottom.
            let y = 2 * (small.h - 1 - r);
            assert_eq!(b.get(&(2 * c, big.h - 1 - y)), Some(&v));
        }
    }
}
