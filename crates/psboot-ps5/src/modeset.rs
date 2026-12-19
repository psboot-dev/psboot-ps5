//! psboot.ps5.trace_modes=1: in one boot, the screen set to each mode below in turn, a register and ICC
//! trace of each (regtrace), for the shim's mode table. Through DRM's legacy mode setting, on a black buffer.
use crate::regtrace;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::Duration;

/// Width, height, refresh, set in this order: with [`MADE`]'s timing where it has one, else with the screen's.
const MODES: [(u16, u16, u32); 7] = [
    (1920, 1080, 60),
    (1280, 720, 60),
    (1920, 1080, 120),
    (2560, 1440, 60),
    (3440, 1440, 50),
    (2560, 1080, 60),
    (3840, 2160, 60),
];

/// Set in place of the screen's own, even when it does not list them (it may show nothing): kHz, h display/sync
/// start/sync end/total, v the same, DRM_MODE_FLAG_*. CVT-RB timings (+hsync -vsync, no VIC): spcie sends those
/// up to 297 MHz as the bridge's manual timing, 1440p at 241.5 MHz as its own 1440p setting. CTA-861's 720p and
/// 2560x1080 have no bridge setting (EINVAL).
const MADE: [(u32, [u16; 4], [u16; 4], u32); 4] = [
    (64000, [1280, 1328, 1360, 1440], [720, 723, 728, 741], 0x9),
    (241500, [2560, 2608, 2640, 2720], [1440, 1443, 1448, 1481], 0x9),
    (265250, [3440, 3488, 3520, 3600], [1440, 1443, 1453, 1474], 0x9),
    (181250, [2560, 2608, 2640, 2720], [1080, 1083, 1093, 1111], 0x9),
];

/// MADE's mode of that size and rate, as DRM takes it.
fn made(w: u16, h: u16, r: u32) -> Option<ModeInfo> {
    let (clock, hs, vs, flags) = *MADE.iter().find(|m| m.1[0] == w && m.2[0] == h)?;
    let mut m = ModeInfo { clock, vrefresh: r, flags, kind: 0x20, ..Default::default() };
    m.h[..4].copy_from_slice(&hs);
    m.v[..4].copy_from_slice(&vs);
    let name = format!("{w}x{h}");
    m.name[..name.len()].copy_from_slice(name.as_bytes());
    Some(m)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ModeInfo {
    clock: u32,
    h: [u16; 5],
    v: [u16; 5],
    vrefresh: u32,
    flags: u32,
    kind: u32,
    name: [u8; 32],
}

#[repr(C)]
#[derive(Default)]
struct CardRes {
    fbs: u64,
    crtcs: u64,
    connectors: u64,
    encoders: u64,
    n: [u32; 4],
    size: [u32; 4],
}

#[repr(C)]
#[derive(Default)]
struct Connector {
    encoders: u64,
    modes: u64,
    props: u64,
    prop_values: u64,
    count_modes: u32,
    count_props: u32,
    count_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    kind: [u32; 2],
    connection: u32,
    mm: [u32; 2],
    subpixel: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct Encoder {
    id: u32,
    kind: u32,
    crtc_id: u32,
    possible_crtcs: u32,
    possible_clones: u32,
}

#[repr(C)]
#[derive(Default)]
struct Crtc {
    connectors: u64,
    count_connectors: u32,
    crtc_id: u32,
    fb_id: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: ModeInfo,
}

#[repr(C)]
#[derive(Default)]
struct Dumb {
    height: u32,
    width: u32,
    bpp: u32,
    flags: u32,
    handle: u32,
    pitch: u32,
    size: u64,
}

#[repr(C)]
#[derive(Default)]
struct Fb {
    fb_id: u32,
    width: u32,
    height: u32,
    pitch: u32,
    bpp: u32,
    depth: u32,
    handle: u32,
}

// The kernel's struct sizes (drm_mode.h), which the ioctl numbers carry.
const _: () = assert!(size_of::<ModeInfo>() == 68 && size_of::<CardRes>() == 64 && size_of::<Connector>() == 80);
const _: () = assert!(size_of::<Encoder>() == 20 && size_of::<Crtc>() == 104 && size_of::<Dumb>() == 32);
const _: () = assert!(size_of::<Fb>() == 28 && iowr::<Crtc>(0xa2) == 0xc068_64a2);

const fn iowr<T>(nr: u64) -> u64 {
    3 << 30 | (size_of::<T>() as u64) << 16 | (b'd' as u64) << 8 | nr
}

fn ioctl<T>(f: &File, req: u64, arg: &mut T) -> io::Result<()> {
    if unsafe { libc::ioctl(f.as_raw_fd(), req as _, arg as *mut T) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Each of [`MODES`] on the first connected screen, with its trace kept as amdgpu-<w>x<h>@<r>.txt by keep.
/// What happened goes into `notes`.
pub fn trace(notes: &mut Vec<String>, keep: impl Fn(&Path, &str)) -> io::Result<()> {
    let mut note = |s: String| {
        psboot::log!("trace_modes: {s}");
        notes.push(s);
    };
    // amdgpu's card: simpledrm, on the shim's screen, may have been card0 and still be while someone holds it.
    let amdgpu = || {
        let names =
            fs::read_dir("/sys/class/drm").ok()?.flatten().map(|d| d.file_name().to_string_lossy().into_owned());
        names
            .filter(|n| n.starts_with("card") && !n.contains('-'))
            .find(|n| fs::read_link(format!("/sys/class/drm/{n}/device/driver")).is_ok_and(|l| l.ends_with("amdgpu")))
    };
    // The menu's drivers may still be loading when an entry boots at once.
    let card = (0..200)
        .find_map(|_| {
            amdgpu().or_else(|| {
                sleep(Duration::from_millis(100));
                None
            })
        })
        .ok_or_else(|| io::Error::other("no amdgpu card after 20 s"))?;
    note(format!("/dev/dri/{card}"));
    let f = OpenOptions::new().read(true).write(true).open(format!("/dev/dri/{card}"))?;
    // Mode setting takes DRM master, which psboot's own screen may hold.
    let mut none = 0u32;
    let master = ioctl(&f, (b'd' as u64) << 8 | 0x1e, &mut none);
    note(format!("DRM master: {}", master.map_or_else(|e| e.to_string(), |_| "yes".into())));
    let mut res = CardRes::default();
    ioctl(&f, iowr::<CardRes>(0xa0), &mut res)?;
    let (mut crtcs, mut conns) = (vec![0u32; res.n[1] as usize], vec![0u32; res.n[2] as usize]);
    res = CardRes { crtcs: crtcs.as_mut_ptr() as u64, connectors: conns.as_mut_ptr() as u64, ..Default::default() };
    res.n[1] = crtcs.len() as u32;
    res.n[2] = conns.len() as u32;
    ioctl(&f, iowr::<CardRes>(0xa0), &mut res)?;
    for id in conns {
        let mut c = Connector { connector_id: id, ..Default::default() };
        ioctl(&f, iowr::<Connector>(0xa7), &mut c)?;
        if c.connection != 1 || c.count_modes == 0 {
            continue;
        }
        let mut modes = vec![ModeInfo::default(); c.count_modes as usize];
        let mut encs = vec![0u32; c.count_encoders as usize];
        c = Connector {
            connector_id: id,
            modes: modes.as_mut_ptr() as u64,
            count_modes: modes.len() as u32,
            encoders: encs.as_mut_ptr() as u64,
            count_encoders: encs.len() as u32,
            ..Default::default()
        };
        ioctl(&f, iowr::<Connector>(0xa7), &mut c)?;
        // None attached when the screen is off.
        let mut e = Encoder {
            id: if c.encoder_id != 0 { c.encoder_id } else { encs.first().copied().unwrap_or(0) },
            ..Default::default()
        };
        if let Err(err) = ioctl(&f, iowr::<Encoder>(0xa6), &mut e) {
            note(format!("encoder {}: {err}", e.id));
        }
        let crtc = match e.crtc_id {
            0 => crtcs.iter().enumerate().find(|(i, _)| e.possible_crtcs & 1 << i != 0).map(|(_, &c)| c).unwrap_or(0),
            c => c,
        };
        note(format!("connector {id}, encoder {}, CRTC {crtc}, {} modes", e.id, modes.len()));
        let mut dumb = Dumb { width: 3840, height: 2160, bpp: 32, ..Default::default() };
        ioctl(&f, iowr::<Dumb>(0xb2), &mut dumb)?;
        for (w, h, r) in MODES {
            // Progressive only.
            let listed = modes.iter().find(|m| m.h[0] == w && m.v[0] == h && m.vrefresh == r && m.flags & 0x10 == 0);
            let Some(m) = made(w, h, r).or(listed.copied()) else {
                note(format!("no {w}x{h}@{r}"));
                continue;
            };
            if listed.is_none() {
                note(format!("{w}x{h}@{r}: not the screen's, set anyway"));
            }
            let mut fb = Fb {
                width: w as u32,
                height: h as u32,
                pitch: dumb.pitch,
                bpp: 32,
                depth: 24,
                handle: dumb.handle,
                ..Default::default()
            };
            if let Err(e) = ioctl(&f, iowr::<Fb>(0xae), &mut fb) {
                note(format!("{w}x{h}@{r}: framebuffer: {e}"));
                continue;
            }
            let mut set = Crtc {
                connectors: &id as *const u32 as u64,
                count_connectors: 1,
                crtc_id: crtc,
                fb_id: fb.fb_id,
                mode_valid: 1,
                mode: m,
                ..Default::default()
            };
            let name = format!("{w}x{h}@{r}");
            if let Err(e) = regtrace::start() {
                note(format!("{name}: trace: {e}"));
            }
            let r2 = ioctl(&f, iowr::<Crtc>(0xa2), &mut set);
            // The bridge's events (HDCP, relink) come over the next seconds.
            sleep(Duration::from_secs(5));
            let tmp = PathBuf::from(format!("/tmp/amdgpu-{name}.txt"));
            let stopped = regtrace::stop(&tmp);
            note(format!("{name}: {}", r2.as_ref().map_or_else(|e| e.to_string(), |_| "set".into())));
            match stopped {
                Ok(()) => keep(&tmp, &name),
                Err(e) => note(format!("{name}: trace: {e}")),
            }
            let mut id = fb.fb_id;
            let _ = ioctl(&f, iowr::<u32>(0xaf), &mut id);
        }
        return Ok(());
    }
    Err(io::Error::other("no connected screen"))
}
