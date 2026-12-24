//! Registers: offsets in the device's first BAR.

/// Registers whose upper half says which bits of the lower one to change.
pub const fn on(bits: u32) -> u32 {
    bits << 16 | bits
}
pub const fn off(bits: u32) -> u32 {
    bits << 16
}

/// Keeps the graphics part awake, for the kernel (bit 0).
pub const FORCEWAKE: u32 = 0xa188;
pub const FORCEWAKE_ACK: u32 = 0x13_0044;

pub const RESET: u32 = 0x941c;
pub const RESET_ALL: u32 = 1 << 0;

/// Which units are fused off.
pub const FUSE2: u32 = 0x9120;
pub const EU_DISABLE: [u32; 3] = [0x9134, 0x9138, 0x913c];

/// Power saving states, off; and the clock.
pub const RC_CONTROL: u32 = 0xa090;
pub const RP_CONTROL: u32 = 0xa024;
/// Turbo of the graphics' own kind, which counts as busy what is.
pub const RP_CONTROL_ON: u32 = 1 << 11 | 2 << 9 | 1 << 8 | 1 << 7 | 2 << 3 | 2;
pub const RP_REQUEST: u32 = 0xa008;
/// The highest, the guaranteed and the lowest clock, in 50 MHz.
pub const RP_CAPABLE: u32 = 0x14_5998;

/// What the cache bits of page table entries mean.
pub const PAT: [u32; 2] = [0x40e0, 0x40e4];
/// Makes it look at the global translation table anew.
pub const GGTT_FLUSH: u32 = 0x10_1008;

/// Interrupts: the main switch, and the render engine's group of
/// registers.
pub const IRQ_MASTER: u32 = 0x4_4200;
pub const IRQ_MASTER_ON: u32 = 1 << 31;
/// (Status, mask, identity and enable, 4 bytes each.)
pub const IRQ_GT: u32 = 0x4_4300;
/// All groups: the engines', the display's and others.
pub const IRQ_GROUPS: [u32; 11] = [
    0x4_4300, 0x4_4310, 0x4_4320, 0x4_4330, 0x4_4400, 0x4_4410, 0x4_4420, 0x4_4440, 0x4_4460,
    0x4_4470, 0x4_44e0,
];
pub const IRQ_USER: u32 = 1 << 0;
pub const IRQ_ERROR: u32 = 1 << 3;
pub const IRQ_SWITCH: u32 = 1 << 8;

/// What a page fault was about.
pub const FAULT: u32 = 0x4094;
pub const FAULT_DATA: [u32; 2] = [0x4b10, 0x4b14];

/// The render engine's own registers.
pub const RENDER: u32 = 0x2000;
pub const RING_TAIL: u32 = RENDER + 0x30;
pub const RING_HEAD: u32 = RENDER + 0x34;
pub const RING_START: u32 = RENDER + 0x38;
pub const RING_CTL: u32 = RENDER + 0x3c;
pub const PSMI: u32 = RENDER + 0x50;
pub const IPEHR: u32 = RENDER + 0x68;
pub const INSTDONE: u32 = RENDER + 0x6c;
pub const ACTHD: u32 = RENDER + 0x74;
pub const ACTHD_HIGH: u32 = RENDER + 0x5c;
pub const STATUS_PAGE: u32 = RENDER + 0x80;
pub const STATUS_MASK: u32 = RENDER + 0x98;
pub const MODE: u32 = RENDER + 0x9c;
pub const MODE_STOP: u32 = 1 << 8;
pub const MODE_IDLE: u32 = 1 << 9;
pub const ERROR: u32 = RENDER + 0xb0;
pub const ERROR_MASK: u32 = RENDER + 0xb4;
pub const ERROR_NOW: u32 = RENDER + 0xb8;
pub const INSTPM: u32 = RENDER + 0xc0;
pub const RESET_READY: u32 = RENDER + 0xd0;
pub const BATCH_NOW: u32 = RENDER + 0x140;
pub const BATCH_NOW_HIGH: u32 = RENDER + 0x168;
/// Four writes start the contexts of two descriptors.
pub const SUBMIT: u32 = RENDER + 0x230;
pub const RUN_STATUS: u32 = RENDER + 0x234;
pub const CONTEXT_CONTROL: u32 = RENDER + 0x244;
pub const RING_MODE: u32 = RENDER + 0x29c;
pub const RING_MODE_LISTS: u32 = 1 << 15;
pub const TIMESTAMP: u32 = RENDER + 0x358;
/// What became of contexts: a buffer of pairs and the pointer into it.
pub const EVENTS: u32 = RENDER + 0x370;
pub const EVENTS_POINTER: u32 = RENDER + 0x3a0;
pub const EVENTS_LEN: u32 = 6;
pub const EVENT_IDLE: u32 = 1 << 3;

// Errata: Intel's names for the registers, and what each needs.
pub const GAM_ECOCHK: u32 = 0x4090;
pub const GTT_CACHE: u32 = 0x4024;
pub const L3_LRA: u32 = 0x4dd4;
pub const FF_THREAD_MODE: u32 = 0x20a0;
pub const UCGCTL1: u32 = 0x9400;
pub const MISCCPCTL: u32 = 0x9424;
pub const UCGCTL6: u32 = 0x9430;
pub const L3SQC1: u32 = 0xb100;
pub const L3SQC4: u32 = 0xb118;
pub const CACHE_MODE_0: u32 = 0x7000;
pub const CACHE_MODE_1: u32 = 0x7004;
pub const GT_MODE: u32 = 0x7008;
pub const HDC_CHICKEN0: u32 = 0x7300;
pub const HALF_SLICE_CHICKEN3: u32 = 0xe184;
pub const ROW_CHICKEN: u32 = 0xe4f0;
pub const ROW_CHICKEN2: u32 = 0xe4f4;
