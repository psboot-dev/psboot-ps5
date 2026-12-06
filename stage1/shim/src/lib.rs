//! psboot's uboot-shim for the PS5 (ps5.rs), which lights the screen first (display.rs). What reads the EDID
//! and the modes needs no PS5 and builds for the host too: `cargo test`.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(not(target_os = "none"), allow(dead_code))]
#![allow(unsafe_op_in_unsafe_fn)]

#[cfg(target_os = "none")]
mod bgrt;
#[cfg(target_os = "none")]
mod display;
mod edid;
mod modes;
#[cfg(target_os = "none")]
mod ps5;
