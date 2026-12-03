//! psboot's uboot-shim for the PS5: no COM1, no PIT, and nothing on screen
//! before the OS's amdgpu, so U-Boot and psboot-stub show their steps on the
//! power LED. Their hook is icc_led, which sends the Salina (104d:9107) the
//! ICC message of Linux's ps5_led_set_raw.
#![no_std]
#![allow(unsafe_op_in_unsafe_fn)]

use core::arch::asm;
use core::ptr;
use uboot_shim::{Platform, bda, hook, rd, wr};

uboot_shim::shim!(platform);

/// The Salina's doorbell (BAR2 + 0x108000) and mailbox (BAR4), for icc_led.
const DB: u64 = bda::PLATFORM;
const MB: u64 = bda::PLATFORM + 8;
/// TSC ticks per millisecond.
const TSC_KHZ: u32 = 1_596_300;
/// For U-Boot: no boot delay, no stdin, no "usb start", where it loads a
/// kernel and its initrd, and no prompt after a bootefi that failed.
const ENV: &str = "bootdelay=-2\nstdin=nulldev\nkernel_addr_r=40000000\nramdisk_addr_r=48000000\nusb=0\nstall=1\n";

unsafe fn platform(bp: u64) -> Platform {
    if rd::<u32>(bp + 0x23c) != 5 {
        return Platform::default();
    }
    let salina = salina();
    Platform {
        env: ENV,
        hook: if salina.is_some() { hook(icc_led) } else { 0 },
        ram_uart: true,
        tsc_khz: TSC_KHZ,
        uncached: salina.unwrap_or_default(),
    }
}

unsafe fn pci32(bdf: u32, reg: u32) -> u32 {
    let v;
    asm!("out dx, eax", in("dx") 0xcf8u16, in("eax") 0x8000_0000 | bdf << 8 | reg, options(nomem, nostack));
    asm!("in eax, dx", out("eax") v, in("dx") 0xcfcu16, options(nomem, nostack));
    v
}

/// A memory BAR (64-bit ones take the next register too).
unsafe fn bar(bdf: u32, reg: u32) -> u64 {
    let lo = pci32(bdf, reg);
    (lo & !0xf) as u64 | if lo & 6 == 4 { (pci32(bdf, reg + 4) as u64) << 32 } else { 0 }
}

/// The Salina's doorbell and mailbox, left at DB and MB for icc_led.
unsafe fn salina() -> Option<[u64; 2]> {
    wr(DB, 0u64);
    wr(MB, 0u64);
    let mut bdf = 0;
    while bdf < 0x10000 {
        let id = pci32(bdf, 0);
        if id as u16 == 0xffff && bdf & 7 == 0 {
            bdf += 8;
            continue;
        }
        if id == 0x9107_104d {
            let (db, mb) = (bar(bdf, 0x18), bar(bdf, 0x20));
            if db == 0 || mb == 0 {
                return None;
            }
            wr(DB, db + 0x10_8000);
            wr(MB, mb);
            return Some([db + 0x10_8000, mb]);
        }
        bdf += 1;
    }
    None
}

// What follows runs where hook() copied it, after U-Boot took over the shim's
// memory: it is all in icc_led, with nothing it calls outside .text.hook.

#[inline(always)]
unsafe fn r<T>(a: u64) -> T {
    ptr::read_volatile(a as *const T)
}
#[inline(always)]
unsafe fn w<T>(a: u64, v: T) {
    ptr::write_volatile(a as *mut T, v)
}

#[inline(always)]
unsafe fn ms(n: u64) {
    let t = core::arch::x86_64::_rdtsc();
    while core::arch::x86_64::_rdtsc() - t < n * TSC_KHZ as u64 {
        core::hint::spin_loop();
    }
}

/// Takes what the controller sent; true for a reply.
#[inline(always)]
unsafe fn take(db: u64, mb: u64) -> bool {
    let mut st = r::<u32>(db + 0x14);
    if st == 0 && r::<u16>(mb + 0xff0) != 0 {
        st = 1;
    }
    if st == 0 {
        return false;
    }
    w(db + 0x14, st);
    if st & 1 == 0 {
        return false;
    }
    let ty = r::<u16>(mb + 0x800 + 2);
    w(mb + 0xff0, 0u16);
    w(mb + 0xff4, 1u16);
    w(db + 4, 2u32);
    ty & 0x4000 != 0
}

/// A query: service, type, then the data; waits up to 2 s for the reply.
#[inline(always)]
unsafe fn send(db: u64, mb: u64, id: u16, svc: u8, ty: u16, d: &[u8; 25]) {
    const L: usize = 12 + 25;
    let mut m = [0u8; L];
    m[0] = 0x42;
    m[1] = svc;
    [m[2], m[3]] = ty.to_le_bytes();
    m[4] = 3;
    [m[6], m[7]] = id.to_le_bytes();
    m[8] = L as u8;
    m[12..].copy_from_slice(d);
    let sum = m.iter().fold(0u16, |s, &b| s.wrapping_add(b as u16));
    [m[10], m[11]] = sum.to_le_bytes();
    w(mb + 0x7f4, 0u16);
    for (i, &b) in m.iter().enumerate() {
        w(mb + i as u64, b);
    }
    w(mb + 0x7f0, 1u16);
    w(db + 4, 1u32);
    for _ in 0..2000 {
        if take(db, mb) {
            break;
        }
        ms(1);
    }
}

/// The step's number as the power LED's blue (1), white (2) and orange (4),
/// on or off, as Linux's ps5_led_set_raw.
#[unsafe(link_section = ".text.hook")]
#[inline(never)]
unsafe extern "C" fn icc_led(argc: i32, argv: *const *const u8) -> i64 {
    let (db, mb) = (r::<u64>(DB), r::<u64>(MB));
    let c = if argc > 1 { (**argv.add(1)).wrapping_sub(b'0') } else { 0 };
    let mut d = [0u8; 25];
    d[0] = 3;
    for i in 0..3 {
        let on = c & 1 << i != 0;
        d[4 + 7 * i..11 + 7 * i].copy_from_slice(&[
            0x10 + i as u8,
            1,
            2,
            if on { 0xff } else { 0 },
            5,
            if c != 0 { 3 } else { 4 },
            0,
        ]);
    }
    for _ in 0..5 {
        take(db, mb);
        ms(1);
    }
    send(db, mb, 0x7010 + c as u16, 9, 0x20, &d);
    0
}
