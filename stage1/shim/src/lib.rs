//! psboot's uboot-shim for the PS5 (ps5.rs), which lights the screen first (display.rs). What reads the EDID
//! and the modes needs no PS5 and builds for the host too: `cargo test`.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(not(target_os = "none"), allow(dead_code))]
#![allow(unsafe_op_in_unsafe_fn)]

/// struct boot_params (arch/x86/include/uapi/asm/bootparam.h), with screen_info at its start.
#[cfg(target_os = "none")]
mod bootparam {
    pub const ORIG_VIDEO_IS_VGA: u64 = 0x0f;
    pub const LFB_WIDTH: u64 = 0x12;
    pub const LFB_HEIGHT: u64 = 0x14;
    pub const LFB_DEPTH: u64 = 0x16;
    pub const LFB_BASE: u64 = 0x18;
    pub const LFB_SIZE: u64 = 0x1c;
    pub const LFB_LINELENGTH: u64 = 0x24;
    /// Size and position of red, green, blue and reserved.
    pub const RED_SIZE: u64 = 0x26;
    pub const CAPABILITIES: u64 = 0x36;
    pub const EXT_LFB_BASE: u64 = 0x3a;
    pub const VIDEO_TYPE_VLFB: u8 = 0x23;
    pub const CAPABILITY_64BIT_BASE: u32 = 1 << 1;
    pub const ACPI_RSDP_ADDR: u64 = 0x070;
    pub const EXT_RAMDISK_IMAGE: u64 = 0x0c0;
    pub const EXT_RAMDISK_SIZE: u64 = 0x0c4;
    pub const EXT_CMD_LINE_PTR: u64 = 0x0c8;
    pub const E820_ENTRIES: u64 = 0x1e8;
    pub const RAMDISK_IMAGE: u64 = 0x218;
    pub const RAMDISK_SIZE: u64 = 0x21c;
    pub const CMD_LINE_PTR: u64 = 0x228;
    pub const HARDWARE_SUBARCH: u64 = 0x23c;
    pub const E820_TABLE: u64 = 0x2d0;
    /// What ps5-linux-loader and the kernel's ps5-efi-subarch patch set.
    pub const X86_SUBARCH_PS5: u32 = 5;
}

#[cfg(target_os = "none")]
mod bgrt;
#[cfg(target_os = "none")]
mod display;
mod edid;
mod modes;
#[cfg(target_os = "none")]
mod ps5;
