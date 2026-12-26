//! Sharp windows on screens that are enlarged: the desktop says by how much
//! a surface is (in 120ths: wp_fractional_scale_v1), it is drawn with that
//! many more pixels, and shown in the size it had (wp_viewporter).

use crate::gfx::dev;
use crate::segterm::Wl;
use crate::wire::{Args, Event};

/// The desktop's two objects for it, 0 where it has none.
#[derive(Default)]
pub struct Sharp {
    asker: u32,
    porter: u32,
}

/// A surface's part.
pub struct Scale {
    asks: u32,
    port: u32,
    /// Pixels of the screen for one of the program's.
    pub k: f32,
}

impl Default for Scale {
    fn default() -> Scale {
        Scale {
            asks: 0,
            port: 0,
            k: 1.0,
        }
    }
}

impl Sharp {
    /// Where the object goes that is made of this global.
    pub fn slot(&mut self, interface: &str) -> Option<&mut u32> {
        match interface {
            "wp_fractional_scale_manager_v1" => Some(&mut self.asker),
            "wp_viewporter" => Some(&mut self.porter),
            _ => None,
        }
    }

    /// (After the objects that were numbered before: the desktop takes them
    /// only in their order.)
    pub fn surface(&self, wl: &mut Wl, surface: u32) -> Scale {
        let mut s = Scale::default();
        if self.asker != 0 && self.porter != 0 {
            (s.asks, s.port) = (wl.id(), wl.id());
            wl.send(Event::new(self.asker, 1).u32(s.asks).u32(surface));
            wl.send(Event::new(self.porter, 1).u32(s.port).u32(surface));
        }
        s
    }
}

impl Scale {
    pub fn is(&self, obj: u32) -> bool {
        obj == self.asks && obj != 0
    }

    /// Whether this was for it; then `k` may be another.
    pub fn event(&mut self, obj: u32, op: u16, a: &mut Args) -> bool {
        let mine = self.is(obj);
        if mine && op == 0 {
            self.k = a.u32().clamp(60, 600) as f32 / 120.0;
        }
        mine
    }

    /// How many pixels a surface of this size has.
    pub fn size(&self, w: i32, h: i32) -> (i32, i32) {
        (dev(w, self.k), dev(h, self.k))
    }

    /// Shows them in the surface's own size. (Before each commit.)
    pub fn show(&self, wl: &mut Wl, w: i32, h: i32) {
        if self.port != 0 {
            wl.send(Event::new(self.port, 2).i32(w).i32(h));
        }
    }

    /// Before the surface goes.
    pub fn drop(&self, wl: &mut Wl) {
        if self.port != 0 {
            wl.send(Event::new(self.port, 0));
            wl.send(Event::new(self.asks, 0));
        }
    }
}
