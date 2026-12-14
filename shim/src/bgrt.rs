//! The word psboot as the BGRT's picture, so Linux (/sys/firmware/acpi/bgrt) and Plymouth's bgrt theme show it, and
//! the logo in an OEMP table (/sys/firmware/acpi/tables/OEMP), which psboot draws before a BGRT's: the logo stays to
//! psboot's kexec, the word comes with the next OS. Both at the size and place they have on the screen the OS sets.
//! The PS5's ACPI tables stay as they are: a copy of their XSDT lists both too, and a new RSDP points at it, which
//! uboot-shim gives U-Boot from boot_params. Everything sits in SIZE bytes of RAM from the RSDP on, which
//! uboot-shim (Platform.acpi) hands on as ACPI, so it outlives U-Boot, psboot and kexec.

use crate::logo::{self, Place};
use core::ptr;
use uboot_shim::{bp, rd, wr};

pub const SIZE: u64 = 0x40_0000;
const XSDT: u64 = 0x80;
const IMAGE: u64 = 0x1000;
/// The logo's table: ACPI's header with the OEM ID psboot, the logo's x and y (u32), then the logo as a BMP as the
/// BGRT's is. ACPI leaves signatures OEMx to OEMs.
const OEMP: [u8; 4] = *b"OEMP";

unsafe fn sum(a: u64, n: u64) -> u8 {
    0u8.wrapping_sub((0..n).fold(0u8, |s, i| s.wrapping_add(rd::<u8>(a + i))))
}

/// SIZE bytes of RAM below 4 GiB, as high as it goes, clear of boot_params, the command line and the initrd,
/// and not in the RAM that ends highest below 4 GiB: U-Boot moves itself, its heap and its stack to the top
/// of that and makes all of it boot services memory.
unsafe fn take(bp: u64) -> u64 {
    let hi = |lo: u64, hi: u64| rd::<u32>(bp + lo) as u64 | (rd::<u32>(bp + hi) as u64) << 32;
    let rda = hi(bp::RAMDISK_IMAGE, bp::EXT_RAMDISK_IMAGE);
    let rdsz = hi(bp::RAMDISK_SIZE, bp::EXT_RAMDISK_SIZE);
    let cl = hi(bp::CMD_LINE_PTR, bp::EXT_CMD_LINE_PTR);
    let busy = [(bp, 0x1000), (cl, 0x1000), (rda, rdsz)];
    let free = |at: u64| busy.iter().all(|&(a, s)| s == 0 || a + s <= at || a >= at + SIZE);
    let ram = |i: u64| {
        let e = bp + bp::E820_TABLE + i * bp::E820_ENTRY;
        (rd::<u32>(e + 16) == bp::E820_RAM && rd::<u64>(e) < 1 << 32).then(|| (rd::<u64>(e), rd::<u64>(e + 8)))
    };
    let n = (rd::<u8>(bp + bp::E820_ENTRIES) as u64).min(bp::E820_MAX);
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

/// The size of p as a 24-bit BMP.
fn size(p: &Place) -> u64 {
    54 + ((p.w * 3 + 3) & !3) * p.h
}

/// p as a 24-bit BMP, bottom-up, on black, at a.
unsafe fn bmp(a: u64, p: &Place) {
    let (w, h) = (p.w as u32, p.h as u32);
    let stride = (p.w * 3 + 3) & !3;
    wr(a, *b"BM");
    wr(a + 2, size(p) as u32);
    wr(a + 6, 0u32);
    wr(a + 10, 54u32);
    for (o, v) in [(14, 40u32), (18, w), (22, h), (26, 1 | 24 << 16), (30, 0), (34, (stride * p.h) as u32)] {
        wr(a + o, v);
    }
    for o in [38, 42, 46, 50] {
        wr(a + o, 0u32);
    }
    ptr::write_bytes((a + 54) as *mut u8, 0, (stride * p.h) as usize);
    logo::paint(p, |c, r, v| {
        let dst = a + 54 + (p.h - 1 - r) * stride + c * 3;
        unsafe {
            wr(dst, v as u16);
            wr(dst + 2, (v >> 16) as u8);
        }
    });
}

/// The BGRT with the word at word, and the logo's table with it at logo. Returns the new RSDP (SIZE bytes), or 0.
pub unsafe fn add(bp: u64, word: &Place, logo: &Place) -> u64 {
    let old = match rd::<u64>(bp + bp::ACPI_RSDP_ADDR) {
        0 => (0xe0000..0x100000).step_by(16).find(|&a| rd::<[u8; 8]>(a) == *b"RSD PTR ").unwrap_or(0),
        a => a,
    };
    if old == 0 || rd::<u8>(old + 15) < 2 {
        return 0;
    }
    let xsdt = rd::<u64>(old + 24);
    let len = rd::<u32>(xsdt + 4) as u64;
    let (table, table_len) = (IMAGE + size(word).next_multiple_of(16), 44 + size(logo));
    if &rd::<[u8; 4]>(xsdt) != b"XSDT" || len < 36 || XSDT + len + 16 > IMAGE || table + table_len > SIZE {
        return 0;
    }
    let at = take(bp);
    if at == 0 {
        return 0;
    }
    let img = at + IMAGE;
    bmp(img, word);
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
    wr(bgrt + 48, word.x as u32);
    wr(bgrt + 52, word.y as u32);
    wr(bgrt + 9, 0u8);
    wr(bgrt + 9, sum(bgrt, 56));
    // The logo's table, with the XSDT's other fields.
    let t = at + table;
    ptr::copy(xsdt as *const u8, t as *mut u8, 36);
    wr(t, OEMP);
    wr(t + 4, table_len as u32);
    wr(t + 8, 1u8);
    wr(t + 10, *b"psboot");
    wr(t + 36, logo.x as u32);
    wr(t + 40, logo.y as u32);
    bmp(t + 44, logo);
    wr(t + 9, 0u8);
    wr(t + 9, sum(t, table_len));
    // The XSDT's entries, but any old BGRT, then these two.
    let new = at + XSDT;
    ptr::copy(xsdt as *const u8, new as *mut u8, 36);
    let mut end = new + 36;
    for i in 0..(len - 36) / 8 {
        let e = rd::<u64>(xsdt + 36 + i * 8);
        if e != 0 && &rd::<[u8; 4]>(e) != b"BGRT" {
            wr(end, e);
            end += 8;
        }
    }
    wr(end, bgrt);
    wr(end + 8, t);
    end += 16;
    wr(new + 4, (end - new) as u32);
    wr(new + 9, 0u8);
    wr(new + 9, sum(new, end - new));
    let rsdp = at;
    ptr::copy(old as *const u8, rsdp as *mut u8, 36);
    wr(rsdp + 24, new);
    wr(rsdp + 8, 0u8);
    wr(rsdp + 8, sum(rsdp, 20));
    wr(rsdp + 32, 0u8);
    wr(rsdp + 32, sum(rsdp, 36));
    wr(bp + bp::ACPI_RSDP_ADDR, rsdp);
    rsdp
}
