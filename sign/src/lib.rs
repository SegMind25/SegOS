//! What SegOS signs with: updates (`segos-update`) and, for Secure Boot,
//! the kernel and the initramfs, which the bootloader checks.

#![cfg_attr(not(test), no_std)]

pub mod boot;
pub mod ed25519;
pub mod sha512;
