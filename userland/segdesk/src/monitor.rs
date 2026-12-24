//! segmonitor: the system monitor. How busy the processors, the memory,
//! the disk and the network are, and the programs that run.

use crate::gfx::{Rect, rgba};
use crate::ui::{self, App, Look, Ui, code, size_text};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

const BAR: i32 = 46;
const ROW: i32 = 26;
/// Seconds of history the graphs show.
const PAST: usize = 60;

unsafe extern "C" {
    fn statfs(path: *const std::ffi::c_char, buf: *mut [u64; 15]) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Size and free space of the file system `p` is on.
pub fn disk_space(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let p = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut b = [0u64; 15];
    (unsafe { statfs(p.as_ptr(), &mut b) } == 0).then(|| (b[2] * b[1], b[4] * b[1]))
}

/// An amount of memory, counted as it is sold: 1 GB is 1024 MB.
pub fn ram_text(bytes: u64) -> String {
    let gb = bytes as f64 / (1u64 << 30) as f64;
    match gb {
        g if g < 1.0 => format!("{:.0} MB", g * 1024.0),
        g => format!("{g:.1} GB").replace(".0 GB", " GB"),
    }
}

/// A line of /proc/meminfo, in bytes.
pub fn memory(what: &str) -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            let l = s.lines().find_map(|l| l.strip_prefix(what))?;
            l.trim_start_matches(':')
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
        .map_or(0, |k| k * 1024)
}

/// Busy and all time of the processors together, then of each.
fn cpu_times() -> Vec<(u64, u64)> {
    let s = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    s.lines()
        .take_while(|l| l.starts_with("cpu"))
        .map(|l| {
            let v: Vec<u64> = l
                .split_whitespace()
                .skip(1)
                .filter_map(|x| x.parse().ok())
                .collect();
            let all: u64 = v.iter().take(8).sum();
            let idle = v.get(3).unwrap_or(&0) + v.get(4).unwrap_or(&0);
            (all - idle, all)
        })
        .collect()
}

/// Bytes received and sent by all network devices.
fn net_bytes() -> (u64, u64) {
    let s = std::fs::read_to_string("/proc/net/dev").unwrap_or_default();
    let mut sum = (0, 0);
    for l in s.lines() {
        if let Some((name, rest)) = l.split_once(':')
            && name.trim() != "lo"
        {
            let v: Vec<u64> = rest
                .split_whitespace()
                .filter_map(|x| x.parse().ok())
                .collect();
            sum.0 += v.first().unwrap_or(&0);
            sum.1 += v.get(8).unwrap_or(&0);
        }
    }
    sum
}

struct Proc {
    pid: i32,
    name: String,
    user: String,
    ticks: u64,
    cpu: f32,
    mem: u64,
}

fn processes(users: &[segauth::User]) -> Vec<Proc> {
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        let read = |f: &str| std::fs::read_to_string(e.path().join(f)).unwrap_or_default();
        let stat = read("stat");
        // The name, in brackets, may hold anything.
        let (Some(a), Some(b)) = (stat.find('('), stat.rfind(')')) else {
            continue;
        };
        let v: Vec<&str> = stat[b + 1..].split_whitespace().collect();
        let n = |i: usize| v.get(i).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let status = read("status");
        let field = |k: &str| {
            status
                .lines()
                .find_map(|l| l.strip_prefix(k))
                .and_then(|l| l.split_whitespace().next()?.parse::<u64>().ok())
        };
        let uid = field("Uid:").unwrap_or(0) as u32;
        // A program of several names shows the one it was started by.
        let cmd = read("cmdline");
        let first = cmd.split('\0').next().unwrap_or("");
        let first = first.rsplit('/').next().unwrap_or("");
        let short = &stat[a + 1..b];
        let name = if first.is_empty() { short } else { first };
        out.push(Proc {
            pid,
            name: name.into(),
            user: users
                .iter()
                .find(|u| u.uid == uid)
                .map_or(uid.to_string(), |u| u.name.clone()),
            ticks: n(11) + n(12),
            cpu: 0.0,
            mem: field("VmRSS:").unwrap_or(0) * 1024,
        });
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Name,
    Cpu,
    Memory,
}

struct Monitor {
    graphs: bool,
    last: Option<Instant>,
    times: Vec<(u64, u64)>,
    cores: Vec<f32>,
    cpu: VecDeque<f32>,
    mem: VecDeque<f32>,
    net: VecDeque<(f32, f32)>,
    bytes: (u64, u64),
    procs: Vec<Proc>,
    users: Vec<segauth::User>,
    sort: Sort,
    selected: Option<i32>,
    off: i32,
    ask: Option<(i32, String)>,
    say: Option<String>,
}

pub fn main(args: &[String]) {
    let mut m = Monitor {
        graphs: args.iter().any(|a| a == "--graphs"),
        last: None,
        times: Vec::new(),
        cores: Vec::new(),
        cpu: VecDeque::new(),
        mem: VecDeque::new(),
        net: VecDeque::new(),
        bytes: (0, 0),
        procs: Vec::new(),
        users: segauth::users(""),
        sort: Sort::Cpu,
        selected: None,
        off: 0,
        ask: None,
        say: None,
    };
    if args.iter().any(|a| a == "--snapshot") {
        for _ in 0..3 {
            m.last = None;
            m.look();
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    ui::run("segmonitor", args, 720, 520, &mut m);
}

fn push<T>(q: &mut VecDeque<T>, v: T) {
    if q.len() == PAST {
        q.pop_front();
    }
    q.push_back(v);
}

impl Monitor {
    /// Reads everything again, once a second.
    fn look(&mut self) {
        let gap = self.last.map(|l| l.elapsed());
        if gap.is_some_and(|g| g < Duration::from_millis(950)) {
            return;
        }
        self.last = Some(Instant::now());
        let now = cpu_times();
        let share = |a: &(u64, u64), b: &(u64, u64)| {
            let all = b.1.saturating_sub(a.1).max(1);
            (b.0.saturating_sub(a.0) as f32 / all as f32).min(1.0)
        };
        let shares: Vec<f32> = self
            .times
            .iter()
            .zip(&now)
            .map(|(a, b)| share(a, b))
            .collect();
        // What one processor could have run since the last look.
        let one = match (self.times.get(1), now.get(1)) {
            (Some(a), Some(b)) => b.1.saturating_sub(a.1).max(1),
            _ => u64::MAX,
        };
        self.times = now;
        if let Some((all, each)) = shares.split_first() {
            push(&mut self.cpu, *all);
            self.cores = each.to_vec();
        }
        let total = memory("MemTotal").max(1);
        let used = total.saturating_sub(memory("MemAvailable"));
        push(&mut self.mem, used as f32 / total as f32);
        let bytes = net_bytes();
        if self.bytes != (0, 0) {
            let s = gap.map_or(1.0, |g| g.as_secs_f32()).max(0.1);
            let rate = |a: u64, b: u64| b.saturating_sub(a) as f32 / s;
            let r = (rate(self.bytes.0, bytes.0), rate(self.bytes.1, bytes.1));
            push(&mut self.net, r);
        }
        self.bytes = bytes;
        let old: HashMap<i32, u64> = self.procs.iter().map(|p| (p.pid, p.ticks)).collect();
        self.procs = processes(&self.users);
        for p in &mut self.procs {
            let before = old.get(&p.pid).copied().unwrap_or(p.ticks);
            p.cpu = p.ticks.saturating_sub(before) as f32 / one as f32 * 100.0;
        }
        self.order();
    }

    fn order(&mut self) {
        let sort = self.sort;
        self.procs.sort_by(|a, b| {
            let name = a.name.to_lowercase().cmp(&b.name.to_lowercase());
            match sort {
                Sort::Name => name,
                Sort::Cpu => b.cpu.total_cmp(&a.cpu).then(b.mem.cmp(&a.mem)),
                Sort::Memory => b.mem.cmp(&a.mem),
            }
            .then(a.pid.cmp(&b.pid))
        });
    }

    fn list(&mut self, ui: &mut Ui) {
        let t = ui.t;
        let x = [16, ui.w - 330, ui.w - 250, ui.w - 170, ui.w - 90];
        let heads = [
            (Some(Sort::Name), "Program"),
            (None, "PID"),
            (None, "User"),
            (Some(Sort::Cpu), "CPU"),
            (Some(Sort::Memory), "Memory"),
        ];
        for (i, (sort, name)) in heads.into_iter().enumerate() {
            let r = Rect::new(x[i], BAR, 80, 28);
            let on = sort == Some(self.sort);
            let lit = on || sort.is_some() && ui.over(r);
            ui.label(r, 11, name, if lit { t.text } else { t.dim });
            if let Some(s) = sort.filter(|_| ui.clicked(r)) {
                self.sort = s;
                self.order();
            }
        }
        let r = Rect::new(0, BAR + 28, ui.w, ui.h - BAR - 28 - 50);
        ui.clip = r;
        for (i, p) in self.procs.iter().enumerate() {
            let y = r.y + ROW * i as i32 - self.off;
            if y + ROW < r.y || y > r.y + r.h {
                continue;
            }
            if ui.row(
                Rect::new(8, y, ui.w - 22, ROW - 2),
                self.selected == Some(p.pid),
            ) {
                self.selected = Some(p.pid);
            }
            let at = |k: usize, w: i32| Rect::new(x[k], y, w, ROW - 2);
            ui.label(at(0, x[1] - x[0] - 10), 13, &p.name, t.text);
            ui.label(at(1, 74), 12, &p.pid.to_string(), t.dim);
            ui.label(at(2, 74), 12, &p.user, t.dim);
            let hot = if p.cpu >= 50.0 { t.close } else { t.text };
            ui.label(at(3, 74), 12, &format!("{:.0} %", p.cpu), hot);
            ui.label(at(4, 76), 12, &size_text(p.mem), t.text);
        }
        let len = ROW * self.procs.len() as i32 + 6;
        ui.scroll(100, r, len, &mut self.off);
        ui.clip = Rect::new(0, 0, ui.w, ui.h);
        let foot = Rect::new(0, ui.h - 50, ui.w, 50);
        ui.fill(foot, ui.side());
        let s = format!("{} programs run", self.procs.len());
        ui.label(Rect::new(16, foot.y, 300, 50), 12, &s, t.dim);
        let one = self.procs.iter().find(|p| Some(p.pid) == self.selected);
        if let Some(p) = one {
            let r = Rect::new(ui.w - 136, foot.y + 10, 120, 30);
            if ui.button(r, "End program", Look::Danger) || ui.pressed(code::DELETE) {
                self.ask = Some((p.pid, p.name.clone()));
            }
        }
    }

    fn graph(&mut self, ui: &mut Ui, r: Rect, name: &str, value: &str, lines: &[Vec<f32>]) {
        let t = ui.t;
        ui.card(r);
        let head = Rect::new(r.x + 14, r.y + 8, r.w - 28, 20);
        ui.strong(head, 13, name, t.text);
        ui.label_right(head, 12, value, t.dim);
        let g = Rect::new(r.x + 14, r.y + 36, r.w - 28, r.h - 50);
        let mut c = ui.canvas();
        for i in 0..=4 {
            let y = g.y + g.h * i / 4;
            c.fill(Rect::new(g.x, y, g.w, 1), rgba(t.text, 22));
        }
        let step = g.w as f32 / (PAST - 1) as f32;
        for (k, line) in lines.iter().enumerate() {
            let ink = if k == 0 { t.accent } else { t.icons[3] };
            let from = PAST - line.len();
            let at = |i: usize, v: f32| {
                (
                    g.x as f32 + (from + i) as f32 * step,
                    (g.y + g.h) as f32 - v.clamp(0.0, 1.0) * g.h as f32,
                )
            };
            for (i, p) in line.windows(2).enumerate() {
                let (a, b) = (at(i, p[0]), at(i + 1, p[1]));
                if k == 0 {
                    let n = (b.0 - a.0).ceil().max(1.0) as i32;
                    for s in 0..n {
                        let y = a.1 + (b.1 - a.1) * s as f32 / n as f32;
                        let x = a.0.round() as i32 + s;
                        let h = g.y + g.h - y as i32;
                        c.fill(Rect::new(x, y as i32, 1, h), rgba(ink, 45));
                    }
                }
                c.line(a.0, a.1, b.0, b.1, 2.0, crate::gfx::rgb(ink));
            }
        }
    }

    fn resources(&mut self, ui: &mut Ui) {
        let t = ui.t;
        let gap = 14;
        let h = (ui.h - BAR - 4 * gap - 74) / 3;
        let r = |i: i32| Rect::new(gap, BAR + gap + i * (h + gap), ui.w - 2 * gap, h);
        let (a, b, c) = (r(0), r(1), r(2));
        let now = self.cpu.back().copied().unwrap_or(0.0) * 100.0;
        let s = format!("{now:.0} % of {} processors", self.cores.len().max(1));
        let cpu: Vec<f32> = self.cpu.iter().copied().collect();
        self.graph(ui, a, "Processor", &s, &[cpu]);
        let total = memory("MemTotal");
        let used = self.mem.back().copied().unwrap_or(0.0);
        let s = format!(
            "{} of {}",
            ram_text((total as f64 * used as f64) as u64),
            ram_text(total)
        );
        let swap = memory("SwapTotal");
        let s = match swap {
            0 => format!("{s}, no swap"),
            _ => {
                let used = swap.saturating_sub(memory("SwapFree"));
                format!("{s}, swap {} of {}", ram_text(used), ram_text(swap))
            }
        };
        let mem: Vec<f32> = self.mem.iter().copied().collect();
        self.graph(ui, b, "Memory", &s, &[mem]);
        // The network's graph is as high as its fastest second.
        let most = self
            .net
            .iter()
            .map(|n| n.0.max(n.1))
            .fold(10_000.0f32, f32::max);
        let (down, up) = self.net.back().copied().unwrap_or((0.0, 0.0));
        let s = format!(
            "{}/s down, {}/s up",
            size_text(down as u64),
            size_text(up as u64)
        );
        let line = |f: fn(&(f32, f32)) -> f32| self.net.iter().map(|n| f(n) / most).collect();
        let lines = [line(|n| n.0), line(|n| n.1)];
        self.graph(ui, c, "Network", &s, &lines);
        let d = Rect::new(gap, ui.h - gap - 60, ui.w - 2 * gap, 60);
        ui.card(d);
        if let Some((size, free)) = disk_space(Path::new("/")) {
            let used = size.saturating_sub(free);
            let head = Rect::new(d.x + 14, d.y + 8, d.w - 28, 20);
            ui.strong(head, 13, "Disk", t.text);
            let s = format!("{} of {}", size_text(used), size_text(size));
            ui.label_right(head, 12, &s, t.dim);
            let m = Rect::new(d.x + 14, d.y + 38, d.w - 28, 8);
            ui.meter(m, used as f32 / size.max(1) as f32);
        }
    }
}

impl App for Monitor {
    fn every(&self) -> Option<Duration> {
        Some(Duration::from_secs(1))
    }

    fn frame(&mut self, ui: &mut Ui) {
        ui.title = "System Monitor".into();
        self.look();
        let covered = self.ask.is_some() || self.say.is_some();
        let masked = covered.then(|| ui.mask());
        ui.fill(Rect::new(0, 0, ui.w, ui.h), ui.bg());
        ui.fill(Rect::new(0, 0, ui.w, BAR), ui.side());
        for (i, name) in ["Programs", "Resources"].iter().enumerate() {
            let on = self.graphs == (i == 1);
            let look = if on { Look::Main } else { Look::Flat };
            if ui.button(Rect::new(10 + 114 * i as i32, 8, 108, 30), name, look) {
                self.graphs = i == 1;
            }
        }
        if self.graphs {
            self.resources(ui);
        } else {
            self.list(ui);
        }
        let Some(m) = masked else { return };
        ui.unmask(m);
        if let Some(s) = &self.say {
            if ui
                .ask("It cannot be ended", s, &[("OK", Look::Main)])
                .is_some()
            {
                self.say = None;
            }
        } else if let Some((pid, name)) = self.ask.clone() {
            let b = [
                ("Cancel", Look::Plain),
                ("Force", Look::Danger),
                ("End", Look::Main),
            ];
            let text = "It is asked to close. What it has not saved may be lost.";
            if let Some(a) = ui.ask(&format!("End {name}?"), text, &b) {
                self.ask = None;
                let sig = [0, 9, 15][a];
                if a > 0 && unsafe { kill(pid, sig) } != 0 {
                    self.say = Some(std::io::Error::last_os_error().to_string());
                }
                self.last = None;
            }
        }
    }
}
