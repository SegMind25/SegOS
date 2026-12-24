//! A touchpad, made a mouse: one finger moves the pointer, two scroll, a
//! tap is a click (with two fingers the right button, with three the
//! middle one), and a tap that goes on as a touch drags.

use crate::input::{ABS_X, ABS_Y};
use crate::input::{
    Axis, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_TOOLS, BTN_TOUCH, EV_ABS, EV_KEY, EV_REL, Event,
    REL_WHEEL, REL_X, REL_Y, TOOL_FINGER,
};

const EV_SYN: u16 = 0;
const TOOL_FINGERS: [(u16, usize); 5] = [
    (TOOL_FINGER, 1),
    (0x14d, 2),
    (0x14e, 3),
    (0x14f, 4),
    (0x148, 5),
];
/// The longest that a tap takes, and the farthest it goes.
const TAP_MS: i64 = 200;
const TAP_MM: f64 = 1.5;
/// How far two fingers go for a step of a mouse's wheel.
const WHEEL_MM: f64 = 4.0;

pub struct Pad {
    x: Axis,
    y: Axis,
    /// Where the finger is, and where it was in the last report.
    at: (i32, i32),
    last: Option<(i32, i32, i64)>,
    fingers: usize,
    /// The fingers of the last report.
    were: usize,
    /// This touch: when it began, how far it went, its most fingers.
    since: i64,
    moved: f64,
    most: usize,
    /// When the last tap ended.
    tapped: Option<i64>,
    /// This touch follows a tap: it drags, once it moves.
    follows: bool,
    /// The button held down by it, or by pressing the pad.
    held: Option<u16>,
    /// The pad's own button changed in this report.
    press: Option<bool>,
    /// Pixels and wheel steps that were not whole.
    rest: (f64, f64),
    wheel: f64,
}

impl Pad {
    pub fn new(x: Axis, y: Axis) -> Pad {
        Pad {
            x,
            y,
            at: (0, 0),
            last: None,
            fingers: 0,
            were: 0,
            since: 0,
            moved: 0.0,
            most: 0,
            tapped: None,
            follows: false,
            held: None,
            press: None,
            rest: (0.0, 0.0),
            wheel: 0.0,
        }
    }

    /// Takes an event of the pad's; a mouse's come out at the end of each
    /// report.
    pub fn event(&mut self, ev: Event, ms: i64, out: &mut Vec<Event>) {
        match (ev.ty, ev.code) {
            (EV_ABS, ABS_X) => self.at.0 = ev.value,
            (EV_ABS, ABS_Y) => self.at.1 = ev.value,
            (EV_KEY, BTN_LEFT) => self.press = Some(ev.value != 0),
            (EV_KEY, BTN_TOUCH) => {}
            (EV_KEY, k) if k >= BTN_TOOLS => {
                if let Some((_, n)) = TOOL_FINGERS.iter().find(|t| t.0 == k) {
                    if ev.value != 0 {
                        self.fingers = *n;
                    } else if self.fingers == *n {
                        self.fingers = 0;
                    }
                }
            }
            (EV_KEY, _) => out.push(ev),
            (EV_SYN, 0) => self.report(ms, out),
            _ => {}
        }
    }

    fn report(&mut self, ms: i64, out: &mut Vec<Event>) {
        let mut button = |code, down: bool| out.push(Event::new(EV_KEY, code, down as i32));
        if let Some(down) = self.press.take() {
            // Two fingers on it: the right button.
            let code = match self.fingers {
                2 => BTN_RIGHT,
                3 => BTN_MIDDLE,
                _ => BTN_LEFT,
            };
            if let Some(old) = self.held.take() {
                button(old, false);
            }
            if down {
                button(code, true);
                self.held = Some(code);
            }
            // Not a tap any more.
            self.moved = f64::MAX;
        }
        let (now, were) = (self.fingers, self.were);
        self.were = now;
        if were == 0 && now > 0 {
            (self.since, self.moved, self.most) = (ms, 0.0, now);
            self.follows = self.tapped.take().is_some_and(|t| ms - t < TAP_MS);
        }
        self.most = self.most.max(now);
        if now == 0 && were > 0 {
            if self.follows && self.held == Some(BTN_LEFT) && self.moved != f64::MAX {
                self.held = None;
                button(BTN_LEFT, false);
            } else if ms - self.since < TAP_MS && self.moved < TAP_MM {
                let code = match self.most {
                    1 => BTN_LEFT,
                    2 => BTN_RIGHT,
                    _ => BTN_MIDDLE,
                };
                button(code, true);
                button(code, false);
                self.tapped = (code == BTN_LEFT).then_some(ms);
            }
            self.last = None;
            return;
        }
        // Another number of fingers: the place jumps to another finger's.
        if now == 0 || now != were {
            self.last = (now > 0).then_some((self.at.0, self.at.1, ms));
            return;
        }
        let Some((x, y, then)) = self.last.replace((self.at.0, self.at.1, ms)) else {
            return;
        };
        let dx = (self.at.0 - x) as f64 / self.x.per_mm;
        let dy = (self.at.1 - y) as f64 / self.y.per_mm;
        let far = dx.hypot(dy);
        self.moved += far;
        // What a resting finger, or one that taps, does is no motion.
        if self.moved < TAP_MM / 2.0 {
            return;
        }
        if now == 1 || self.held.is_some() {
            if self.follows && self.held.is_none() && self.moved > TAP_MM {
                self.held = Some(BTN_LEFT);
                button(BTN_LEFT, true);
            }
            // Slowly for what is small, farther for what is quick.
            let speed = far / (ms - then).clamp(4, 50) as f64;
            let pixels = 7.0 + (speed * 60.0).min(16.0);
            self.rest.0 += dx * pixels;
            self.rest.1 += dy * pixels;
            for (rest, code) in [(&mut self.rest.0, REL_X), (&mut self.rest.1, REL_Y)] {
                let whole = rest.trunc();
                *rest -= whole;
                if whole != 0.0 {
                    out.push(Event::new(EV_REL, code, whole as i32));
                }
            }
        } else if now == 2 {
            // What is under the fingers goes with them.
            self.wheel += dy / WHEEL_MM;
            let whole = self.wheel.trunc();
            self.wheel -= whole;
            if whole != 0.0 {
                out.push(Event::new(EV_REL, REL_WHEEL, whole as i32));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Hand {
        pad: Pad,
        ms: i64,
        out: Vec<Event>,
    }

    impl Hand {
        fn new() -> Hand {
            let axis = Axis::new(0, 1000, 10);
            Hand {
                pad: Pad::new(axis, axis),
                ms: 1000,
                out: Vec::new(),
            }
        }
        /// A report: the time since the last one, fingers, and the place.
        fn on(&mut self, after: i64, fingers: usize, x: i32, y: i32) {
            self.ms += after;
            let old = self.pad.fingers;
            let mut say = |ty, code, value| {
                let ev = Event::new(ty, code, value);
                self.pad.event(ev, self.ms, &mut self.out);
            };
            for (code, n) in TOOL_FINGERS {
                if n == old && n != fingers {
                    say(EV_KEY, code, 0);
                }
            }
            for (code, n) in TOOL_FINGERS {
                if n == fingers && n != old {
                    say(EV_KEY, code, 1);
                }
            }
            say(EV_ABS, ABS_X, x);
            say(EV_ABS, ABS_Y, y);
            say(EV_SYN, 0, 0);
        }
        fn said(&mut self) -> Vec<(u16, i32)> {
            let all = std::mem::take(&mut self.out);
            all.iter().map(|e| (e.code, e.value)).collect()
        }
    }

    #[test]
    fn moves() {
        let mut h = Hand::new();
        h.on(0, 1, 100, 100);
        h.on(10, 1, 150, 100);
        let said = h.said();
        assert_eq!(said[0].0, REL_X);
        assert!(said[0].1 >= 35, "{said:?}");
        // Another place later is not a motion.
        h.on(500, 0, 150, 100);
        h.on(500, 1, 900, 900);
        assert_eq!(h.said(), []);
    }

    #[test]
    fn taps() {
        for (fingers, button) in [(1, BTN_LEFT), (2, BTN_RIGHT), (3, BTN_MIDDLE)] {
            let mut h = Hand::new();
            h.on(0, fingers, 100, 100);
            h.on(20, fingers, 101, 100);
            h.on(50, 0, 101, 100);
            assert_eq!(h.said(), [(button, 1), (button, 0)]);
        }
        // Too long.
        let mut h = Hand::new();
        h.on(0, 1, 100, 100);
        h.on(400, 0, 100, 100);
        assert_eq!(h.said(), []);
    }

    #[test]
    fn drags() {
        let mut h = Hand::new();
        h.on(0, 1, 100, 100);
        h.on(50, 0, 100, 100);
        h.said();
        h.on(80, 1, 100, 100);
        h.on(10, 1, 200, 100);
        assert_eq!(h.said()[0], (BTN_LEFT, 1));
        h.on(10, 0, 200, 100);
        assert_eq!(h.said(), [(BTN_LEFT, 0)]);
    }

    #[test]
    fn scrolls() {
        let mut h = Hand::new();
        h.on(0, 2, 100, 100);
        for i in 1..=10 {
            h.on(10, 2, 100, 100 + 10 * i);
        }
        let said = h.said();
        assert!(said.iter().all(|s| *s == (REL_WHEEL, 1)), "{said:?}");
        assert_eq!(said.len(), 2);
    }
}
