//! A BGRT for the logo on screen, so Linux (/sys/firmware/acpi/bgrt) and Plymouth's bgrt theme show the
//! same picture in the same place. The PS5's ACPI tables stay as they are: a copy of their XSDT lists the
//! BGRT too, and a new RSDP points at it, which uboot-shim gives U-Boot from boot_params. Everything sits in
//! SIZE bytes of RAM from the RSDP on, which uboot-shim (Platform.acpi) hands on as ACPI, so it outlives U-Boot,
//! psboot and kexec.

use crate::bootparam;
use core::ptr;
use uboot_shim::{rd, wr};

pub const SIZE: u64 = 0x40_0000;
const XSDT: u64 = 0x80;
const IMAGE: u64 = 0x1000;

unsafe fn sum(a: u64, n: u64) -> u8 {
    0u8.wrapping_sub((0..n).fold(0u8, |s, i| s.wrapping_add(rd::<u8>(a + i))))
}

/// SIZE bytes of RAM below 4 GiB, as high as it goes, clear of boot_params, the command line and the initrd,
/// and not in the RAM that ends highest below 4 GiB: U-Boot moves itself, its heap and its stack to the top
/// of that and makes all of it boot services memory.
unsafe fn take(bp: u64) -> u64 {
    let hi = |lo: u64, hi: u64| rd::<u32>(bp + lo) as u64 | (rd::<u32>(bp + hi) as u64) << 32;
    let rda = hi(bootparam::RAMDISK_IMAGE, bootparam::EXT_RAMDISK_IMAGE);
    let rdsz = hi(bootparam::RAMDISK_SIZE, bootparam::EXT_RAMDISK_SIZE);
    let cl = hi(bootparam::CMD_LINE_PTR, bootparam::EXT_CMD_LINE_PTR);
    let busy = [(bp, 0x1000), (cl, 0x1000), (rda, rdsz)];
    let free = |at: u64| busy.iter().all(|&(a, s)| s == 0 || a + s <= at || a >= at + SIZE);
    let ram = |i: u64| {
        let e = bp + bootparam::E820_TABLE + i * 20;
        (rd::<u32>(e + 16) == 1 && rd::<u64>(e) < 1 << 32).then(|| (rd::<u64>(e), rd::<u64>(e + 8)))
    };
    // boot_params holds 128 entries.
    let n = (rd::<u8>(bp + bootparam::E820_ENTRIES) as u64).min(128);
    let uboot = (0..n).filter_map(ram).map(|(a, s)| (a + s).min(1 << 32)).max().unwrap_or(0);
    let mut best = 0;
    for i in 0..n {
        let Some((a, s)) = ram(i) else { continue };
        if (a + s).min(1 << 32) == uboot {
            continue;
        }
        let mut at = ((a + s).min(1 << 32) & !(SIZE - 1)).saturating_sub(SIZE);
        while at >= a.max(0x100_0000) && !free(at) {
            at -= SIZE;
        }
        if at >= a.max(0x100_0000) && at > best {
            best = at;
        }
    }
    best
}

/// The BGRT for the w x h picture at x, y on a 32-bit framebuffer. Returns the new RSDP (SIZE bytes), or 0.
pub unsafe fn add(bp: u64, fb: u64, pitch: u64, x: u64, y: u64, w: u64, h: u64) -> u64 {
    let old = match rd::<u64>(bp + bootparam::ACPI_RSDP_ADDR) {
        0 => (0xe0000..0x100000).step_by(16).find(|&a| rd::<[u8; 8]>(a) == *b"RSD PTR ").unwrap_or(0),
        a => a,
    };
    if old == 0 || rd::<u8>(old + 15) < 2 {
        return 0;
    }
    let xsdt = rd::<u64>(old + 24);
    let len = rd::<u32>(xsdt + 4) as u64;
    let stride = (w * 3 + 3) & !3;
    if &rd::<[u8; 4]>(xsdt) != b"XSDT" || len < 36 || XSDT + len + 8 > IMAGE || IMAGE + 54 + stride * h > SIZE {
        return 0;
    }
    let at = take(bp);
    if at == 0 {
        return 0;
    }
    // The picture as a 24-bit BMP, bottom-up.
    let img = at + IMAGE;
    wr(img, *b"BM");
    wr(img + 2, (54 + stride * h) as u32);
    wr(img + 6, 0u32);
    wr(img + 10, 54u32);
    for (o, v) in [(14, 40u32), (18, w as u32), (22, h as u32), (26, 1 | 24 << 16), (30, 0), (34, (stride * h) as u32)]
    {
        wr(img + o, v);
    }
    for o in [38, 42, 46, 50] {
        wr(img + o, 0u32);
    }
    for r in 0..h {
        let (src, dst) = (fb + ((y + h - 1 - r) * pitch + x) * 4, img + 54 + r * stride);
        for c in 0..w {
            let p = rd::<u32>(src + c * 4);
            wr(dst + c * 3, p as u16);
            wr(dst + c * 3 + 2, (p >> 16) as u8);
        }
    }
    // The BGRT, with the XSDT's OEM fields.
    let bgrt = at + 0x40;
    ptr::copy(xsdt as *const u8, bgrt as *mut u8, 36);
    wr(bgrt, *b"BGRT");
    wr(bgrt + 4, 56u32);
    wr(bgrt + 8, 1u8);
    wr(bgrt + 36, 1u16);
    wr(bgrt + 38, 1u8);
    wr(bgrt + 39, 0u8);
    wr(bgrt + 40, img);
    wr(bgrt + 48, x as u32);
    wr(bgrt + 52, y as u32);
    wr(bgrt + 9, 0u8);
    wr(bgrt + 9, sum(bgrt, 56));
    // The XSDT's entries, but any old BGRT, then this one.
    let new = at + XSDT;
    ptr::copy(xsdt as *const u8, new as *mut u8, 36);
    let mut end = new + 36;
    for i in 0..(len - 36) / 8 {
        let t = rd::<u64>(xsdt + 36 + i * 8);
        if t != 0 && &rd::<[u8; 4]>(t) != b"BGRT" {
            wr(end, t);
            end += 8;
        }
    }
    wr(end, bgrt);
    wr(new + 4, (end + 8 - new) as u32);
    wr(new + 9, 0u8);
    wr(new + 9, sum(new, end + 8 - new));
    let rsdp = at;
    ptr::copy(old as *const u8, rsdp as *mut u8, 36);
    wr(rsdp + 24, new);
    wr(rsdp + 8, 0u8);
    wr(rsdp + 8, sum(rsdp, 20));
    wr(rsdp + 32, 0u8);
    wr(rsdp + 32, sum(rsdp, 36));
    wr(bp + bootparam::ACPI_RSDP_ADDR, rsdp);
    rsdp
}
