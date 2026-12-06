//! Lights the TV before U-Boot, unless psboot.ps5.shim_display=0, on the GPU the recipe came from: what
//! spcie's probe and amdgpu did in psboot's stage, recorded in display-replay.txt. Its register writes at their
//! pace, its DP AUX transactions and ICC messages with the HDMI bridge, and the PSP message from an SVM guest, as
//! the PS5's transmitter_control sends it. The logo goes into the buffer first, then screen_info says where it is:
//! uboot-shim makes it U-Boot's framebuffer and GOP, and a BGRT (bgrt.rs) hands the logo on. psboot's kernel
//! gets spcie.keep_display=1 and amdgpu.seamless=1, so it takes the screen over as it is.
//! The mode is the TV's from display-modes.txt, by its EDID once the bridge's events are on, or
//! psboot.ps5.shim_mode=<mode>; without an EDID, 1080p60.
//! What happened goes to LOG, readable from Linux in /dev/mem.

use crate::{TSC_KHZ, bar, bgrt, led, ms, pci32, send, take};
use core::arch::x86_64::{__cpuid, _mm_sfence, _mm_stream_si32, _rdtsc};
use core::arch::{asm, global_asm};
use core::ptr;
use uboot_shim::{bda, rd, wr};

const TRACE: &str = include_str!("../display-replay.txt");
const MODES: &str = include_str!("../display-modes.txt");
/// An 8-bit BMP, RLE8 or not, that goes in the middle of the screen. logo.svg 1000 px high, black below to put
/// the power button in the middle: `rsvg-convert -h 1000 -b black logo.svg | convert - -gravity north
/// -background black -extent 672x1298 -dither None -colors 64 -compress RLE BMP3:logo.bmp`.
const LOGO: &[u8] = include_bytes!("../logo.bmp");

/// In uboot-shim's RESV, which it keeps out of the OS's RAM, below U-Boot's first stack.
const LOG: u64 = 0x8d_0000;
const LOG_SIZE: u64 = 0x1_0000;
/// BAR5's size, in dwords.
const REGS: usize = 0x2_0000;

/// The loader's command line.
unsafe fn cmdline(bp: u64) -> &'static [u8] {
    let cl = rd::<u32>(bp + 0x228) as u64 | (rd::<u32>(bp + 0xc8) as u64) << 32;
    if cl == 0 {
        return &[];
    }
    let mut n = 0;
    while n < 4096 && rd::<u8>(cl + n) != 0 {
        n += 1;
    }
    core::slice::from_raw_parts(cl as *const u8, n as usize)
}

/// Not psboot.ps5.shim_display=0 on the loader's command line.
pub unsafe fn wanted(bp: u64) -> bool {
    // A log from before a rest-mode resume is not this boot's.
    wr(LOG, 0u64);
    !cmdline(bp).split(|&c| c == b' ').any(|a| a == b"psboot.ps5.shim_display=0")
}

/// Adds the words to the kernel's command line, as uboot-shim hands it to U-Boot, unless their keys are there.
unsafe fn kernel_args(words: &[&[u8]]) {
    let (cl, mut n) = (rd::<u64>(bda::CMDLINE), rd::<u64>(bda::CMDLINE + 8));
    for w in words {
        let key = w.split(|&c| c == b'=').next().unwrap_or(w);
        let have = core::slice::from_raw_parts(cl as *const u8, n as usize)
            .split(|&c| c == b' ')
            .any(|a| a.split(|&c| c == b'=').next() == Some(key));
        if have || n + 1 + w.len() as u64 > 2047 {
            continue;
        }
        if n != 0 {
            wr(cl + n, b' ');
            n += 1;
        }
        for (i, &c) in w.iter().enumerate() {
            wr(cl + n + i as u64, c);
        }
        n += w.len() as u64;
    }
    wr(cl + n, 0u8);
    wr(bda::CMDLINE + 8, n);
}

/// "PS5SHIM1", the text's length (u32), then the text from LOG + 16.
struct Log {
    n: u64,
    t0: u64,
}

impl Log {
    unsafe fn new() -> Self {
        // RAM keeps an earlier boot's text: none of it past the length.
        for a in (LOG..LOG + LOG_SIZE).step_by(8) {
            wr(a, 0u64);
        }
        wr(LOG, *b"PS5SHIM1");
        Log { n: 0, t0: _rdtsc() }
    }

    unsafe fn b(&mut self, b: u8) {
        if 16 + self.n < LOG_SIZE {
            wr(LOG + 16 + self.n, b);
            self.n += 1;
            wr(LOG + 8, self.n as u32);
        }
    }

    unsafe fn s(&mut self, s: &str) -> &mut Self {
        for &b in s.as_bytes() {
            self.b(b);
        }
        self
    }

    unsafe fn hex(&mut self, v: u64, digits: u32) -> &mut Self {
        for i in (0..digits).rev() {
            self.b(b"0123456789abcdef"[(v >> (i * 4) & 15) as usize]);
        }
        self
    }

    unsafe fn dec(&mut self, mut v: u64) -> &mut Self {
        let mut d = [0u8; 20];
        let mut i = 20;
        loop {
            i -= 1;
            d[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 || i == 0 {
                break;
            }
        }
        for &c in &d[i..] {
            self.b(c);
        }
        self
    }

    /// A new line, from the milliseconds since the start.
    unsafe fn at(&mut self) -> &mut Self {
        if self.n != 0 {
            self.b(b'\n');
        }
        let ms = (_rdtsc() - self.t0) / TSC_KHZ as u64;
        self.dec(ms).s(" ")
    }
}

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
fn steps() -> impl Iterator<Item = (u64, &'static str, core::str::SplitAsciiWhitespace<'static>)> {
    TRACE.lines().filter_map(|l| {
        let mut f = l.split('#').next()?.split_ascii_whitespace();
        Some((micros(f.next()?)?, f.next()?, f))
    })
}

fn hex8(s: &[u8], k: usize) -> u8 {
    let d = |c: Option<&u8>| c.and_then(|&c| (c as char).to_digit(16)).unwrap_or(0) as u8;
    d(s.get(2 * k)) << 4 | d(s.get(2 * k + 1))
}

fn hex32(s: Option<&str>) -> Option<u32> {
    u32::from_str_radix(s?, 16).ok()
}

/// A mode from display-modes.txt: its values in place of the data's last writes to their registers, and its
/// video messages. The recipe's own (2160p60) has neither.
struct Mode {
    name: &'static str,
    /// Register, value, the step of the data's last write to it.
    regs: &'static mut [(u32, u32, u64); 128],
    n: usize,
    video: Video,
}

/// The messages in place of the data's `video` ones, in turn.
#[derive(Clone, Copy)]
struct Video([&'static str; 2]);

impl Video {
    /// What an `i` step sends; `k` counts the video ones gone by.
    fn message(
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
fn table() -> impl Iterator<Item = (&'static str, [u64; 5])> {
    mode_lines().filter(|l| l.1 == "m").map(|(name, _, mut f)| {
        let mut v = [0; 5];
        for e in &mut v {
            *e = f.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        }
        (name, v)
    })
}

/// Mode's registers, out of the shim's 16 KB stack.
static mut MODE_REGS: [(u32, u32, u64); 128] = [(0, 0, 0); 128];

impl Mode {
    /// The one Mode, on MODE_REGS.
    unsafe fn new() -> Mode {
        Mode { name: "", regs: &mut *(&raw mut MODE_REGS), n: 0, video: Video([""; 2]) }
    }

    /// Becomes the mode named `want`; the recipe's when the table has none.
    fn load(&mut self, want: &[u8]) {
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
    fn value(&self, step: u64, a: u32, v: u32) -> u32 {
        self.regs.iter().take(self.n).find(|e| e.0 == a && e.2 == step).map_or(v, |e| e.1)
    }
}

/// psboot.ps5.shim_mode=<mode> on the loader's command line, the last one; `edid` is none.
unsafe fn asked(bp: u64) -> Option<&'static [u8]> {
    let key = b"psboot.ps5.shim_mode=";
    cmdline(bp).split(|&c| c == b' ').filter_map(|a| a.strip_prefix(key)).next_back().filter(|&m| m != b"edid")
}

/// A detailed timing descriptor's width, height, Hz and pixel clock in kHz; none for an interlaced one or
/// another descriptor.
fn dtd(d: &[u8]) -> Option<(u64, u64, u64, u64)> {
    let b = |i: usize| *d.get(i).unwrap_or(&0) as u64;
    let clk = b(0) | b(1) << 8;
    if clk == 0 || d.len() < 18 || b(17) & 0x80 != 0 {
        return None;
    }
    let (w, h) = (b(2) | b(4) >> 4 << 8, b(5) | b(7) >> 4 << 8);
    let total = (w + (b(3) | (b(4) & 15) << 8)) * (h + (b(6) | (b(7) & 15) << 8));
    (total != 0).then(|| (w, h, (clk * 10_000 + total / 2) / total, clk * 10))
}

/// How much of what the bridge sent is EDID: the base block if its header holds (byte 0 is the bridge's flags,
/// and the bridge leaves the checksum wrong: spcie's fix_edid sets it again), then the extensions it counts
/// while their checksums hold; 0 for none.
fn edid_len(e: &[u8]) -> usize {
    let sum = |b: &[u8]| b.iter().fold(0u8, |s, &x| s.wrapping_add(x));
    let Some(base) = e.get(..128) else { return 0 };
    if base[1..8] != [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0] {
        return 0;
    }
    let mut n = 128;
    while n < 128 * (1 + base[126] as usize) && e.get(n..n + 128).is_some_and(|b| sum(b) == 0) {
        n += 128;
    }
    n
}

/// The CTA-861 data blocks of the EDID's extensions: tag (the extended tag + 8 for tag 7) and payload.
fn cta_blocks(edid: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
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
fn dtds(edid: &[u8]) -> impl Iterator<Item = (u64, u64, u64, u64)> {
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
/// HDMI block, 2.x in its HDMI Forum one; 165 MHz without either, as Linux). A mode without a VIC is the bridge's
/// setting for one timing, so only a timing of its clock (Linux takes 241.5 and 241.7 MHz for 1440p).
fn takes(edid: &[u8], v: &[u64; 5]) -> bool {
    let mut tmds = 165_000;
    let mut vic = false;
    for (tag, p) in cta_blocks(edid) {
        match (tag, p) {
            (2, _) => vic |= p.iter().any(|&s| (if (129..=192).contains(&s) { s & 0x7f } else { s }) as u64 == v[3]),
            (3, [0x03, 0x0c, 0x00, _, _, _, t, ..]) | (3, [0xd8, 0x5d, 0xc4, _, t, ..]) => {
                tmds = tmds.max(*t as u64 * 5000)
            }
            _ => {}
        }
    }
    let timing = dtds(edid).any(|d| (d.0, d.1, d.2) == (v[0], v[1], v[2]) && (v[3] != 0 || d.3.abs_diff(v[4]) <= 250));
    (vic || timing) && v[4] <= tmds
}

/// The EDID's maker, product, preferred timing, and the table's modes it takes, into the log.
unsafe fn edid_log(log: &mut Log, edid: &[u8]) {
    let maker = (le(edid, 8, 1) << 8 | le(edid, 9, 1)) as u16;
    log.at().s("EDID ").dec(edid.len() as u64).s(" bytes, ");
    for k in [10, 5, 0] {
        log.b(b'@' + (maker >> k & 31) as u8);
    }
    log.s(" ").hex(le(edid, 10, 2), 4);
    if let Some((w, h, hz, _)) = edid.get(54..72).and_then(dtd) {
        log.s(", preferred ").dec(w).s("x").dec(h).s(" ").dec(hz).s(" Hz");
    }
    log.s(", takes");
    for (name, _) in table().filter(|(_, v)| takes(edid, v)) {
        log.s(" ").s(name);
    }
}

/// The TV's preferred mode if the table has it, else the biggest it takes, then the fastest; the smallest
/// when it takes none.
fn pick(edid: &[u8]) -> Option<&'static str> {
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

unsafe fn us(n: u64) {
    let t = _rdtsc();
    while _rdtsc() - t < n * TSC_KHZ as u64 / 1000 {
        core::hint::spin_loop();
    }
}

unsafe fn pci_write(bdf: u32, reg: u32, v: u32) {
    asm!("out dx, eax", in("dx") 0xcf8u16, in("eax") 0x8000_0000 | bdf << 8 | reg, options(nomem, nostack));
    asm!("out dx, eax", in("dx") 0xcfcu16, in("eax") v, options(nomem, nostack));
}

/// The GPU display-replay.txt comes from: the PS5 Slim's (1002:13db).
unsafe fn gpu() -> Option<u32> {
    (0..0x10000u32).step_by(8).flat_map(|d| d..d + 8).find(|&bdf| pci32(bdf, 0) == 0x13db_1002)
}

/// Uncached from now on in the page tables in use (head.s's: 1 GiB pages).
unsafe fn uncached_now(a: u64) -> bool {
    let (cr3, cr4): (u64, u64);
    asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack));
    asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack));
    const ADDR: u64 = 0x000f_ffff_ffff_f000;
    let mut t = cr3 & ADDR;
    if cr4 & 1 << 12 != 0 {
        t = rd::<u64>(t) & ADDR;
    }
    let e = rd::<u64>(t + (a >> 39 & 511) * 8);
    if e & 1 == 0 {
        return false;
    }
    let at = (e & ADDR) + (a >> 30 & 511) * 8;
    let e = rd::<u64>(at);
    if e & 0x81 != 0x81 {
        return false;
    }
    wr(at, e | 0x18);
    asm!("mov cr3, {}", in(reg) cr3, options(nostack));
    true
}

unsafe fn rdmsr(r: u32) -> u64 {
    let (lo, hi): (u32, u32);
    asm!("rdmsr", in("ecx") r, out("eax") lo, out("edx") hi, options(nomem, nostack));
    (hi as u64) << 32 | lo as u64
}

unsafe fn wrmsr(r: u32, v: u64) {
    asm!("wrmsr", in("ecx") r, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nostack));
}

#[repr(C, align(4096))]
struct Page([u8; 4096]);

static mut VMCB: Page = Page([0; 4096]);
static mut HSAVE: Page = Page([0; 4096]);
static mut STACK: Page = Page([0; 4096]);

// ps5_svm_run(a0, a1, vmcb) runs the guest set up in vmcb, which gets a0 and a1 as rdi and rsi
// (VMRUN leaves them), as drivers/ps5/vmenter.S does. ps5_svm_guest calls rax, then exits.
global_asm!(
    ".globl ps5_svm_run",
    "ps5_svm_run:",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "mov rax, rdx",
    "clgi",
    "vmload rax",
    "vmrun rax",
    "vmsave rax",
    "stgi",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    ".globl ps5_svm_guest",
    "ps5_svm_guest:",
    "call rax",
    "vmmcall",
    "ud2",
);

unsafe extern "C" {
    fn ps5_svm_run(a0: u64, a1: u64, vmcb: u64);
    fn ps5_svm_guest();
}

/// A segment register's descriptor in the GDT, as the VMCB has it (svm_set_segment).
unsafe fn seg(at: u64, sel: u16, gdt: u64) {
    wr(at, sel);
    if sel & !3 == 0 || sel & 4 != 0 {
        return;
    }
    let d = rd::<u64>(gdt + (sel & !7) as u64);
    let mut limit = (d & 0xffff | d >> 32 & 0xf_0000) as u32;
    if d >> 55 & 1 != 0 {
        limit = limit << 12 | 0xfff;
    }
    wr(at + 2, (d >> 40 & 0xff | d >> 44 & 0xf00) as u16);
    wr(at + 4, limit);
    wr(at + 8, d >> 16 & 0xff_ffff | d >> 32 & 0xff00_0000);
}

/// The VBIOS's PSP message through MM_INDEX and MM_DATA (MP0_SMN_C2PMSG_33/34), and its wait for
/// bit 31: g is argument, command, then what came before, after, and the polls.
unsafe extern "C" fn psp_guest(m: u64, g: *mut [u32; 5]) -> u64 {
    let g = &mut *g;
    let (idx, data) = (m as *mut u32, (m + 4) as *mut u32);
    ptr::write_volatile(idx, 0x58184);
    g[2] = ptr::read_volatile(data);
    ptr::write_volatile(idx, 0x58188);
    ptr::write_volatile(data, g[0]);
    ptr::write_volatile(idx, 0x58184);
    ptr::write_volatile(data, g[1]);
    ptr::write_volatile(idx, 0x58184);
    let mut v = 0;
    g[4] = 0;
    while g[4] < 100_000 {
        v = ptr::read_volatile(data);
        if v != u32::MAX && v & 1 << 31 != 0 {
            break;
        }
        us(5);
        g[4] += 1;
    }
    g[3] = v;
    0
}

/// svm_execute_guest's run of psp_guest; the guest's exit code (0x81: its VMMCALL).
unsafe fn psp(m: u64, g: &mut [u32; 5]) -> u64 {
    let (vmcb, hsave, stack) = (&raw mut VMCB as u64, &raw mut HSAVE as u64, &raw mut STACK as u64);
    let efer = rdmsr(0xc000_0080);
    wrmsr(0xc000_0080, efer | 1 << 12);
    let hsave_pa = rdmsr(0xc001_0117);
    wrmsr(0xc001_0117, hsave);
    ptr::write_bytes(vmcb as *mut u8, 0, 4096);
    asm!("vmsave rax", in("rax") vmcb, options(nostack));
    let (mut gdt, mut idt) = ([0u8; 10], [0u8; 10]);
    asm!("sgdt [{}]", in(reg) gdt.as_mut_ptr(), options(nostack));
    asm!("sidt [{}]", in(reg) idt.as_mut_ptr(), options(nostack));
    let base = |d: &[u8; 10]| u64::from_le_bytes([d[2], d[3], d[4], d[5], d[6], d[7], d[8], d[9]]);
    let limit = |d: &[u8; 10]| u16::from_le_bytes([d[0], d[1]]) as u32;
    let (es, cs, ss, ds): (u16, u16, u16, u16);
    asm!("mov {:x}, es", out(reg) es, options(nomem, nostack));
    asm!("mov {:x}, cs", out(reg) cs, options(nomem, nostack));
    asm!("mov {:x}, ss", out(reg) ss, options(nomem, nostack));
    asm!("mov {:x}, ds", out(reg) ds, options(nomem, nostack));
    for (at, sel) in [(0x400, es), (0x410, cs), (0x420, ss), (0x430, ds)] {
        seg(vmcb + at, sel, base(&gdt));
    }
    wr(vmcb + 0x464, limit(&gdt));
    wr(vmcb + 0x468, base(&gdt));
    wr(vmcb + 0x484, limit(&idt));
    wr(vmcb + 0x488, base(&idt));
    let (cr0, cr2, cr3, cr4, dr6, dr7, fl): (u64, u64, u64, u64, u64, u64, u64);
    asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack));
    asm!("mov {}, cr2", out(reg) cr2, options(nomem, nostack));
    asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack));
    asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack));
    asm!("mov {}, dr6", out(reg) dr6, options(nomem, nostack));
    asm!("mov {}, dr7", out(reg) dr7, options(nomem, nostack));
    asm!("pushfq", "pop {}", out(reg) fl, options(nomem));
    wr(vmcb + 0x4d0, efer | 1 << 12);
    wr(vmcb + 0x548, cr4);
    wr(vmcb + 0x550, cr3);
    wr(vmcb + 0x558, cr0);
    wr(vmcb + 0x560, dr7);
    wr(vmcb + 0x568, dr6);
    wr(vmcb + 0x570, fl);
    wr(vmcb + 0x578, ps5_svm_guest as *const () as u64);
    wr(vmcb + 0x5d8, stack + 4096);
    wr(vmcb + 0x5f8, psp_guest as *const () as u64);
    wr(vmcb + 0x640, cr2);
    wr(vmcb + 0x668, rdmsr(0x277));
    // Intercepted: shutdown, VMRUN and VMMCALL. ASID 1, its TLB flushed.
    wr(vmcb + 0x0c, 1u32 << 31);
    wr(vmcb + 0x10, 3u32);
    wr(vmcb + 0x58, 1u32);
    wr(vmcb + 0x5c, 1u8);
    ps5_svm_run(m, g as *mut _ as u64, vmcb);
    let exit = rd::<u64>(vmcb + 0x70);
    wrmsr(0xc001_0117, hsave_pa);
    wrmsr(0xc000_0080, efer);
    exit
}

/// HUBP0's buffer as the steps leave it: address, pitch in pixels; the picture's width and height (DPG's); and
/// the steps.
fn surface(mode: &Mode) -> (u64, u64, u64, u64, u64) {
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

fn le(b: &[u8], at: usize, n: usize) -> u64 {
    (0..n).rev().fold(0, |v, i| v << 8 | *b.get(at + i).unwrap_or(&0) as u64)
}

/// Black with LOGO in the middle, every s-th pixel of it where it is too big for the screen (1080p). Returns
/// where it went.
unsafe fn logo(fb: u64, pitch: u64, w: u64, h: u64) -> Option<(u64, u64, u64, u64)> {
    for p in 0..h * pitch {
        _mm_stream_si32((fb + p * 4) as *mut i32, 0);
    }
    let b = LOGO;
    let (data, lw, lh) = (le(b, 10, 4) as usize, le(b, 18, 4), le(b, 22, 4));
    let (bpp, rle) = (le(b, 28, 2), le(b, 30, 4));
    let s = (1..9).find(|s| lw.div_ceil(*s) <= w && lh.div_ceil(*s) <= h);
    let (Some(s), true) = (s, &b[..2] == b"BM" && bpp == 8 && rle <= 1) else {
        _mm_sfence();
        return None;
    };
    let (sw, sh) = (lw.div_ceil(s), lh.div_ceil(s));
    let (x0, y0) = ((w - sw) / 2, (h - sh) / 2);
    // Bottom-up rows; the palette's B, G, R is the buffer's 0x00RRGGBB.
    let put = |x: u64, y: u64, i: u8| {
        if x < lw && y < lh && x.is_multiple_of(s) && y.is_multiple_of(s) {
            let at = fb + ((y0 + sh - 1 - y / s) * pitch + x0 + x / s) * 4;
            unsafe { _mm_stream_si32(at as *mut i32, le(b, 54 + i as usize * 4, 3) as i32) };
        }
    };
    let byte = |i: usize| *b.get(i).unwrap_or(&0);
    if rle == 0 {
        let stride = (lw as usize + 3) & !3;
        for y in 0..lh {
            for x in 0..lw {
                put(x, y, byte(data + y as usize * stride + x as usize));
            }
        }
    } else {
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
                        put(x, y, byte(i + j));
                        x += 1;
                    }
                    i += (k as usize + 1) & !1;
                }
                (n, c) => {
                    for _ in 0..n {
                        put(x, y, c);
                        x += 1;
                    }
                }
            }
        }
    }
    _mm_sfence();
    Some((x0, y0, sw, sh))
}

const DENTIST_DISPCLK_CNTL: u32 = 0x124;

/// DP_AUX0_AUX_CONTROL, then SW_CONTROL, ARB_CONTROL, INTERRUPT_CONTROL, SW_STATUS, _, SW_DATA.
const AUX: usize = 0x5410;
const SW_CONTROL: usize = AUX + 1;
const ARB_CONTROL: usize = AUX + 2;
const INTERRUPT_CONTROL: usize = AUX + 3;
const SW_STATUS: usize = AUX + 4;
const SW_DATA: usize = AUX + 6;

/// A DP AUX transaction with the HDMI bridge, as dce_aux.c does it: the request out, the reply in, again
/// while the bridge defers. False, and the reply logged, when it is unlike the trace's.
unsafe fn aux(log: &mut Log, regs: *mut u32, step: u64, req: &[u8], want: &[u8]) -> bool {
    let r = |a: usize| ptr::read_volatile(regs.add(a));
    let w = |a: usize, v: u32| ptr::write_volatile(regs.add(a), v);
    let n = req.len() / 2;
    let (mut reply, mut got) = ([0u8; 20], None);
    for _ in 0..7 {
        w(ARB_CONTROL, r(ARB_CONTROL) | 0x1_0000);
        let since = _rdtsc();
        while r(ARB_CONTROL) & 0xc != 4 && _rdtsc() - since < 10 * TSC_KHZ as u64 {
            us(10);
        }
        w(INTERRUPT_CONTROL, r(INTERRUPT_CONTROL) | 2);
        r(SW_STATUS);
        w(SW_CONTROL, r(SW_CONTROL) & !0x1f_0000 | (n as u32) << 16);
        r(SW_DATA);
        for k in 0..n {
            w(SW_DATA, if k == 0 { 1 << 31 } else { 0 } | (hex8(req, k) as u32) << 8);
        }
        w(SW_CONTROL, r(SW_CONTROL) | 1);
        let since = _rdtsc();
        let mut st = r(SW_STATUS);
        while st & 1 == 0 && _rdtsc() - since < 50 * TSC_KHZ as u64 {
            us(10);
            st = r(SW_STATUS);
        }
        got = None;
        if st & 1 != 0 {
            let mut v = r(SW_DATA) & !0xff_0000;
            w(SW_DATA, v);
            v |= 1 << 31;
            w(SW_DATA, v);
            v |= 1;
            w(SW_DATA, v);
            let len = (st >> 24 & 0x1f) as usize;
            for k in 0..len {
                let b = (r(SW_DATA) >> 8) as u8;
                if let Some(x) = reply.get_mut(k) {
                    *x = b;
                }
            }
            got = Some(len.min(reply.len()));
        }
        w(ARB_CONTROL, r(ARB_CONTROL) | 0x2_0000);
        // AUX_DEFER, I2C_DEFER
        if got.is_none_or(|g| g == 0 || reply[0] & 0x30 != 0x20 && reply[0] & 0xc0 != 0x80) {
            break;
        }
        ms(1);
    }
    let Some(len) = got else {
        log.at().s("step ").dec(step).s(": AUX, no reply");
        return false;
    };
    if want.len() == 2 * len && (0..len).all(|k| hex8(want, k) == reply[k]) {
        return true;
    }
    log.at().s("step ").dec(step).s(": AUX reply ");
    for &b in &reply[..len] {
        log.hex(b as u64, 2);
    }
    false
}

// As spcie's sceHdmiDeviceSetVideoMute(0) and sceHdmiSetAudioMute(0) send them; the bridge's events off.
// stopHdcpHw and both unmutes right after the replay, as spcie's keep path: else the bridge's own
// HDCP attempt fails 2.6 s later, mutes and replugs (alone, stopHdcpHw left the screen dark).
const STOP_HDCP: &str = "00021f0000000000200000000000000000000000000000000000000000000000";
const UNMUTE_VIDEO: &str = "001000000000000018000000040c00010208020101705f00";
const UNMUTE_AUDIO: &str = "001000000000000019000000040d0001020903010170a80004";
const EVENTS_OFF: &str = "001000000000000020000000040900010505040100";

/// The HDMI bridge's ICC messages and events, as Linux's spcie and hdmi.c handle them.
struct Icc {
    db: u64,
    mb: u64,
    id: u16,
    up: bool,
    muted: bool,
    replugged: bool,
    rejected: u64,
    /// The mode's video messages, for the replug steps.
    video: Video,
    /// Seen and not yet handled: event 4 (HDCP failed), event 2 (the EDID).
    hdcp: bool,
    new_edid: bool,
    /// Unplugged (event 1) and its EDID not back yet; when the last notification came (TSC).
    unplugged: bool,
    last: u64,
    /// The last EDID, its byte 0 (the bridge's) put back.
    edid: &'static mut [u8; 512],
    edid_n: usize,
    buf: &'static mut [u8; 0x7f0],
}

/// Icc's buffers, out of the stack.
static mut EDID: [u8; 512] = [0; 512];
static mut BUF: [u8; 0x7f0] = [0; 0x7f0];

/// What take() reads of what the bridge sent: a header and a 512-byte EDID.
const TAKEN: usize = 16 + 512;

impl Icc {
    /// Sends a message given in hex as the trace's `i` lines (send() fills magic, id and checksum),
    /// padded to 0x20 bytes as Linux does: the bridge rejects shorter ones. After one without a
    /// reply, nothing more.
    unsafe fn send(&mut self, log: &mut Log, step: u64, a: &str) {
        let a = a.as_bytes();
        let n = (a.len() / 2).min(self.buf.len());
        if !self.up || n < 12 {
            return;
        }
        for (k, b) in self.buf[..n].iter_mut().enumerate() {
            *b = hex8(a, k);
        }
        let len = n.max(0x20);
        self.buf[n..len].fill(0);
        [self.buf[8], self.buf[9]] = (len as u16).to_le_bytes();
        let mut reply = [0u8; 16];
        let sent = _rdtsc();
        let service = self.buf[1];
        send(self.db, self.mb, self.id, &mut self.buf[..len], &mut reply, 0);
        // The reply, keeping what the bridge sends meanwhile.
        let mut got = false;
        while !got && _rdtsc() - sent < 12_000 * TSC_KHZ as u64 {
            match take(self.db, self.mb, &mut self.buf[..TAKEN]) {
                0 => ms(1),
                1 => self.noted(log, false),
                // One whose message timed out (none are sent after that) or the LED hook's: not this one's.
                _ if self.buf[6..8] != self.id.to_le_bytes() => {
                    log.at().s("a reply to another message");
                }
                _ => {
                    reply.copy_from_slice(&self.buf[..16]);
                    got = true;
                }
            }
        }
        log.at().s("step ").dec(step).s(": icc ").hex(service as u64, 2).s(" len ").dec(n as u64);
        if !got {
            log.s(": no reply in 12 s, no more messages");
            self.up = false;
            return;
        }
        log.s(" in ").dec((_rdtsc() - sent) / TSC_KHZ as u64).s(" ms, reply ");
        for &b in &reply {
            log.hex(b as u64, 2);
        }
        if reply[12..14] != [0, 0] {
            self.rejected += 1;
            log.s(" rejected");
        }
        self.id = self.id.wrapping_add(1);
    }

    /// What the bridge sent unasked (service 0x10, the event in data[1]), into the log. After event
    /// 4 (HDCP failed, the video muted) both unmute, as hdmi_notification_handler. The bridge then
    /// unplugs and replugs the TV; on the EDID back Linux sets the mode again, here its bridge part
    /// (the `i` steps marked replug), once.
    /// True when the EDID came (the TV's link up again after a replug).
    unsafe fn notes(&mut self, log: &mut Log) -> bool {
        for _ in 0..8 {
            match take(self.db, self.mb, &mut self.buf[..TAKEN]) {
                0 => break,
                1 => self.noted(log, true),
                _ => {
                    log.at().s("a late reply");
                }
            };
        }
        let (hdcp, edid) = (self.hdcp, self.new_edid);
        (self.hdcp, self.new_edid) = (false, false);
        if hdcp {
            log.at().s("HDCP failed: unmute");
            for m in [UNMUTE_VIDEO, UNMUTE_AUDIO] {
                self.send(log, 0, m);
            }
            self.muted = true;
        }
        if edid && self.muted && !self.replugged {
            log.at().s("EDID after HDCP failure: the replug steps again");
            (self.muted, self.replugged) = (false, true);
            let mut k = 0;
            for (i, (_, op, mut f)) in steps().enumerate() {
                if let (Some(m), Some("replug")) = (f.next(), f.next())
                    && op == "i"
                {
                    let m = self.video.message(m, f, &mut k);
                    self.send(log, i as u64 + 1, m);
                }
            }
        }
        edid
    }

    /// A notification in buf: logged, an EDID (event 2: its size, then it) kept, and with `act` its event for
    /// notes(). While a reply is awaited, as before, only the EDID: notes() acting on events taken then (an unmute,
    /// the replug steps) is untried.
    unsafe fn noted(&mut self, log: &mut Log, act: bool) {
        log.at().s("notification ");
        for &b in &self.buf[..24] {
            log.hex(b as u64, 2);
        }
        if self.buf[1] != 0x10 {
            return;
        }
        self.last = _rdtsc();
        if self.buf[13] == 2 {
            self.unplugged = false;
        }
        match self.buf[13] {
            4 => self.hdcp |= act,
            1 => self.unplugged = true,
            2 => {
                // As much as it says it has, of what the message holds and take() read.
                let len = (u16::from_le_bytes([self.buf[8], self.buf[9]]) as usize).min(TAKEN);
                let n = (u16::from_le_bytes([self.buf[14], self.buf[15]]) as usize).min(len.saturating_sub(16));
                let n = edid_len(&self.buf[16..16 + n]);
                if n == 0 {
                    log.at().s("not an EDID");
                    return;
                }
                self.edid[..n].copy_from_slice(&self.buf[16..16 + n]);
                // The bridge's flags (HDCP 2.2, the FRL rate) in place of the header's 00, and the checksum, as
                // spcie's fix_edid.
                self.edid[0] = 0;
                self.edid[127] = 0u8.wrapping_sub(self.edid[..127].iter().fold(0u8, |s, &x| s.wrapping_add(x)));
                (self.edid_n, self.new_edid) = (n, self.new_edid || act);
            }
            _ => {}
        }
    }
}

pub unsafe fn light(bp: u64, db: u64, mb: u64) -> u64 {
    let mut log = Log::new();
    log.at().s("shim_display: ").dec(TRACE.len() as u64).s(" bytes of trace");
    let Some(bdf) = gpu() else {
        log.at().s("no GPU");
        return 0;
    };
    let cmd = pci32(bdf, 4);
    let m = bar(bdf, 0x24);
    log.at().s("GPU ").hex(bdf as u64, 4).s(" command ").hex(cmd as u64, 4).s(" BAR5 ").hex(m, 10);
    if m == 0 {
        return 0;
    }
    if cmd & 2 == 0 {
        pci_write(bdf, 4, cmd & 0xffff | 6);
    }
    if !uncached_now(m) {
        log.at().s("BAR5 not mapped");
        return 0;
    }
    let asked = asked(bp);
    let mut mode = Mode::new();
    mode.load(asked.unwrap_or(b""));
    let mut icc = Icc {
        db,
        mb,
        id: 0x7100,
        up: true,
        muted: false,
        replugged: false,
        rejected: 0,
        video: mode.video,
        hdcp: false,
        new_edid: false,
        unplugged: false,
        last: 0,
        edid: &mut *(&raw mut EDID),
        edid_n: 0,
        buf: &mut *(&raw mut BUF),
    };
    for _ in 0..5 {
        icc.notes(&mut log);
        ms(1);
    }
    led(db, mb, 2);
    let (mut fb, mut pitch, mut w, mut h) = (0, 0, 0, 0);
    let mut drawn = None;
    let mut chosen = false;

    let regs = m as *mut u32;
    let (mut start, mut at, mut last) = (_rdtsc(), 0u64, None);
    let mut videos = 0;
    let mut i = 0u64;
    let (mut ok, mut differ) = (true, 0u64);
    for (t, op, mut f) in steps() {
        i += 1;
        if i.is_multiple_of(1000) {
            log.at().s("step ").dec(i);
            icc.notes(&mut log);
        }
        // The gaps where amdgpu did other things, at most 100 ms.
        at += t.saturating_sub(last.unwrap_or(t)).min(100_000);
        last = Some(t);
        let until = start + at * TSC_KHZ as u64 / 1000;
        while _rdtsc() < until {
            core::hint::spin_loop();
        }
        // The mode, before the first register write: then the buffer and the logo. The trace's pace goes on after.
        if !chosen && (op == "e" || op == "w") {
            chosen = true;
            let paused = _rdtsc();
            match asked {
                Some(_) => {
                    log.at().s("psboot.ps5.shim_mode=");
                }
                None if op == "e" => {
                    let wait = f.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                    while icc.edid_n == 0 && _rdtsc() - paused < wait * TSC_KHZ as u64 {
                        icc.notes(&mut log);
                        ms(1);
                    }
                    if icc.edid_n == 0 {
                        // What every HDMI TV takes, not the recipe's 4K.
                        mode.load(b"1080p60");
                        icc.video = mode.video;
                        log.at().s("no EDID in ").dec(wait).s(" ms:");
                    } else {
                        let edid = &icc.edid[..icc.edid_n];
                        edid_log(&mut log, edid);
                        if let Some(name) = pick(edid) {
                            mode.load(name.as_bytes());
                            icc.video = mode.video;
                        }
                        log.at().s("from the EDID:");
                    }
                }
                None => {
                    log.at().s("no EDID step:");
                }
            }
            match mode.name {
                "" => log.s(" the recipe's mode"),
                name => log.s(" mode ").s(name).s(", ").dec(mode.n as u64).s(" registers"),
            };
            let total;
            (fb, pitch, w, h, total) = surface(&mode);
            log.at().s("buffer ").hex(fb, 10).s(" pitch ").dec(pitch).s(", ").dec(w).s("x").dec(h);
            log.s(", steps ").dec(total);
            // head.s maps the buffer only with 1 GiB pages, write-back: logo() goes around the caches.
            if fb != 0 && pitch != 0 && w <= pitch && __cpuid(0x8000_0001).edx & 1 << 26 != 0 {
                drawn = logo(fb, pitch, w, h);
                match drawn {
                    Some((x, y, _, _)) => log.at().s("logo at ").dec(x).s(",").dec(y),
                    None => log.at().s("no logo"),
                };
            }
            start += _rdtsc() - paused;
        }
        match op {
            "w" => {
                if let (Some(a), Some(v)) = (hex32(f.next()), hex32(f.next()))
                    && (a as usize) < REGS
                {
                    let v = mode.value(i, a, v);
                    let r = regs.add(a as usize);
                    if a == DENTIST_DISPCLK_CNTL {
                        // Its toggle and done bits as they are now, as REG_UPDATE writes them: the
                        // trace's could leave a divider change undone. Then REG_WAIT for both done.
                        const LIVE: u32 = 0x007e_0000;
                        ptr::write_volatile(r, v & !LIVE | ptr::read_volatile(r) & LIVE);
                        let since = _rdtsc();
                        while ptr::read_volatile(r) & 0x18_0000 != 0x18_0000 && _rdtsc() - since < 100 * TSC_KHZ as u64
                        {
                            us(5);
                        }
                        log.at().s("step ").dec(i).s(": DENTIST ").hex(ptr::read_volatile(r) as u64, 8);
                    } else {
                        ptr::write_volatile(r, v);
                    }
                }
            }
            // A wait the trace had and the 100 ms cap would cut: spcie's probe, before amdgpu.
            "s" => at += f.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) * 1000,
            "a" => {
                if let Some(req) = f.next()
                    && !aux(&mut log, regs, i, req.as_bytes(), f.next().unwrap_or("").as_bytes())
                {
                    differ += 1;
                }
            }
            // Until the bits under the mask are the value (all ones: nothing answered); a mask of 0 only logs.
            "p" => {
                let (Some(a), Some(mask), Some(v)) = (hex32(f.next()), hex32(f.next()), hex32(f.next())) else {
                    continue;
                };
                if a as usize >= REGS {
                    continue;
                }
                let since = _rdtsc();
                let mut got = ptr::read_volatile(regs.add(a as usize));
                let done = |g: u32| g & mask == v && g != u32::MAX;
                while mask != 0 && !done(got) && _rdtsc() - since < 500 * TSC_KHZ as u64 {
                    us(100);
                    got = ptr::read_volatile(regs.add(a as usize));
                }
                log.at().s("step ").dec(i).s(": ").hex(a as u64, 5).s(" = ").hex(got as u64, 8);
                if mask != 0 && !done(got) {
                    log.s(", stopped");
                    ok = false;
                    break;
                }
            }
            "g" => {
                let (Some(arg), Some(cmd)) = (hex32(f.next()), hex32(f.next())) else { continue };
                let svm = __cpuid(0x8000_0001).ecx & 1 << 2 != 0;
                let vm_cr = rdmsr(0xc001_0114);
                log.at().s("step ").dec(i).s(": PSP, SVM ").dec(svm as u64).s(" VM_CR ").hex(vm_cr, 8);
                if !svm || vm_cr & 1 << 4 != 0 {
                    ok = false;
                    break;
                }
                let mut g = [arg, cmd, 0, 0, 0];
                let exit = psp(m, &mut g);
                log.s(": exit ").hex(exit, 2).s(", ").hex(g[2] as u64, 8).s(" before, ");
                log.hex(g[3] as u64, 8).s(" after ").dec(g[4] as u64).s(" polls");
                if exit != 0x81 || g[3] == u32::MAX || g[3] & 1 << 31 == 0 {
                    ok = false;
                    break;
                }
                led(db, mb, 4);
            }
            "i" => {
                icc.notes(&mut log);
                let m = f.next().unwrap_or("");
                icc.send(&mut log, i, mode.video.message(m, f, &mut videos));
            }
            _ => {}
        }
    }
    icc.notes(&mut log);
    log.at().s("stop HDCP, unmute");
    for m in [STOP_HDCP, UNMUTE_VIDEO, UNMUTE_AUDIO] {
        icc.send(&mut log, 0, m);
    }
    log.at().s("replayed ").dec(i).s(" steps, ").dec(differ).s(" AUX replies unlike the trace, ");
    log.dec(icc.rejected).s(" ICC messages rejected");
    // The bridge may relink after stopHdcpHw (unplug, then the EDID): its events handled until 1 s passes with
    // none and no unplug pending, at most 10 s.
    if ok && fb != 0 && pitch != 0 && w != 0 && h != 0 {
        let hold = _rdtsc();
        icc.last = icc.last.max(hold);
        while _rdtsc() - hold < 10_000 * TSC_KHZ as u64
            && (icc.unplugged || _rdtsc() - icc.last < 1000 * TSC_KHZ as u64)
        {
            icc.notes(&mut log);
            ms(1);
        }
        log.at().s("hold ended");
    }
    // spcie's probe turned the bridge's events on (sceControlHdmiEvent(1)); until Linux takes them, off.
    log.at().s("HDMI events off");
    icc.send(&mut log, 0, EVENTS_OFF);
    if !ok || fb == 0 || pitch == 0 || w == 0 || w > pitch || h == 0 {
        return 0;
    }
    // screen_info: a linear framebuffer, 32-bit ARGB, at a 64-bit address.
    wr(bp + 0x0f, 0x23u8);
    wr(bp + 0x12, w as u16);
    wr(bp + 0x14, h as u16);
    wr(bp + 0x16, 32u16);
    wr(bp + 0x18, fb as u32);
    wr(bp + 0x1c, (pitch * 4 * h) as u32);
    wr(bp + 0x24, (pitch * 4) as u16);
    wr(bp + 0x26, [8u8, 16, 8, 8, 8, 0, 8, 24]);
    wr(bp + 0x36, rd::<u32>(bp + 0x36) | 2);
    wr(bp + 0x3a, (fb >> 32) as u32);
    log.at().s("screen_info set");
    // quiet and psboot.quiet: the logo stays until the menu (fbcon takes over only when written to).
    kernel_args(&[
        b"spcie.keep_display=1".as_slice(),
        b"amdgpu.seamless=1",
        b"quiet",
        b"psboot.quiet=1",
        b"printk.devkmsg=on",
    ]);
    let Some((x, y, w, lh)) = drawn else { return 0 };
    let r = bgrt::add(bp, fb, pitch, x, y, w, lh);
    match r {
        0 => log.at().s("no BGRT"),
        r => log.at().s("BGRT, RSDP ").hex(r, 10),
    };
    r
}
