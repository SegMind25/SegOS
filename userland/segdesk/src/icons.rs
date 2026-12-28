//! Small pictures for programs and files, drawn from lines and boxes.
//! The pixel theme draws the same ones at half the size and without soft
//! edges, then doubles each pixel.

use crate::gfx::{Canvas, Rect, rgb};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Icon {
    Terminal,
    Folder,
    Edit,
    Settings,
    Monitor,
    Calculator,
    Image,
    Globe,
    Update,
    Install,
    File,
    Home,
    Disk,
    Trash,
    Music,
    Download,
    Back,
    Forward,
    Up,
    Plus,
    Minus,
    Reload,
    Search,
    Moon,
    Power,
    Leave,
    Palette,
    Sound,
    Network,
    User,
    Info,
    Clock,
    Save,
    Cut,
    Copy,
    Paste,
    Rotate,
    Fit,
    Wifi,
    Bluetooth,
    Sun,
    Muted,
    Mic,
    MicOff,
    Keyboard,
    Lock,
    Bell,
    Camera,
    Archive,
    Store,
    Cross,
    Grid,
    List,
    Split,
    Panel,
    Eject,
}

/// The icon of a program: by its launcher name or its app id.
pub fn of_app(name: &str) -> Option<Icon> {
    let n = name.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|w| n.contains(w));
    Some(if has(&["update"]) {
        Icon::Update
    } else if has(&["terminal", "segterm"]) {
        Icon::Terminal
    } else if has(&["file"]) {
        Icon::Folder
    } else if has(&["editor", "segedit"]) {
        Icon::Edit
    } else if has(&["settings"]) {
        Icon::Settings
    } else if has(&["monitor"]) {
        Icon::Monitor
    } else if has(&["calc"]) {
        Icon::Calculator
    } else if has(&["image", "segview"]) {
        Icon::Image
    } else if has(&["firefox", "browser"]) {
        Icon::Globe
    } else if has(&["network"]) {
        Icon::Wifi
    } else if has(&["archive", "segarchive"]) {
        Icon::Archive
    } else if has(&["get programs", "segstore"]) {
        Icon::Store
    } else if has(&["install"]) {
        Icon::Install
    } else {
        return None;
    })
}

/// Draws `icon` in `ink`, `size` pixels square, centred on (`cx`, `cy`).
pub fn draw(cv: &mut Canvas, pixel: bool, icon: Icon, cx: i32, cy: i32, size: i32, ink: u32) {
    if !pixel {
        let mut p = Pen {
            cv,
            x: cx as f32 - size as f32 / 2.0,
            y: cy as f32 - size as f32 / 2.0,
            k: size as f32 / 24.0,
            ink: rgb(ink),
        };
        shape(&mut p, icon);
        return;
    }
    // The small signs in dots of one pixel, or they are only blots.
    let dot = if size < 24 { 1 } else { 2 };
    let n = (size / dot).max(8);
    let mut px = vec![0u32; (n * n) as usize];
    let mut small = Canvas::new(n, n, &mut px);
    let mut p = Pen {
        cv: &mut small,
        x: 0.0,
        y: 0.0,
        k: n as f32 / 24.0,
        ink: rgb(0xffffff),
    };
    shape(&mut p, icon);
    for y in 0..n {
        for x in 0..n {
            if px[(y * n + x) as usize] >> 24 > 120 {
                let (x, y) = (dot * x - n * dot / 2, dot * y - n * dot / 2);
                cv.fill(Rect::new(cx + x, cy + y, dot, dot), rgb(ink));
            }
        }
    }
}

/// Draws on a 24 x 24 grid.
struct Pen<'a, 'b> {
    cv: &'a mut Canvas<'b>,
    x: f32,
    y: f32,
    k: f32,
    ink: u32,
}

impl Pen<'_, '_> {
    /// Lines through `pts` (x, y, x, y, ...).
    fn path(&mut self, pts: &[i32]) {
        for p in pts.windows(4).step_by(2) {
            let at = |i: usize, o: f32| o + p[i] as f32 * self.k;
            let w = (2.0 * self.k).max(1.2);
            let (x, y) = (self.x, self.y);
            self.cv
                .line(at(0, x), at(1, y), at(2, x), at(3, y), w, self.ink);
        }
    }
    fn dot(&mut self, x: f32, y: f32, r: f32) {
        let (cx, cy) = (self.x + x * self.k, self.y + y * self.k);
        self.cv.circle(cx, cy, r * self.k, self.ink);
    }
    fn ring(&mut self, x: f32, y: f32, r: f32) {
        self.arc(x, y, r, 0.0, 1.0);
    }
    /// Part of a circle, from turn `from` to `to` (0 is right, clockwise).
    fn arc(&mut self, x: f32, y: f32, r: f32, from: f32, to: f32) {
        let n = 20;
        let at = |i: i32| {
            let a = (from + (to - from) * i as f32 / n as f32) * std::f32::consts::TAU;
            (
                self.x + (x + r * a.cos()) * self.k,
                self.y + (y + r * a.sin()) * self.k,
            )
        };
        let w = (2.0 * self.k).max(1.2);
        let pts: Vec<(f32, f32)> = (0..=n).map(at).collect();
        for p in pts.windows(2) {
            self.cv.line(p[0].0, p[0].1, p[1].0, p[1].1, w, self.ink);
        }
    }
    fn fill(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let r = Rect::new(
            (self.x + x * self.k).round() as i32,
            (self.y + y * self.k).round() as i32,
            ((w * self.k).round() as i32).max(1),
            ((h * self.k).round() as i32).max(1),
        );
        self.cv.fill(r, self.ink);
    }
}

fn shape(p: &mut Pen, icon: Icon) {
    match icon {
        Icon::Terminal => {
            p.path(&[4, 6, 10, 12, 4, 18]);
            p.path(&[12, 18, 20, 18]);
        }
        Icon::Folder => p.path(&[3, 19, 3, 5, 9, 5, 11, 8, 21, 8, 21, 19, 3, 19]),
        Icon::Edit => {
            p.path(&[12, 4, 4, 4, 4, 20, 20, 20, 20, 12]);
            p.path(&[9, 15, 10, 11, 18, 3, 21, 6, 13, 14, 9, 15]);
        }
        Icon::Settings => {
            for (y, x) in [(6, 15.0), (12, 8.0), (18, 16.0)] {
                p.path(&[3, y, 21, y]);
                p.dot(x, y as f32, 3.0);
            }
        }
        Icon::Monitor => p.path(&[2, 13, 7, 13, 10, 5, 14, 19, 17, 11, 22, 11]),
        Icon::Calculator => {
            p.path(&[5, 3, 19, 3, 19, 21, 5, 21, 5, 3]);
            p.path(&[9, 8, 15, 8]);
            for (x, y) in [(9.0, 13.0), (15.0, 13.0), (9.0, 17.0), (15.0, 17.0)] {
                p.dot(x, y, 1.3);
            }
        }
        Icon::Image => {
            p.path(&[3, 4, 21, 4, 21, 20, 3, 20, 3, 4]);
            p.path(&[3, 17, 9, 11, 14, 17, 17, 14, 21, 18]);
            p.dot(15.5, 9.0, 1.8);
        }
        Icon::Globe => {
            p.ring(12.0, 12.0, 9.0);
            p.path(&[3, 12, 21, 12]);
            p.arc(19.0, 12.0, 11.5, 0.35, 0.65);
            p.arc(5.0, 12.0, 11.5, -0.15, 0.15);
        }
        Icon::Update => {
            p.ring(12.0, 12.0, 9.0);
            p.path(&[12, 17, 12, 8]);
            p.path(&[8, 11, 12, 7, 16, 11]);
        }
        Icon::Install | Icon::Download | Icon::Save => {
            p.path(&[12, 3, 12, 14]);
            p.path(&[7, 10, 12, 15, 17, 10]);
            p.path(&[4, 16, 4, 20, 20, 20, 20, 16]);
        }
        Icon::File => {
            p.path(&[6, 3, 14, 3, 19, 8, 19, 21, 6, 21, 6, 3]);
            p.path(&[14, 3, 14, 8, 19, 8]);
        }
        Icon::Home => {
            p.path(&[3, 12, 12, 4, 21, 12]);
            p.path(&[6, 11, 6, 20, 18, 20, 18, 11]);
        }
        Icon::Disk => {
            p.path(&[3, 13, 6, 5, 18, 5, 21, 13, 21, 19, 3, 19, 3, 13, 21, 13]);
            p.dot(17.0, 16.0, 1.2);
        }
        Icon::Trash => {
            p.path(&[4, 6, 20, 6]);
            p.path(&[9, 6, 9, 3, 15, 3, 15, 6]);
            p.path(&[6, 6, 7, 21, 17, 21, 18, 6]);
        }
        Icon::Music => {
            p.path(&[9, 18, 9, 5, 19, 3, 19, 16]);
            p.dot(6.5, 18.0, 2.8);
            p.dot(16.5, 16.0, 2.8);
        }
        Icon::Cross => {
            p.path(&[6, 6, 18, 18]);
            p.path(&[18, 6, 6, 18]);
        }
        Icon::Grid => {
            for (x, y) in [(4, 4), (14, 4), (4, 14), (14, 14)] {
                p.path(&[x, y, x + 6, y, x + 6, y + 6, x, y + 6, x, y]);
            }
        }
        Icon::List => {
            for y in [6, 12, 18] {
                p.path(&[9, y, 21, y]);
                p.dot(4.5, y as f32, 1.6);
            }
        }
        Icon::Split => {
            p.path(&[3, 4, 21, 4, 21, 20, 3, 20, 3, 4]);
            p.path(&[12, 4, 12, 20]);
        }
        Icon::Panel => {
            p.path(&[3, 4, 21, 4, 21, 20, 3, 20, 3, 4]);
            p.path(&[15, 4, 15, 20]);
            p.path(&[17, 8, 19, 8]);
            p.path(&[17, 12, 19, 12]);
        }
        Icon::Eject => {
            p.path(&[5, 14, 12, 6, 19, 14, 5, 14]);
            p.path(&[5, 19, 19, 19]);
        }
        Icon::Back => p.path(&[15, 5, 8, 12, 15, 19]),
        Icon::Forward => p.path(&[9, 5, 16, 12, 9, 19]),
        Icon::Up => {
            p.path(&[12, 20, 12, 5]);
            p.path(&[6, 11, 12, 5, 18, 11]);
        }
        Icon::Plus => {
            p.path(&[12, 5, 12, 19]);
            p.path(&[5, 12, 19, 12]);
        }
        Icon::Minus => p.path(&[5, 12, 19, 12]),
        Icon::Reload | Icon::Rotate => {
            p.arc(12.0, 12.0, 8.0, -0.05, 0.75);
            p.path(&[13, 1, 13, 7, 7, 4]);
        }
        Icon::Search => {
            p.ring(10.0, 10.0, 6.0);
            p.path(&[14, 14, 21, 21]);
        }
        Icon::Moon => {
            p.arc(12.0, 12.0, 8.5, 0.02, 0.73);
            p.arc(17.0, 7.5, 6.5, 0.19, 0.56);
        }
        Icon::Power => {
            p.arc(12.0, 13.0, 8.0, -0.14, 0.64);
            p.path(&[12, 3, 12, 12]);
        }
        Icon::Leave => {
            p.path(&[14, 4, 5, 4, 5, 20, 14, 20]);
            p.path(&[10, 12, 21, 12]);
            p.path(&[17, 8, 21, 12, 17, 16]);
        }
        Icon::Palette => {
            p.ring(12.0, 12.0, 9.0);
            for (x, y) in [(8.0, 10.0), (12.0, 7.5), (16.0, 10.0), (9.0, 15.0)] {
                p.dot(x, y, 1.6);
            }
        }
        Icon::Sound => {
            p.path(&[4, 9, 8, 9, 13, 5, 13, 19, 8, 15, 4, 15, 4, 9]);
            p.arc(13.0, 12.0, 4.0, -0.14, 0.14);
            p.arc(13.0, 12.0, 8.0, -0.14, 0.14);
        }
        Icon::Wifi => {
            p.arc(12.0, 19.0, 14.0, 0.62, 0.88);
            p.arc(12.0, 19.0, 9.0, 0.62, 0.88);
            p.dot(12.0, 18.0, 2.2);
        }
        Icon::Bluetooth => p.path(&[7, 7, 17, 16, 12, 21, 12, 3, 17, 8, 7, 17]),
        Icon::Sun => {
            p.ring(12.0, 12.0, 4.0);
            for q in [
                [12, 2, 12, 4],
                [12, 20, 12, 22],
                [2, 12, 4, 12],
                [20, 12, 22, 12],
                [5, 5, 6, 6],
                [18, 18, 19, 19],
                [5, 19, 6, 18],
                [18, 6, 19, 5],
            ] {
                p.path(&q);
            }
        }
        Icon::Muted => {
            p.path(&[4, 9, 8, 9, 13, 5, 13, 19, 8, 15, 4, 15, 4, 9]);
            p.path(&[16, 9, 22, 15]);
            p.path(&[22, 9, 16, 15]);
        }
        Icon::Mic | Icon::MicOff => {
            p.path(&[
                9, 5, 11, 3, 13, 3, 15, 5, 15, 11, 13, 13, 11, 13, 9, 11, 9, 5,
            ]);
            p.path(&[6, 10, 6, 13, 9, 16, 15, 16, 18, 13, 18, 10]);
            p.path(&[12, 16, 12, 21]);
            p.path(&[8, 21, 16, 21]);
            if icon == Icon::MicOff {
                p.path(&[4, 3, 20, 21]);
            }
        }
        Icon::Keyboard => {
            p.path(&[2, 6, 22, 6, 22, 18, 2, 18, 2, 6]);
            p.path(&[8, 15, 16, 15]);
            for x in [6.0, 10.0, 14.0, 18.0] {
                p.dot(x, 10.5, 1.2);
            }
        }
        Icon::Lock => {
            p.path(&[5, 11, 19, 11, 19, 21, 5, 21, 5, 11]);
            p.path(&[8, 11, 8, 7, 10, 4, 14, 4, 16, 7, 16, 11]);
            p.dot(12.0, 16.0, 1.6);
        }
        Icon::Bell => {
            p.path(&[
                4, 18, 6, 15, 6, 10, 9, 5, 15, 5, 18, 10, 18, 15, 20, 18, 4, 18,
            ]);
            p.path(&[10, 21, 14, 21]);
        }
        Icon::Camera => {
            p.path(&[3, 7, 8, 7, 10, 4, 14, 4, 16, 7, 21, 7, 21, 19, 3, 19, 3, 7]);
            p.ring(12.0, 13.0, 3.6);
        }
        Icon::Archive => {
            p.path(&[4, 4, 20, 4, 20, 9, 4, 9, 4, 4]);
            p.path(&[5, 9, 5, 20, 19, 20, 19, 9]);
            p.path(&[10, 13, 14, 13]);
        }
        Icon::Store => {
            p.path(&[4, 8, 20, 8, 19, 21, 5, 21, 4, 8]);
            p.path(&[8, 11, 8, 6, 10, 3, 14, 3, 16, 6, 16, 11]);
        }
        Icon::Network => {
            p.path(&[9, 3, 15, 3, 15, 8, 9, 8, 9, 3]);
            p.path(&[3, 16, 9, 16, 9, 21, 3, 21, 3, 16]);
            p.path(&[15, 16, 21, 16, 21, 21, 15, 21, 15, 16]);
            p.path(&[12, 8, 12, 12]);
            p.path(&[6, 16, 6, 12, 18, 12, 18, 16]);
        }
        Icon::User => {
            p.ring(12.0, 8.0, 4.0);
            p.arc(12.0, 21.0, 8.0, 0.5, 1.0);
        }
        Icon::Info => {
            p.ring(12.0, 12.0, 9.0);
            p.path(&[12, 11, 12, 17]);
            p.dot(12.0, 7.5, 1.4);
        }
        Icon::Clock => {
            p.ring(12.0, 12.0, 9.0);
            p.path(&[12, 7, 12, 12, 16, 14]);
        }
        Icon::Cut => {
            p.path(&[7, 15, 18, 4]);
            p.path(&[17, 15, 6, 4]);
            p.ring(6.0, 18.0, 2.6);
            p.ring(18.0, 18.0, 2.6);
        }
        Icon::Copy => {
            p.path(&[8, 8, 20, 8, 20, 21, 8, 21, 8, 8]);
            p.path(&[4, 16, 4, 3, 16, 3]);
        }
        Icon::Paste => {
            p.path(&[8, 5, 5, 5, 5, 21, 19, 21, 19, 5, 16, 5]);
            p.fill(8.0, 3.0, 8.0, 4.0);
        }
        Icon::Fit => {
            p.path(&[3, 8, 3, 3, 8, 3]);
            p.path(&[16, 3, 21, 3, 21, 8]);
            p.path(&[21, 16, 21, 21, 16, 21]);
            p.path(&[8, 21, 3, 21, 3, 16]);
        }
    }
}
