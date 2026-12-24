//! segshare: asks what of the screen a program may see. The portal that
//! programs ask (xdg-desktop-portal-wlr) starts it, writes what there is,
//! one in a line, and reads back the line that was chosen, or nothing.

use crate::gfx::Rect;
use crate::icons::Icon;
use crate::ui::{self, App, Look, Ui};

struct Share {
    /// The lines, and what they are called here.
    all: Vec<(String, Icon, String)>,
    off: i32,
}

/// "Monitor: NAME DESCRIPTION" or "Window: TITLE (NUMBER)".
fn name_of(line: &str) -> Option<(Icon, String)> {
    if line.starts_with("Monitor: ") {
        return Some((Icon::Monitor, "The whole screen".into()));
    }
    let l = line.strip_prefix("Window: ")?;
    let title = l.rsplit_once(" (").map_or(l, |t| t.0);
    let title = if title.is_empty() { "A window" } else { title };
    Some((Icon::Image, title.into()))
}

pub fn main(args: &[String]) {
    let mut all: Vec<_> = std::io::stdin()
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| name_of(&l).map(|(icon, name)| (l, icon, name)))
        .collect();
    // The screen first.
    all.sort_by_key(|a| a.1 != Icon::Monitor);
    ui::run("segshare", args, 480, 360, &mut Share { all, off: 0 });
}

impl App for Share {
    fn frame(&mut self, ui: &mut Ui) {
        ui.title = "Share the screen".into();
        let t = ui.t;
        ui.fill(Rect::new(0, 0, ui.w, ui.h), ui.bg());
        let head = Rect::new(20, 14, ui.w - 40, 24);
        ui.strong(head, 15, "A program wants to see your screen", t.text);
        let line = Rect::new(20, 38, ui.w - 40, 20);
        ui.label(line, 12, "Choose what it may see, until it stops.", t.dim);
        let area = Rect::new(0, 68, ui.w, ui.h - 68 - 56);
        ui.clip = area;
        for (i, (line, icon, name)) in self.all.iter().enumerate() {
            let r = Rect::new(16, area.y + 42 * i as i32 - self.off, ui.w - 40, 36);
            if ui.nav(r, *icon, name, false) && area.contains(ui.mx, ui.my) {
                println!("{line}");
                ui.quit = true;
            }
        }
        ui.scroll(100, area, 42 * self.all.len() as i32, &mut self.off);
        ui.clip = Rect::new(0, 0, ui.w, ui.h);
        let no = Rect::new(ui.w - 136, ui.h - 44, 120, 30);
        if ui.button(no, "Do not share", Look::Plain) || ui.pressed(ui::code::ESC) {
            ui.quit = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_of_the_portal() {
        let of = |l| name_of(l).map(|n| n.1);
        let screen = Some("The whole screen".to_string());
        assert_eq!(of("Monitor: Screen SegOS"), screen);
        assert_eq!(
            of("Window: A (b) c (segdesk-1-2-3)"),
            Some("A (b) c".into())
        );
        assert_eq!(of("Window:  (segdesk-1-2-3)"), Some("A window".into()));
        assert_eq!(of(""), None);
    }
}
