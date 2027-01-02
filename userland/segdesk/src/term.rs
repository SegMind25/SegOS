//! The terminal emulator's screen: a grid of cells that the bytes a
//! program writes change, as xterm does (the part of it that
//! `TERM=xterm-256color` programs use): cursor movement, erasing,
//! inserting and deleting, scroll regions, colours (16, 256 and true
//! colour), the alternate screen, DEC line drawing, and the replies to
//! status queries. Lines scrolled off the top are kept for scrolling back.

use std::collections::VecDeque;

/// Colours: an RGB value, or one of these.
pub const DEFAULT: u32 = 0xffff_ffff;

pub const BOLD: u8 = 1;
pub const UNDERLINE: u8 = 2;
pub const REVERSE: u8 = 4;
pub const DIM: u8 = 8;
pub const ITALIC: u8 = 16;

/// The 16 named colours (the theme's own), then the 256-colour cube and
/// greys.
pub fn palette(i: u8) -> u32 {
    const BASE: [u32; 16] = [
        0x1b1e24, 0xe05561, 0x8cc265, 0xd8a657, 0x4aa5f0, 0xc162de, 0x42b3c2, 0xd7dae0, 0x5c6370,
        0xff6b76, 0xa5e075, 0xf0c06d, 0x6cc0ff, 0xde84ff, 0x5ed4e3, 0xffffff,
    ];
    match i {
        0..=15 => BASE[i as usize],
        16..=231 => {
            let i = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v as u32 };
            level(i / 36) << 16 | level(i / 6 % 6) << 8 | level(i % 6)
        }
        _ => {
            let g = 8 + 10 * (i as u32 - 232);
            g << 16 | g << 8 | g
        }
    }
}

/// In a line's last cell: its text goes on in the next line.
const WRAPPED: u8 = 0x80;

/// A place in all that was written: the column, and the line, counted from
/// the first that ever was.
pub type Place = (usize, usize);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cell {
    pub ch: char,
    pub fg: u32,
    pub bg: u32,
    pub attr: u8,
}

impl Cell {
    const BLANK: Cell = Cell {
        ch: ' ',
        fg: DEFAULT,
        bg: DEFAULT,
        attr: 0,
    };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    Esc,
    /// ESC followed by an intermediate byte, e.g. `ESC (`.
    EscInter(u8),
    Csi,
    Osc,
    /// ESC inside an OSC string (the start of ST).
    OscEsc,
    /// A string the terminal ignores (DCS, APC, PM, SOS) until ST.
    Ignore,
    IgnoreEsc,
}

#[derive(Clone, Copy)]
struct Saved {
    x: usize,
    y: usize,
    pen: Cell,
    line_drawing: bool,
}

pub struct Term {
    pub cols: usize,
    pub rows: usize,
    grid: Vec<Cell>,
    /// The main screen while the alternate one is shown.
    main: Option<Vec<Cell>>,
    pub x: usize,
    pub y: usize,
    /// A character went into the last column: the next one wraps.
    wrap_next: bool,
    pen: Cell,
    saved: Saved,
    saved_alt: Saved,
    /// The scroll region's first and last rows.
    top: usize,
    bottom: usize,
    tabs: Vec<bool>,
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub cursor_visible: bool,
    pub bracketed_paste: bool,
    autowrap: bool,
    origin: bool,
    insert: bool,
    line_drawing: bool,
    last: char,
    state: State,
    params: Vec<u32>,
    have_param: bool,
    private: u8,
    inter: u8,
    osc: Vec<u8>,
    utf8: u32,
    utf8_left: u8,
    /// A new window title, when a program set one.
    pub title: Option<String>,
    /// Bytes to send back to the program (answers to queries).
    pub reply: Vec<u8>,
    /// Lines that scrolled off the top, the newest last.
    pub history: VecDeque<Vec<Cell>>,
    /// How many lines the history has lost at its beginning.
    gone: usize,
    /// How many lines back the view is scrolled (0: the live screen).
    pub view: usize,
    pub bell: bool,
}

const HISTORY: usize = 2000;

impl Term {
    pub fn new(cols: usize, rows: usize) -> Term {
        let (cols, rows) = (cols.max(2), rows.max(2));
        let start = Saved {
            x: 0,
            y: 0,
            pen: Cell::BLANK,
            line_drawing: false,
        };
        Term {
            cols,
            rows,
            grid: vec![Cell::BLANK; cols * rows],
            main: None,
            x: 0,
            y: 0,
            wrap_next: false,
            pen: Cell::BLANK,
            saved: start,
            saved_alt: start,
            top: 0,
            bottom: rows - 1,
            tabs: (0..cols).map(|c| c % 8 == 0).collect(),
            app_cursor: false,
            app_keypad: false,
            cursor_visible: true,
            bracketed_paste: false,
            autowrap: true,
            origin: false,
            insert: false,
            line_drawing: false,
            last: ' ',
            state: State::Ground,
            params: Vec::new(),
            have_param: false,
            private: 0,
            inter: 0,
            osc: Vec::new(),
            utf8: 0,
            utf8_left: 0,
            title: None,
            reply: Vec::new(),
            history: VecDeque::new(),
            gone: 0,
            view: 0,
            bell: false,
        }
    }

    /// The cell shown at (x, y), with the view scrolled back `view` lines.
    pub fn shown(&self, x: usize, y: usize) -> Cell {
        if y < self.view {
            let line = &self.history[self.history.len() - self.view + y];
            return line.get(x).copied().unwrap_or(Cell::BLANK);
        }
        self.grid[(y - self.view) * self.cols + x]
    }

    /// The line that is shown in row `y`, as `Place` counts them.
    pub fn line_at(&self, y: usize) -> usize {
        self.gone + self.history.len() - self.view + y
    }

    fn cell(&self, (x, line): Place) -> Cell {
        let Some(i) = line.checked_sub(self.gone) else {
            return Cell::BLANK;
        };
        let cell = match self.history.get(i) {
            Some(l) => l.get(x),
            None => {
                let y = i - self.history.len();
                self.grid.get(y * self.cols + x).filter(|_| x < self.cols)
            }
        };
        cell.copied().unwrap_or(Cell::BLANK)
    }

    fn wrapped(&self, line: usize) -> bool {
        self.cell((self.cols - 1, line)).attr & WRAPPED != 0
    }

    /// The text from one place up to another. A line that was too long for
    /// the window is one line again.
    pub fn text(&self, a: Place, b: Place) -> String {
        let mut out = String::new();
        for line in a.1.max(self.gone)..=b.1 {
            let from = if line == a.1 { a.0 } else { 0 };
            let to = if line == b.1 { b.0 } else { self.cols };
            let s: String = (from..to).map(|x| self.cell((x, line)).ch).collect();
            if to == self.cols && self.wrapped(line) {
                out.push_str(&s);
                continue;
            }
            out.push_str(s.trim_end());
            if line != b.1 {
                out.push('\n');
            }
        }
        out
    }

    /// The word at a place: where it begins, and where it has ended.
    pub fn word(&self, at: Place) -> [Place; 2] {
        let part = |p: Place| {
            let c = self.cell(p).ch;
            !c.is_whitespace() && !"\"'`()[]{}<>|;,│".contains(c)
        };
        if !part(at) {
            return [at, (at.0 + 1, at.1)];
        }
        let (mut a, mut b) = (at, at);
        loop {
            let p = match a {
                (0, l) if l > self.gone && self.wrapped(l - 1) => (self.cols - 1, l - 1),
                (0, _) => break,
                (x, l) => (x - 1, l),
            };
            if !part(p) {
                break;
            }
            a = p;
        }
        loop {
            let p = match b {
                (x, l) if x + 1 < self.cols => (x + 1, l),
                (_, l) if self.wrapped(l) => (0, l + 1),
                _ => break,
            };
            if !part(p) {
                break;
            }
            b = p;
        }
        [a, (b.0 + 1, b.1)]
    }

    pub fn scroll_view(&mut self, lines: isize) {
        let v = self.view as isize + lines;
        self.view = v.clamp(0, self.history.len() as isize) as usize;
    }

    /// Text of a screen line (tests).
    #[cfg(test)]
    pub fn line(&self, y: usize) -> String {
        let s: String = self.grid[y * self.cols..(y + 1) * self.cols]
            .iter()
            .map(|c| c.ch)
            .collect();
        s.trim_end().to_string()
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(2), rows.max(2));
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        // Keep the cursor's line on the screen: lines above go to history.
        let shift = (self.y + 1).saturating_sub(rows);
        if self.main.is_none() {
            for y in 0..shift {
                let line = self.grid[y * self.cols..(y + 1) * self.cols].to_vec();
                self.push_history(line);
            }
        }
        let copy = |old: &[Cell], oc: usize, orows: usize, shift: usize| {
            let mut g = vec![Cell::BLANK; cols * rows];
            for y in 0..rows.min(orows.saturating_sub(shift)) {
                for x in 0..cols.min(oc) {
                    g[y * cols + x] = old[(y + shift) * oc + x];
                }
            }
            g
        };
        self.grid = copy(&self.grid, self.cols, self.rows, shift);
        if let Some(m) = &self.main {
            self.main = Some(copy(m, self.cols, self.rows, 0));
        }
        self.cols = cols;
        self.rows = rows;
        self.y -= shift;
        self.x = self.x.min(cols - 1);
        self.y = self.y.min(rows - 1);
        self.top = 0;
        self.bottom = rows - 1;
        self.wrap_next = false;
        self.tabs = (0..cols).map(|c| c % 8 == 0).collect();
        self.view = 0;
    }

    fn push_history(&mut self, mut line: Vec<Cell>) {
        while line.last() == Some(&Cell::BLANK) {
            line.pop();
        }
        if self.history.len() == HISTORY {
            self.history.pop_front();
            self.gone += 1;
        }
        self.history.push_back(line);
    }

    fn blank(&self) -> Cell {
        Cell {
            ch: ' ',
            fg: self.pen.fg,
            bg: self.pen.bg,
            attr: 0,
        }
    }

    fn at(&mut self, x: usize, y: usize) -> &mut Cell {
        &mut self.grid[y * self.cols + x]
    }

    /// Feeds bytes the program wrote.
    pub fn feed(&mut self, data: &[u8]) {
        for &b in data {
            self.byte(b);
        }
    }

    fn byte(&mut self, b: u8) {
        // UTF-8 (only in text; escape sequences are ASCII).
        if self.state == State::Ground || self.state == State::Osc {
            if self.utf8_left > 0 {
                if b & 0xc0 == 0x80 {
                    self.utf8 = self.utf8 << 6 | (b & 0x3f) as u32;
                    self.utf8_left -= 1;
                    if self.utf8_left == 0 {
                        let c = char::from_u32(self.utf8).unwrap_or('\u{fffd}');
                        if self.state == State::Osc {
                            let mut buf = [0; 4];
                            self.osc
                                .extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                        } else {
                            self.print(c);
                        }
                    }
                    return;
                }
                self.utf8_left = 0;
                if self.state == State::Ground {
                    self.print('\u{fffd}');
                }
            }
            if (0xc0..0xf8).contains(&b) {
                let (bits, left) = match b {
                    0xc0..=0xdf => (b & 0x1f, 1),
                    0xe0..=0xef => (b & 0x0f, 2),
                    _ => (b & 0x07, 3),
                };
                self.utf8 = bits as u32;
                self.utf8_left = left;
                return;
            }
            if b >= 0x80 {
                if self.state == State::Ground {
                    self.print('\u{fffd}');
                }
                return;
            }
        }
        match self.state {
            State::Ground => self.ground(b),
            State::Esc => self.esc(b),
            State::EscInter(i) => {
                self.state = State::Ground;
                if i == b'(' {
                    self.line_drawing = b == b'0';
                }
            }
            State::Csi => self.csi_byte(b),
            State::Osc => match b {
                7 => self.osc_end(),
                0x1b => self.state = State::OscEsc,
                _ => {
                    if self.osc.len() < 4096 {
                        self.osc.push(b)
                    }
                }
            },
            State::OscEsc => {
                self.osc_end();
                if b != b'\\' {
                    self.state = State::Esc;
                    self.esc(b);
                }
            }
            State::Ignore => {
                if b == 0x1b {
                    self.state = State::IgnoreEsc;
                } else if b == 7 {
                    self.state = State::Ground;
                }
            }
            State::IgnoreEsc => {
                self.state = if b == b'\\' {
                    State::Ground
                } else {
                    State::Ignore
                }
            }
        }
    }

    fn ground(&mut self, b: u8) {
        match b {
            0x1b => self.state = State::Esc,
            0x20..=0x7e => self.print(b as char),
            _ => self.control(b),
        }
    }

    fn control(&mut self, b: u8) {
        match b {
            7 => self.bell = true,
            8 => {
                if self.x > 0 {
                    self.x -= 1;
                }
                self.wrap_next = false;
            }
            9 => self.tab(1),
            10..=12 => self.linefeed(),
            13 => {
                self.x = 0;
                self.wrap_next = false;
            }
            0x0e | 0x0f => {}
            0x18 | 0x1a => self.state = State::Ground,
            _ => {}
        }
    }

    fn tab(&mut self, n: usize) {
        for _ in 0..n {
            let mut x = self.x + 1;
            while x < self.cols && !self.tabs[x] {
                x += 1;
            }
            self.x = x.min(self.cols - 1);
        }
        self.wrap_next = false;
    }

    fn print(&mut self, mut c: char) {
        if self.line_drawing && ('_'..='~').contains(&c) {
            const DEC: &str = " ◆▒␉␌␍␊°±␤␋┘┐┌└┼⎺⎻─⎼⎽├┤┴┬│≤≥π≠£·";
            c = DEC.chars().nth(c as usize - '_' as usize).unwrap_or(c);
        }
        if self.wrap_next {
            if self.autowrap {
                let (x, y) = (self.cols - 1, self.y);
                self.at(x, y).attr |= WRAPPED;
                self.x = 0;
                self.linefeed();
            }
            self.wrap_next = false;
        }
        if self.insert {
            let row = self.y * self.cols;
            self.grid
                .copy_within(row + self.x..row + self.cols - 1, row + self.x + 1);
        }
        let pen = self.pen;
        *self.at(self.x, self.y) = Cell { ch: c, ..pen };
        self.last = c;
        if self.x + 1 >= self.cols {
            self.wrap_next = true;
        } else {
            self.x += 1;
        }
    }

    fn linefeed(&mut self) {
        if self.y == self.bottom {
            self.scroll_up(1, true);
        } else if self.y + 1 < self.rows {
            self.y += 1;
        }
    }

    fn reverse_index(&mut self) {
        if self.y == self.top {
            self.scroll_down(1);
        } else if self.y > 0 {
            self.y -= 1;
        }
    }

    /// Scrolls the region up `n` lines (blank lines come in at the
    /// bottom); lines leaving the top of the main screen go to history if
    /// `keep`.
    fn scroll_up(&mut self, n: usize, keep: bool) {
        let (top, bottom) = (self.top, self.bottom);
        let n = n.min(bottom - top + 1);
        if keep && top == 0 && self.main.is_none() {
            for y in 0..n {
                let line = self.grid[y * self.cols..(y + 1) * self.cols].to_vec();
                self.push_history(line);
                if self.view > 0 {
                    self.view = (self.view + 1).min(self.history.len());
                }
            }
        }
        let c = self.cols;
        self.grid
            .copy_within((top + n) * c..(bottom + 1) * c, top * c);
        let blank = self.blank();
        self.grid[(bottom + 1 - n) * c..(bottom + 1) * c].fill(blank);
    }

    fn scroll_down(&mut self, n: usize) {
        let (top, bottom) = (self.top, self.bottom);
        let n = n.min(bottom - top + 1);
        let c = self.cols;
        self.grid
            .copy_within(top * c..(bottom + 1 - n) * c, (top + n) * c);
        let blank = self.blank();
        self.grid[top * c..(top + n) * c].fill(blank);
    }

    fn esc(&mut self, b: u8) {
        self.state = State::Ground;
        match b {
            b'[' => {
                self.state = State::Csi;
                self.params.clear();
                self.have_param = false;
                self.private = 0;
                self.inter = 0;
            }
            b']' => {
                self.state = State::Osc;
                self.osc.clear();
            }
            b'P' | b'_' | b'^' | b'X' => self.state = State::Ignore,
            b'(' | b')' | b'*' | b'+' | b'#' | b'%' | b' ' => self.state = State::EscInter(b),
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'D' => self.linefeed(),
            b'E' => {
                self.x = 0;
                self.linefeed();
            }
            b'M' => self.reverse_index(),
            b'H' => self.tabs[self.x] = true,
            b'c' => {
                let (cols, rows) = (self.cols, self.rows);
                let history = std::mem::take(&mut self.history);
                *self = Term::new(cols, rows);
                self.history = history;
            }
            b'=' => self.app_keypad = true,
            b'>' => self.app_keypad = false,
            _ => {}
        }
    }

    fn osc_end(&mut self) {
        self.state = State::Ground;
        let s = String::from_utf8_lossy(&self.osc).into_owned();
        if let Some((code, text)) = s.split_once(';')
            && (code == "0" || code == "2")
        {
            self.title = Some(text.to_string());
        }
    }

    fn csi_byte(&mut self, b: u8) {
        match b {
            b'0'..=b'9' => {
                if !self.have_param {
                    self.params.push(0);
                    self.have_param = true;
                }
                let p = self.params.last_mut().unwrap();
                *p = p.saturating_mul(10).saturating_add((b - b'0') as u32);
            }
            b';' | b':' => {
                if !self.have_param {
                    self.params.push(0);
                }
                self.have_param = false;
            }
            b'<'..=b'?' => self.private = b,
            0x20..=0x2f => self.inter = b,
            0x40..=0x7e => {
                self.state = State::Ground;
                self.csi(b);
            }
            0x1b => self.state = State::Esc,
            0x18 | 0x1a => self.state = State::Ground,
            _ => self.control(b),
        }
    }

    /// Parameter `i`, or `def` if absent or zero.
    fn p(&self, i: usize, def: usize) -> usize {
        match self.params.get(i) {
            Some(&v) if v > 0 => v as usize,
            _ => def,
        }
    }

    fn csi(&mut self, cmd: u8) {
        let (cols, rows) = (self.cols, self.rows);
        if self.private == b'?' {
            match cmd {
                b'h' | b'l' => {
                    let on = cmd == b'h';
                    for i in 0..self.params.len() {
                        self.dec_mode(self.params[i], on);
                    }
                }
                _ => {}
            }
            return;
        }
        if self.private == b'>' {
            if cmd == b'c' {
                self.reply.extend_from_slice(b"\x1b[>1;10;0c");
            }
            return;
        }
        if self.inter != 0 {
            if self.inter == b'!' && cmd == b'p' {
                // DECSTR: a soft reset.
                self.pen = Cell::BLANK;
                self.top = 0;
                self.bottom = rows - 1;
                self.insert = false;
                self.origin = false;
                self.autowrap = true;
                self.cursor_visible = true;
                self.app_cursor = false;
            }
            return;
        }
        self.wrap_next = false;
        match cmd {
            b'A' => self.y = self.y.saturating_sub(self.p(0, 1)).max(self.region_top()),
            b'B' | b'e' => self.y = (self.y + self.p(0, 1)).min(self.region_bottom()),
            b'C' | b'a' => self.x = (self.x + self.p(0, 1)).min(cols - 1),
            b'D' => self.x = self.x.saturating_sub(self.p(0, 1)),
            b'E' => {
                self.y = (self.y + self.p(0, 1)).min(self.region_bottom());
                self.x = 0;
            }
            b'F' => {
                self.y = self.y.saturating_sub(self.p(0, 1)).max(self.region_top());
                self.x = 0;
            }
            b'G' | b'`' => self.x = (self.p(0, 1) - 1).min(cols - 1),
            b'H' | b'f' => {
                let off = if self.origin { self.top } else { 0 };
                self.y =
                    (self.p(0, 1) - 1 + off).min(if self.origin { self.bottom } else { rows - 1 });
                self.x = (self.p(1, 1) - 1).min(cols - 1);
            }
            b'd' => {
                let off = if self.origin { self.top } else { 0 };
                self.y = (self.p(0, 1) - 1 + off).min(rows - 1);
            }
            b'I' => self.tab(self.p(0, 1)),
            b'Z' => {
                for _ in 0..self.p(0, 1) {
                    let mut x = self.x;
                    while x > 0 {
                        x -= 1;
                        if self.tabs[x] {
                            break;
                        }
                    }
                    self.x = x;
                }
            }
            b'J' => {
                let blank = self.blank();
                let at = self.y * cols + self.x;
                let n = self.grid.len();
                match self.params.first().copied().unwrap_or(0) {
                    0 => self.grid[at..n].fill(blank),
                    1 => self.grid[..=at].fill(blank),
                    2 => self.grid.fill(blank),
                    3 => self.history.clear(),
                    _ => {}
                }
            }
            b'K' => {
                let blank = self.blank();
                let row = self.y * cols;
                let x = self.x;
                match self.params.first().copied().unwrap_or(0) {
                    0 => self.grid[row + x..row + cols].fill(blank),
                    1 => self.grid[row..=row + x].fill(blank),
                    2 => self.grid[row..row + cols].fill(blank),
                    _ => {}
                }
            }
            b'L' | b'M' => {
                if (self.top..=self.bottom).contains(&self.y) {
                    let top = self.top;
                    self.top = self.y;
                    let n = self.p(0, 1);
                    if cmd == b'L' {
                        self.scroll_down(n);
                    } else {
                        self.scroll_up(n, false);
                    }
                    self.top = top;
                    self.x = 0;
                }
            }
            b'@' => {
                let n = self.p(0, 1).min(cols - self.x);
                let row = self.y * cols;
                self.grid
                    .copy_within(row + self.x..row + cols - n, row + self.x + n);
                let blank = self.blank();
                self.grid[row + self.x..row + self.x + n].fill(blank);
            }
            b'P' => {
                let n = self.p(0, 1).min(cols - self.x);
                let row = self.y * cols;
                self.grid
                    .copy_within(row + self.x + n..row + cols, row + self.x);
                let blank = self.blank();
                self.grid[row + cols - n..row + cols].fill(blank);
            }
            b'X' => {
                let n = self.p(0, 1).min(cols - self.x);
                let at = self.y * cols + self.x;
                let blank = self.blank();
                self.grid[at..at + n].fill(blank);
            }
            b'S' => self.scroll_up(self.p(0, 1), false),
            b'T' => self.scroll_down(self.p(0, 1)),
            b'b' => {
                for _ in 0..self.p(0, 1).min(cols * rows) {
                    self.print(self.last);
                }
            }
            b'g' => match self.params.first().copied().unwrap_or(0) {
                0 => self.tabs[self.x] = false,
                3 => self.tabs.fill(false),
                _ => {}
            },
            b'h' | b'l' => {
                if self.params.first() == Some(&4) {
                    self.insert = cmd == b'h';
                }
            }
            b'm' => self.sgr(),
            b'n' => match self.params.first() {
                Some(5) => self.reply.extend_from_slice(b"\x1b[0n"),
                Some(6) => {
                    let y = if self.origin {
                        self.y - self.top
                    } else {
                        self.y
                    };
                    let s = format!("\x1b[{};{}R", y + 1, self.x + 1);
                    self.reply.extend_from_slice(s.as_bytes());
                }
                _ => {}
            },
            b'c' => self.reply.extend_from_slice(b"\x1b[?62;22c"),
            b'r' => {
                let top = self.p(0, 1) - 1;
                let bottom = self.p(1, rows) - 1;
                if top < bottom && bottom < rows {
                    self.top = top;
                    self.bottom = bottom;
                    self.x = 0;
                    self.y = if self.origin { top } else { 0 };
                }
            }
            b's' => self.save_cursor(),
            b'u' => self.restore_cursor(),
            _ => {}
        }
    }

    fn region_top(&self) -> usize {
        if self.y >= self.top { self.top } else { 0 }
    }

    fn region_bottom(&self) -> usize {
        if self.y <= self.bottom {
            self.bottom
        } else {
            self.rows - 1
        }
    }

    fn save_cursor(&mut self) {
        let s = Saved {
            x: self.x,
            y: self.y,
            pen: self.pen,
            line_drawing: self.line_drawing,
        };
        if self.main.is_some() {
            self.saved_alt = s;
        } else {
            self.saved = s;
        }
    }

    fn restore_cursor(&mut self) {
        let s = if self.main.is_some() {
            self.saved_alt
        } else {
            self.saved
        };
        self.x = s.x.min(self.cols - 1);
        self.y = s.y.min(self.rows - 1);
        self.pen = s.pen;
        self.line_drawing = s.line_drawing;
        self.wrap_next = false;
    }

    fn dec_mode(&mut self, mode: u32, on: bool) {
        match mode {
            1 => self.app_cursor = on,
            6 => {
                self.origin = on;
                self.x = 0;
                self.y = if on { self.top } else { 0 };
            }
            7 => self.autowrap = on,
            25 => self.cursor_visible = on,
            2004 => self.bracketed_paste = on,
            47 | 1047 | 1049 => {
                if on && self.main.is_none() {
                    if mode == 1049 {
                        self.save_cursor();
                    }
                    let alt = vec![Cell::BLANK; self.cols * self.rows];
                    self.main = Some(std::mem::replace(&mut self.grid, alt));
                    self.view = 0;
                } else if !on && let Some(m) = self.main.take() {
                    self.grid = m;
                    if mode == 1049 {
                        self.restore_cursor();
                    }
                }
            }
            1048 => {
                if on {
                    self.save_cursor()
                } else {
                    self.restore_cursor()
                }
            }
            _ => {}
        }
    }

    fn sgr(&mut self) {
        if self.params.is_empty() {
            self.params.push(0);
        }
        let p = std::mem::take(&mut self.params);
        let mut i = 0;
        while i < p.len() {
            let v = p[i];
            match v {
                0 => self.pen = Cell::BLANK,
                1 => self.pen.attr |= BOLD,
                2 => self.pen.attr |= DIM,
                3 => self.pen.attr |= ITALIC,
                4 => self.pen.attr |= UNDERLINE,
                7 => self.pen.attr |= REVERSE,
                21 | 22 => self.pen.attr &= !(BOLD | DIM),
                23 => self.pen.attr &= !ITALIC,
                24 => self.pen.attr &= !UNDERLINE,
                27 => self.pen.attr &= !REVERSE,
                30..=37 => self.pen.fg = palette((v - 30) as u8),
                39 => self.pen.fg = DEFAULT,
                40..=47 => self.pen.bg = palette((v - 40) as u8),
                49 => self.pen.bg = DEFAULT,
                90..=97 => self.pen.fg = palette((v - 90 + 8) as u8),
                100..=107 => self.pen.bg = palette((v - 100 + 8) as u8),
                38 | 48 => {
                    let color = match p.get(i + 1) {
                        Some(5) => {
                            i += 2;
                            p.get(i).map(|&n| palette(n as u8))
                        }
                        Some(2) => {
                            i += 4;
                            let c = |k: usize| p.get(i + k - 3).copied().unwrap_or(0).min(255);
                            Some(c(1) << 16 | c(2) << 8 | c(3))
                        }
                        _ => None,
                    };
                    if let Some(c) = color {
                        if v == 38 {
                            self.pen.fg = c;
                        } else {
                            self.pen.bg = c;
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
        self.params = p;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_wraps_and_scrolls() {
        let mut t = Term::new(5, 3);
        t.feed(b"abcdefg\r\nxy\r\nz\r\nw");
        assert_eq!(t.line(0), "xy");
        assert_eq!(t.line(1), "z");
        assert_eq!(t.line(2), "w");
        assert_eq!(t.history.len(), 2);
        assert_eq!((t.x, t.y), (1, 2));
    }

    #[test]
    fn text_is_taken_as_it_was_written() {
        let mut t = Term::new(5, 3);
        t.feed(b"abcdefg h\r\nxy\r\nz\r\nw");
        // Lines: "abcde" "fg h" "xy" "z" "w"; the first two are one.
        assert_eq!(t.text((0, 0), (5, 4)), "abcdefg h\nxy\nz\nw");
        assert_eq!(t.text((1, 0), (2, 1)), "bcdefg");
        assert_eq!(t.word((3, 0)), [(0, 0), (2, 1)]);
        assert_eq!(t.word((0, 1)), [(0, 0), (2, 1)]);
        // What comes later does not change which lines these are.
        let first = t.line_at(0);
        let was = t.text((0, first), (5, first));
        t.feed(b"\r\nmore\r\nmore");
        assert_eq!(t.text((0, first), (5, first)), was);
        t.scroll_view(2);
        assert_eq!(t.line_at(0), first);
        // Nor does the history's end.
        for _ in 0..HISTORY + 10 {
            t.feed(b"\r\nq");
        }
        assert_eq!(t.history.len(), HISTORY);
        assert_eq!(t.text((0, 0), (5, 1)), "");
        t.view = 0;
        assert_eq!(t.text((0, t.line_at(1)), (5, t.line_at(2))), "q\nq");
    }

    #[test]
    fn cursor_and_erase() {
        let mut t = Term::new(10, 4);
        t.feed(b"hello\x1b[2;3Hxx\x1b[1;2H\x1b[K\x1b[3;1Hline\x1b[2D\x1b[1P");
        assert_eq!(t.line(0), "h");
        assert_eq!(t.line(1), "  xx");
        assert_eq!(t.line(2), "lie");
        t.feed(b"\x1b[2J");
        assert_eq!(t.line(1), "");
    }

    #[test]
    fn colours_and_queries() {
        let mut t = Term::new(10, 4);
        t.feed(b"\x1b[1;31mR\x1b[38;5;196mS\x1b[48;2;1;2;3mT\x1b[0mU");
        assert_eq!(t.grid[0].fg, palette(1));
        assert_eq!(t.grid[0].attr, BOLD);
        assert_eq!(t.grid[1].fg, palette(196));
        assert_eq!(t.grid[2].bg, 0x010203);
        assert_eq!(t.grid[3].fg, DEFAULT);
        t.feed(b"\x1b[6n\x1b[c");
        assert_eq!(t.reply, b"\x1b[1;5R\x1b[?62;22c");
    }

    #[test]
    fn regions_alt_screen_and_title() {
        let mut t = Term::new(6, 4);
        t.feed(b"1\r\n2\r\n3\r\n4");
        t.feed(b"\x1b[2;3r\x1b[3;1H\n");
        assert_eq!(t.line(0), "1");
        assert_eq!(t.line(1), "3");
        assert_eq!(t.line(2), "");
        assert_eq!(t.line(3), "4");
        t.feed(b"\x1b[r\x1b[?1049h\x1b[Halt\x1b]0;my title\x07");
        assert_eq!(t.line(0), "alt");
        assert_eq!(t.title.as_deref(), Some("my title"));
        t.feed(b"\x1b[?1049l");
        assert_eq!(t.line(0), "1");
        t.feed("é\x1b(0qx\x1b(B".as_bytes());
        // DECSTBM homed the cursor, and 1049 restored it there.
        assert_eq!(t.line(0), "é─│");
    }

    #[test]
    fn resize_keeps_the_cursor_line() {
        let mut t = Term::new(8, 6);
        t.feed(b"a\r\nb\r\nc\r\nd\r\ne");
        t.resize(4, 3);
        assert_eq!(t.line(2), "e");
        assert_eq!(t.y, 2);
        assert_eq!(t.history.len(), 2);
    }
}
