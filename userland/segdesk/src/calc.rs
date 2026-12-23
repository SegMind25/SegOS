//! segcalc: the calculator. A whole sum is typed, or clicked, and worked
//! out with the usual order of operations.

use crate::gfx::Rect;
use crate::ui::{self, App, Look, Ui, code};
use std::f64::consts::{E, PI};

/// Works out `s`; None if it is not a sum.
pub fn eval(s: &str) -> Option<f64> {
    let s: Vec<char> = s
        .replace("sqrt", "\u{221a}")
        .replace("pi", "\u{3c0}")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let mut p = Parser { s, at: 0 };
    let v = p.sum()?;
    (p.at == p.s.len() && v.is_finite()).then_some(v)
}

struct Parser {
    s: Vec<char>,
    at: usize,
}

impl Parser {
    fn take(&mut self, of: &[char]) -> Option<char> {
        let c = *self.s.get(self.at).filter(|c| of.contains(c))?;
        self.at += 1;
        Some(c)
    }
    fn sum(&mut self) -> Option<f64> {
        let mut v = self.product()?;
        while let Some(c) = self.take(&['+', '-']) {
            // "200 + 10%" is ten percent more.
            let from = self.at;
            let mut r = self.product()?;
            let alone = self.s[from..self.at - 1]
                .iter()
                .all(|c| c.is_ascii_digit() || *c == '.');
            if self.s[self.at - 1] == '%' && alone {
                r *= v;
            }
            v = if c == '+' { v + r } else { v - r };
        }
        Some(v)
    }
    fn product(&mut self) -> Option<f64> {
        let mut v = self.minus()?;
        loop {
            match self.take(&['*', '/']) {
                Some('*') => v *= self.minus()?,
                Some(_) => v /= self.minus()?,
                // "2(3+4)" multiplies too.
                None if matches!(
                    self.s.get(self.at),
                    Some('(' | '\u{221a}' | '\u{3c0}' | 'e')
                ) =>
                {
                    v *= self.power()?
                }
                None => return Some(v),
            }
        }
    }
    fn minus(&mut self) -> Option<f64> {
        match self.take(&['-', '+']) {
            Some('-') => Some(-self.minus()?),
            Some(_) => self.minus(),
            None => self.power(),
        }
    }
    fn power(&mut self) -> Option<f64> {
        let mut v = self.atom()?;
        while self.take(&['%']).is_some() {
            v /= 100.0;
        }
        if self.take(&['^']).is_some() {
            return Some(v.powf(self.minus()?));
        }
        Some(v)
    }
    fn atom(&mut self) -> Option<f64> {
        match self.take(&['(', '\u{221a}', '\u{3c0}', 'e']) {
            Some('(') => {
                let v = self.sum()?;
                // The last brackets may be left open.
                if self.take(&[')']).is_none() && self.at < self.s.len() {
                    return None;
                }
                Some(v)
            }
            Some('\u{221a}') => Some(self.atom()?.sqrt()),
            Some('e') => Some(E),
            Some(_) => Some(PI),
            None => {
                let from = self.at;
                while self
                    .s
                    .get(self.at)
                    .is_some_and(|c| c.is_ascii_digit() || *c == '.')
                {
                    self.at += 1;
                }
                self.s[from..self.at]
                    .iter()
                    .collect::<String>()
                    .parse()
                    .ok()
            }
        }
    }
}

/// `v` with at most twelve digits.
pub fn show(v: f64) -> String {
    let a = v.abs();
    if a != 0.0 && !(1e-9..1e15).contains(&a) {
        return format!("{v:e}");
    }
    let whole = if a < 1.0 { 1 } else { a.log10() as usize + 1 };
    let s = format!("{v:.*}", 12usize.saturating_sub(whole));
    let s = if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        &s
    };
    if s == "-0" { "0".into() } else { s.into() }
}

#[derive(Default)]
struct Calc {
    sum: String,
    /// The last answer: a digit starts anew, a sign goes on with it.
    done: bool,
    wrong: bool,
    past: Vec<String>,
}

pub fn main(args: &[String]) {
    ui::run("segcalc", args, 340, 470, &mut Calc::default());
}

impl Calc {
    fn push(&mut self, s: &str) {
        self.wrong = false;
        if std::mem::take(&mut self.done) && !s.starts_with(['+', '-', '*', '/', '^', '%']) {
            self.sum.clear();
        }
        if self.sum.len() < 200 {
            self.sum.push_str(s);
        }
    }

    fn equals(&mut self) {
        if self.sum.is_empty() || self.done {
            return;
        }
        match eval(&self.sum) {
            Some(v) => {
                let v = show(v);
                self.past.push(format!("{} = {v}", self.sum));
                self.sum = v;
                self.done = true;
            }
            None => self.wrong = true,
        }
    }

    fn back(&mut self) {
        self.wrong = false;
        self.done = false;
        if self.sum.ends_with("sqrt") {
            self.sum.truncate(self.sum.len() - 4);
        } else {
            self.sum.pop();
        }
    }
}

impl App for Calc {
    fn frame(&mut self, ui: &mut Ui) {
        ui.title = "Calculator".into();
        let t = ui.t;
        ui.fill(Rect::new(0, 0, ui.w, ui.h), ui.bg());
        for k in std::mem::take(&mut ui.keys) {
            match (k.code, k.ch) {
                (code::ENTER | code::KPENTER, _) | (_, Some('=')) => self.equals(),
                (code::BACKSPACE, _) => self.back(),
                (code::ESC | code::DELETE, _) => *self = Calc::default(),
                (_, Some('c')) if k.ctrl => ui.copied = Some(self.sum.clone()),
                (_, Some('v')) if k.ctrl => {
                    let s = ui.pasted.take().unwrap_or_default();
                    self.push(s.trim());
                }
                (_, Some(c)) if c.is_ascii_digit() || "+-*/^%().episqrt".contains(c) => {
                    self.push(c.encode_utf8(&mut [0; 4]))
                }
                _ => {}
            }
        }
        // The last sums, then this one.
        for (i, p) in self.past.iter().rev().take(2).enumerate() {
            let r = Rect::new(16, 34 - 20 * i as i32, ui.w - 32, 20);
            ui.label_right(r, 12, p, t.dim);
        }
        let shown = if self.sum.is_empty() { "0" } else { &self.sum };
        let shown = if self.wrong {
            format!("{shown} ?")
        } else {
            shown.to_string()
        };
        let size = if ui.font.width(&shown, 28) > ui.w - 32 {
            16
        } else {
            28
        };
        let col = if self.wrong { t.close } else { t.text };
        let r = Rect::new(16, 58, ui.w - 32, 44);
        ui.label_right(r, size, &shown, col);

        const KEYS: [[&str; 4]; 6] = [
            ["C", "(", ")", "del"],
            ["sqrt", "^", "%", "/"],
            ["7", "8", "9", "*"],
            ["4", "5", "6", "-"],
            ["1", "2", "3", "+"],
            ["0", ".", "pi", "="],
        ];
        let (top, gap) = (116, 8);
        let bw = (ui.w - 32 - 3 * gap) / 4;
        let bh = (ui.h - top - 16 - 5 * gap) / 6;
        for (y, line) in KEYS.iter().enumerate() {
            for (x, key) in line.iter().enumerate() {
                let r = Rect::new(
                    16 + x as i32 * (bw + gap),
                    top + y as i32 * (bh + gap),
                    bw,
                    bh,
                );
                let digit = key.as_bytes()[0].is_ascii_digit() || *key == ".";
                let look = match *key {
                    "=" => Look::Main,
                    "C" => Look::Danger,
                    _ => Look::Plain,
                };
                let hit = ui.button(r, "", look);
                let ink = if look == Look::Plain && !digit {
                    t.dim
                } else {
                    t.text
                };
                ui.label_centre(r, 16, key, ink);
                if hit {
                    match *key {
                        "=" => self.equals(),
                        "C" => *self = Calc::default(),
                        "del" => self.back(),
                        k => self.push(k),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums() {
        let is = |s: &str, v: &str| assert_eq!(eval(s).map(show).as_deref(), Some(v), "{s}");
        is("1+2*3", "7");
        is("(1+2)*3", "9");
        is("0.1+0.2", "0.3");
        is("-2^2", "-4");
        is("2^-1", "0.5");
        is("2^3^2", "512");
        is("200+10%", "220");
        is("50%", "0.5");
        is("2(3+4", "14");
        is("sqrt(16)+sqrt9", "7");
        is("2pi", "6.28318530718");
        is("1/3", "0.33333333333");
        is("10^20", "1e20");
        is("1000000*1000000", "1000000000000");
        for bad in ["", "1+", "2)", "1..2", "1/0", "abc"] {
            assert_eq!(eval(bad), None, "{bad}");
        }
    }
}
