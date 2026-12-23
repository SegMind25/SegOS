//! The desktop's looks: colours, corners, fonts and wallpaper. `Pixel`
//! (the default) is retro 16-bit pixel art; the others take their
//! colours from well-known Linux desktops. The choice is kept in
//! `/etc/segdesk/theme`, which segdesk watches, so `segos-theme NAME`
//! or the launcher's theme button changes the running desktop.

use crate::gfx::{lerp, rgb};

pub const FILE: &str = "/etc/segdesk/theme";

pub struct Theme {
    pub id: &'static str,
    pub name: &'static str,
    /// Hard edges, bevels and the bitmap font.
    pub pixel: bool,
    /// Corner radius of windows and the menu.
    pub radius: i32,
    pub accent: u32,
    pub panel: u32,
    pub panel_alpha: u8,
    /// Bright and secondary text.
    pub text: u32,
    pub dim: u32,
    /// Title bars, top and bottom, focused and not.
    pub title: (u32, u32),
    pub title_idle: (u32, u32),
    pub title_text: u32,
    pub title_text_idle: u32,
    pub menu: u32,
    /// Behind a window's content until it draws.
    pub content: u32,
    pub close: u32,
    pub icons: [u32; 6],
    pub wall: Wall,
}

impl Theme {
    /// The words on an accent-coloured button.
    pub fn on_accent(&self) -> u32 {
        let a = self.accent;
        let bright = (a >> 16 & 0xff) * 3 + (a >> 8 & 0xff) * 6 + (a & 0xff);
        if bright > 1650 {
            0x10_12_18
        } else {
            0xff_ff_ff
        }
    }
}

pub enum Wall {
    /// A diagonal gradient with two soft glows and, optionally, a faint
    /// ribbon of light.
    Glow {
        from: u32,
        to: u32,
        glows: [(f32, f32, f32, u32, f32); 2],
        ribbon: bool,
    },
    /// A pixel-art sunset over mountains and a lake.
    Pixel,
}

// Sweetie 16, a well-loved 16-colour pixel-art palette.
pub const P_INK: u32 = 0x1a1c2c;
pub const P_PLUM: u32 = 0x5d275d;
pub const P_RED: u32 = 0xb13e53;
pub const P_ORANGE: u32 = 0xef7d57;
pub const P_YELLOW: u32 = 0xffcd75;
pub const P_LIME: u32 = 0xa7f070;
pub const P_GREEN: u32 = 0x38b764;
pub const P_TEAL: u32 = 0x257179;
pub const P_NAVY: u32 = 0x29366f;
pub const P_BLUE: u32 = 0x3b5dc9;
pub const P_SKY: u32 = 0x41a6f6;
pub const P_CYAN: u32 = 0x73eff7;
pub const P_WHITE: u32 = 0xf4f4f4;
pub const P_SILVER: u32 = 0x94b0c2;
pub const P_SLATE: u32 = 0x566c86;
pub const P_DUSK: u32 = 0x333c57;

pub static THEMES: [Theme; 7] = [
    Theme {
        id: "pixel",
        name: "Pixel",
        pixel: true,
        radius: 0,
        accent: P_SKY,
        panel: P_DUSK,
        panel_alpha: 255,
        text: P_WHITE,
        dim: P_SILVER,
        title: (P_BLUE, P_NAVY),
        title_idle: (P_SLATE, P_DUSK),
        title_text: P_WHITE,
        title_text_idle: P_SILVER,
        menu: P_DUSK,
        content: P_INK,
        close: P_RED,
        icons: [P_ORANGE, P_GREEN, P_BLUE, P_RED, P_PLUM, P_TEAL],
        wall: Wall::Pixel,
    },
    Theme {
        id: "segos",
        name: "SegOS",
        pixel: false,
        radius: 9,
        accent: 0x3d_ae_e9,
        panel: 0x1b_1e_24,
        panel_alpha: 238,
        text: 0xf0_f2_f5,
        dim: 0x9a_a0_a8,
        title: (0x2f_34_3f, 0x29_2d_37),
        title_idle: (0x25_29_31, 0x22_25_2c),
        title_text: 0xe8_ea_ee,
        title_text_idle: 0x9a_a0_a8,
        menu: 0x23_27_2f,
        content: 0x20_23_29,
        close: 0xe8_4a_5f,
        icons: [
            0x3d_ae_e9, 0x9b_59_b6, 0x27_ae_60, 0xe6_7e_22, 0xe7_4c_3c, 0x16_a0_85,
        ],
        wall: Wall::Glow {
            from: 0x0e_15_2e,
            to: 0x16_0f_2a,
            glows: [
                (0.78, 0.22, 0.55, 0x5a_3c_c8, 0.55),
                (0.15, 0.85, 0.50, 0x1f_8f_d6, 0.45),
            ],
            ribbon: true,
        },
    },
    Theme {
        id: "ubuntu",
        name: "Ubuntu",
        pixel: false,
        radius: 12,
        accent: 0xe9_54_20,
        panel: 0x1d_1d_1d,
        panel_alpha: 245,
        text: 0xf7_f7_f7,
        dim: 0xa8_a8_a8,
        title: (0x36_36_36, 0x30_30_30),
        title_idle: (0x2c_2c_2c, 0x28_28_28),
        title_text: 0xf7_f7_f7,
        title_text_idle: 0x9a_9a_9a,
        menu: 0x2c_2c_2c,
        content: 0x24_24_24,
        close: 0xe9_54_20,
        icons: [
            0xe9_54_20, 0x77_21_6f, 0x0e_84_20, 0x19_b6_ee, 0xc7_16_2b, 0xf9_9b_11,
        ],
        wall: Wall::Glow {
            from: 0x2c_00_1e,
            to: 0x3a_0b_2e,
            glows: [
                (0.80, 0.78, 0.60, 0xe9_54_20, 0.55),
                (0.18, 0.20, 0.55, 0x77_21_6f, 0.60),
            ],
            ribbon: false,
        },
    },
    Theme {
        id: "fedora",
        name: "Fedora",
        pixel: false,
        radius: 12,
        accent: 0x35_84_e4,
        panel: 0x1e_1e_1e,
        panel_alpha: 245,
        text: 0xff_ff_ff,
        dim: 0x9a_9a_9a,
        title: (0x30_30_30, 0x2a_2a_2a),
        title_idle: (0x26_26_26, 0x24_24_24),
        title_text: 0xff_ff_ff,
        title_text_idle: 0x91_91_91,
        menu: 0x2a_2a_2a,
        content: 0x24_24_24,
        close: 0xe0_1b_24,
        icons: [
            0x35_84_e4, 0x51_a2_da, 0x2e_c2_7e, 0xf6_d3_2d, 0xe0_1b_24, 0x91_41_ac,
        ],
        wall: Wall::Glow {
            from: 0x07_14_2e,
            to: 0x0d_22_4a,
            glows: [
                (0.70, 0.30, 0.65, 0x3c_6e_b4, 0.65),
                (0.20, 0.80, 0.50, 0x51_a2_da, 0.35),
            ],
            ribbon: true,
        },
    },
    Theme {
        id: "mint",
        name: "Mint",
        pixel: false,
        radius: 6,
        accent: 0x35_a8_54,
        panel: 0x2f_2f_2f,
        panel_alpha: 245,
        text: 0xf2_f2_f2,
        dim: 0xa3_a3_a3,
        title: (0x3a_3a_3a, 0x34_34_34),
        title_idle: (0x30_30_30, 0x2d_2d_2d),
        title_text: 0xf2_f2_f2,
        title_text_idle: 0x96_96_96,
        menu: 0x33_33_33,
        content: 0x2a_2a_2a,
        close: 0xe8_4a_4a,
        icons: [
            0x35_a8_54, 0x8f_a8_76, 0x2c_9f_c9, 0xd0_8f_2b, 0xb5_4d_4d, 0x6e_8b_3d,
        ],
        wall: Wall::Glow {
            from: 0x15_1d_18,
            to: 0x1f_2a_22,
            glows: [
                (0.75, 0.30, 0.60, 0x35_a8_54, 0.45),
                (0.20, 0.85, 0.55, 0x8f_a8_76, 0.35),
            ],
            ribbon: false,
        },
    },
    Theme {
        id: "arch",
        name: "Arch",
        pixel: false,
        radius: 4,
        accent: 0x17_93_d1,
        panel: 0x0f_14_18,
        panel_alpha: 250,
        text: 0xe6_ee_f2,
        dim: 0x8a_9a_a6,
        title: (0x22_28_2f, 0x1c_21_27),
        title_idle: (0x18_1d_22, 0x16_1a_1f),
        title_text: 0xe6_ee_f2,
        title_text_idle: 0x7a_8a_96,
        menu: 0x16_1b_21,
        content: 0x12_16_1b,
        close: 0xd6_3c_3c,
        icons: [
            0x17_93_d1, 0x33_67_8c, 0x5f_b3_d9, 0x2a_a1_98, 0x6c_71_c4, 0x26_8b_d2,
        ],
        wall: Wall::Glow {
            from: 0x05_07_0a,
            to: 0x0b_0f_14,
            glows: [
                (0.50, 0.45, 0.45, 0x17_93_d1, 0.40),
                (0.90, 0.95, 0.50, 0x0f_4c_6e, 0.40),
            ],
            ribbon: true,
        },
    },
    Theme {
        id: "debian",
        name: "Debian",
        pixel: false,
        radius: 8,
        accent: 0xd7_0a_53,
        panel: 0x20_20_20,
        panel_alpha: 245,
        text: 0xf5_f5_f5,
        dim: 0xa0_a0_a0,
        title: (0x34_34_34, 0x2d_2d_2d),
        title_idle: (0x2a_2a_2a, 0x27_27_27),
        title_text: 0xf5_f5_f5,
        title_text_idle: 0x95_95_95,
        menu: 0x2b_2b_2b,
        content: 0x25_25_25,
        close: 0xd7_0a_53,
        icons: [
            0xd7_0a_53, 0xa8_0d_46, 0x5e_5e_5e, 0x3d_7e_c8, 0x2a_9d_8f, 0xe9_96_3e,
        ],
        wall: Wall::Glow {
            from: 0x14_10_14,
            to: 0x1c_12_18,
            glows: [
                (0.72, 0.35, 0.55, 0xd7_0a_53, 0.45),
                (0.15, 0.80, 0.45, 0x5a_1a_3a, 0.50),
            ],
            ribbon: false,
        },
    },
];

pub fn by_id(id: &str) -> Option<&'static Theme> {
    THEMES.iter().find(|t| t.id.eq_ignore_ascii_case(id.trim()))
}

/// The user's own choice, which wins over the system's in [`FILE`].
fn own_file() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(std::path::Path::new(&home).join(".config/segdesk/theme"))
}

/// The saved choice, or Pixel.
pub fn saved() -> &'static Theme {
    std::env::var("SEGDESK_THEME")
        .ok()
        .or_else(|| std::fs::read_to_string(own_file()?).ok())
        .or_else(|| std::fs::read_to_string(FILE).ok())
        .and_then(|s| by_id(&s))
        .unwrap_or(&THEMES[0])
}

/// Saves the choice: root's is the system's, a user's their own.
pub fn save(t: &Theme) -> std::io::Result<()> {
    let own = own_file().filter(|_| segauth::caller() != 0);
    let file = own.unwrap_or_else(|| FILE.into());
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, format!("{}\n", t.id))
}

/// Minutes the local time is ahead of UTC.
pub fn offset() -> i64 {
    let own = own_file().map(|f| f.with_file_name("timezone"));
    [own, Some("/etc/segdesk/timezone".into())]
        .into_iter()
        .flatten()
        .find_map(|f| std::fs::read_to_string(f).ok()?.trim().parse().ok())
        .unwrap_or(0)
}

pub fn save_offset(minutes: i64) -> std::io::Result<()> {
    let own = own_file().filter(|_| segauth::caller() != 0);
    let file = own
        .unwrap_or_else(|| FILE.into())
        .with_file_name("timezone");
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, format!("{minutes}\n"))
}

/// The theme after `t`, for the launcher's button.
pub fn next(t: &Theme) -> &'static Theme {
    let i = THEMES.iter().position(|x| x.id == t.id).unwrap_or(0);
    &THEMES[(i + 1) % THEMES.len()]
}

/// When the saved choices (the user's, the system's) last changed.
pub type Stamp = [Option<std::time::SystemTime>; 2];

pub fn stamp() -> Stamp {
    [own_file(), Some(FILE.into())].map(|f| std::fs::metadata(f?).ok()?.modified().ok())
}

pub fn wallpaper(t: &Theme, w: i32, h: i32) -> Vec<u32> {
    match &t.wall {
        Wall::Glow {
            from,
            to,
            glows,
            ribbon,
        } => glow(w, h, *from, *to, glows, *ribbon),
        Wall::Pixel => pixel_scene(w, h),
    }
}

fn glow(
    w: i32,
    h: i32,
    from: u32,
    to: u32,
    glows: &[(f32, f32, f32, u32, f32); 2],
    ribbon: bool,
) -> Vec<u32> {
    let mut px = vec![0u32; (w * h).max(0) as usize];
    let (wf, hf) = (w as f32, h as f32);
    for y in 0..h {
        for x in 0..w {
            let t = ((x as f32 / wf) * 0.35 + (y as f32 / hf) * 0.65).clamp(0.0, 1.0);
            let base = lerp(from, to, (t * 256.0) as u32);
            let (mut r, mut g, mut b) = (
                (base >> 16 & 0xff) as f32,
                (base >> 8 & 0xff) as f32,
                (base & 0xff) as f32,
            );
            for &(cx, cy, rad, col, k) in glows {
                let (cx, cy, rad) = (cx * wf, cy * hf, rad * wf);
                let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt() / rad;
                let f = (1.0 - d).max(0.0);
                let f = f * f * k;
                r += ((col >> 16 & 0xff) as f32 - r) * f;
                g += ((col >> 8 & 0xff) as f32 - g) * f;
                b += ((col & 0xff) as f32 - b) * f;
            }
            if ribbon {
                let band = ((x as f32 * 0.6 - y as f32) / hf * 3.0 + 0.4)
                    .sin()
                    .max(0.0)
                    .powi(12)
                    * 0.10;
                r += (255.0 - r) * band;
                g += (255.0 - g) * band;
                b += (255.0 - b) * band;
            }
            px[(y * w + x) as usize] = rgb((r as u32) << 16 | (g as u32) << 8 | b as u32);
        }
    }
    px
}

/// A small, fixed pseudo-random number for (`x`, `y`).
fn hash(x: i32, y: i32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x9e37_79b1) ^ (y as u32).wrapping_mul(0x85eb_ca77);
    h ^= h >> 15;
    h = h.wrapping_mul(0xc2b2_ae3d);
    h ^ h >> 13
}

/// 4x4 ordered dithering: whether a pixel `t` (0..1) of the way to the
/// next colour takes it.
fn dither(x: i32, y: i32, t: f32) -> bool {
    const BAYER: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    t * 16.0 > BAYER[(y & 3) as usize][(x & 3) as usize] as f32 + 0.5
}

/// The colour of a band of `stops` at `t` (0..1), dithered.
fn banded(stops: &[u32], t: f32, x: i32, y: i32) -> u32 {
    let n = stops.len() - 1;
    let f = t.clamp(0.0, 0.9999) * n as f32;
    let i = f as usize;
    if dither(x, y, f - i as f32) {
        stops[i + 1]
    } else {
        stops[i]
    }
}

/// A mountain ridge's height above the horizon (in scene pixels) at `x`.
fn ridge(x: f32, seed: f32, size: f32) -> f32 {
    let a = (x * 0.021 + seed).sin() * 0.55 + (x * 0.047 + seed * 2.3).sin() * 0.30;
    let b = (x * 0.11 + seed * 5.1).sin() * 0.10 + (x * 0.29 + seed * 1.7).sin() * 0.05;
    ((a + b) * 0.5 + 0.55) * size
}

/// Draws the pixel-art scene at a quarter of the screen's size, then
/// scales it up by whole pixels.
pub fn pixel_scene(w: i32, h: i32) -> Vec<u32> {
    const K: i32 = 4;
    let (lw, lh) = ((w + K - 1) / K, (h + K - 1) / K);
    let mut s = vec![P_INK; (lw * lh).max(0) as usize];
    let horizon = lh * 60 / 100;
    let sky = [P_INK, P_NAVY, P_PLUM, P_RED, P_ORANGE, P_YELLOW];
    let (sun_x, sun_y, sun_r) = (
        lw as f32 * 0.68,
        horizon as f32 - lh as f32 * 0.19,
        lh as f32 * 0.14,
    );
    for y in 0..lh {
        for x in 0..lw {
            let i = (y * lw + x) as usize;
            if y < horizon {
                // Sky, from night at the top to a warm horizon.
                let t = (y as f32 / horizon as f32).powf(1.15);
                s[i] = banded(&sky, t, x, y);
                // Stars in the dark part.
                if t < 0.28 && hash(x, y).is_multiple_of(97) {
                    s[i] = if hash(y, x).is_multiple_of(3) {
                        P_CYAN
                    } else {
                        P_WHITE
                    };
                }
                // The sun, cut by stripes towards its foot.
                let (dx, dy) = (x as f32 + 0.5 - sun_x, y as f32 + 0.5 - sun_y);
                let d = (dx * dx + dy * dy).sqrt();
                if d < sun_r {
                    // Stripes across its lower half, wider towards the foot.
                    let rel = (y as f32 + 0.5 - sun_y) / sun_r;
                    let gap = rel > 0.0 && (y % 5) < (rel * 3.5) as i32;
                    if !gap {
                        s[i] = if d > sun_r - 1.5 { P_ORANGE } else { P_YELLOW };
                    }
                }
            } else {
                // The lake: the sky upside down, darker, with ripples.
                let t = (y - horizon) as f32 / (lh - horizon) as f32;
                s[i] = banded(&[P_RED, P_PLUM, P_NAVY, P_INK], t, x, y);
                let dx = (x as f32 - sun_x).abs();
                let wid = sun_r * (1.0 - t * 0.6);
                if dx < wid && (y + (x / 7)) % 3 == 0 && !hash(x / 3, y).is_multiple_of(4) {
                    s[i] = if dx < wid * 0.5 { P_YELLOW } else { P_ORANGE };
                } else if hash(x / 5, y).is_multiple_of(61) && y % 2 == 0 {
                    s[i] = P_SLATE;
                }
            }
        }
    }
    // Clouds: rows of overlapping lumps, lit from below.
    let clouds = [
        (0.18, 0.20, 1.0),
        (0.42, 0.12, 0.7),
        (0.86, 0.30, 0.85),
        (0.08, 0.40, 0.6),
    ];
    for &(cx, cy, size) in &clouds {
        let (cx, cy) = (cx * lw as f32, cy * lh as f32);
        let r = lh as f32 * 0.035 * size;
        let lumps = [
            (-2.6, 0.5, 0.8),
            (-1.2, -0.3, 1.1),
            (0.3, -0.6, 1.3),
            (1.8, -0.1, 1.0),
            (3.0, 0.5, 0.7),
        ];
        for y in (cy - r * 2.5) as i32..(cy + r * 1.5) as i32 {
            for x in (cx - r * 4.5) as i32..(cx + r * 4.5) as i32 {
                if x < 0 || y < 0 || x >= lw || y >= horizon {
                    continue;
                }
                let inside = |px: f32, py: f32| {
                    py < cy + r * 0.9
                        && lumps.iter().any(|&(lx, ly, lr)| {
                            let (dx, dy) = (px - (cx + lx * r), py - (cy + ly * r));
                            dx * dx + dy * dy < (lr * r) * (lr * r)
                        })
                };
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                if inside(fx, fy) {
                    let col = if !inside(fx, fy + 2.0) {
                        P_ORANGE
                    } else if !inside(fx, fy - 1.5) {
                        P_WHITE
                    } else {
                        P_YELLOW
                    };
                    s[(y * lw + x) as usize] = if cy / (lh as f32) < 0.2 && col == P_YELLOW {
                        P_RED
                    } else {
                        col
                    };
                }
            }
        }
    }
    // Mountains: a far range and a near one, lit on their left slopes.
    let ranges = [
        (1.3, lh as f32 * 0.20, P_PLUM, P_RED),
        (4.2, lh as f32 * 0.11, P_DUSK, P_SLATE),
    ];
    for &(seed, size, body, lit) in &ranges {
        for x in 0..lw {
            let top = horizon - ridge(x as f32, seed, size) as i32;
            let slope = ridge(x as f32 + 1.0, seed, size) - ridge(x as f32, seed, size);
            for y in top.max(0)..horizon {
                let i = (y * lw + x) as usize;
                s[i] = if slope > 0.12 && y - top < 2 + (slope * 6.0) as i32 {
                    lit
                } else {
                    body
                };
                // Their reflection in the lake.
                let ry = 2 * horizon - y - 1;
                if ry < lh && (ry + x / 11) % 4 != 0 {
                    s[(ry * lw + x) as usize] = body;
                }
            }
        }
    }
    // The near shore: a grassy bank with pine trees.
    let shore = |x: i32| -> i32 {
        let f = x as f32;
        lh - (lh as f32 * (0.10 + 0.05 * (f * 0.03).sin() + 0.02 * (f * 0.11 + 1.0).sin())) as i32
    };
    for x in 0..lw {
        let top = shore(x);
        for y in top.max(0)..lh {
            s[(y * lw + x) as usize] = if y == top {
                P_LIME
            } else if y < top + 3 {
                P_GREEN
            } else if dither(x, y, ((y - top) as f32 / 12.0).min(1.0)) {
                P_INK
            } else {
                P_TEAL
            };
        }
    }
    let trees = [0.04, 0.09, 0.13, 0.29, 0.33, 0.78, 0.83, 0.90, 0.95];
    for (n, &tx) in trees.iter().enumerate() {
        let x0 = (tx * lw as f32) as i32;
        let height = lh / 9 + (hash(n as i32, 7) % (lh as u32 / 14 + 1)) as i32;
        let base = shore(x0) + 2;
        for dy in 0..height {
            let y = base - dy;
            let half = ((height - dy) as f32 * 0.32) as i32 + if dy % 6 < 2 { 1 } else { 0 };
            for dx in -half..=half {
                let x = x0 + dx;
                if x >= 0 && x < lw && y >= 0 && y < lh && dy > 2 {
                    s[(y * lw + x) as usize] = if dx < 0 && dx > -half {
                        P_GREEN
                    } else {
                        P_TEAL
                    };
                }
            }
            if dy <= 3 && y >= 0 && y < lh {
                s[(y * lw + x0) as usize] = P_PLUM;
            }
        }
    }
    // Scale up.
    let mut px = vec![0u32; (w * h).max(0) as usize];
    for y in 0..h {
        let row = &s[((y / K) * lw) as usize..((y / K) * lw + lw) as usize];
        for x in 0..w {
            px[(y * w + x) as usize] = rgb(row[(x / K) as usize]);
        }
    }
    px
}

/// `segos-theme [list | NAME | next]`: shows or changes the desktop's
/// theme.
pub fn main(args: &[String]) {
    let current = saved();
    match args.get(1).map(String::as_str) {
        None | Some("status") => println!("{}", current.id),
        Some("list") => {
            for t in &THEMES {
                let mark = if t.id == current.id { "*" } else { " " };
                println!("{mark} {:<8} {}", t.id, t.name);
            }
        }
        Some(name) => {
            let t = if name == "next" {
                Some(next(current))
            } else {
                by_id(name)
            };
            let Some(t) = t else {
                eprintln!("segos-theme: no theme {name:?}; `segos-theme list` shows them");
                std::process::exit(2);
            };
            if let Err(e) = save(t) {
                eprintln!("segos-theme: cannot save it: {e}");
                std::process::exit(1);
            }
            println!("theme: {}", t.name);
        }
    }
}
