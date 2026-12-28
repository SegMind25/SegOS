//! SegOS's looks for KDE Plasma: `segdesk --plasma DIR` writes each of the
//! themes, dark and light, as Plasma's own files under DIR (/usr/share):
//! colours, a wallpaper, and the "global theme" that joins them with
//! SegOS's taskbar. They are drawn when SegOS is built.

use crate::gfx::lerp;
use crate::theme::{self, Theme};
use std::path::Path;

/// The wallpapers' size: Plasma scales them.
const SIZE: (i32, i32) = (1920, 1080);
const SMALL: (i32, i32) = (480, 270);

/// The taskbar, as Plasma's scripts make it.
const LAYOUT: &str = "\
var all = desktops()
for (var i = 0; i < all.length; i++) {
    all[i].wallpaperPlugin = \"org.kde.image\"
}
var panel = new Panel
panel.location = \"bottom\"
panel.height = 2 * Math.ceil(gridUnit * 2.5 / 2)
panel.floating = false
var menu = panel.addWidget(\"org.kde.plasma.kickoff\")
menu.currentConfigGroup = [\"General\"]
menu.writeConfig(\"icon\", \"segos\")
var tasks = panel.addWidget(\"org.kde.plasma.icontasks\")
tasks.currentConfigGroup = [\"General\"]
tasks.writeConfig(\"launchers\", [
    \"preferred://filemanager\",
    \"applications:firefox.desktop\",
    \"applications:steam.desktop\",
    \"applications:segterm.desktop\"
])
panel.addWidget(\"org.kde.plasma.marginsseparator\")
panel.addWidget(\"org.kde.plasma.systemtray\")
var clock = panel.addWidget(\"org.kde.plasma.digitalclock\")
clock.currentConfigGroup = [\"Appearance\"]
clock.writeConfig(\"dateFormat\", \"custom\")
clock.writeConfig(\"customDateFormat\", \"ddd d MMM\")
panel.addWidget(\"org.kde.plasma.showdesktop\")
";

fn rgb(c: u32) -> String {
    format!("{},{},{}", c >> 16 & 0xff, c >> 8 & 0xff, c & 0xff)
}

/// The words' and the windows' colours: neutral, with a breath of the theme,
/// whose own panel can be too strong for whole programs.
pub fn base(t: &Theme) -> (u32, u32) {
    let (ink, window) = match t.light {
        true => (0x23_26_29, 0xef_f0_f1),
        false => (0xfc_fc_fc, 0x24_27_2c),
    };
    (ink, lerp(window, t.panel, 90) & 0xff_ffff)
}

/// The colours in KDE's format, from a theme's.
fn colours(t: &Theme, id: &str, name: &str) -> String {
    let (ink, window) = base(t);
    let paper = if t.light { 0xff_ff_ff } else { 0x17_19_1d };
    let view = lerp(paper, t.content, 90);
    let button = lerp(window, ink, if t.light { 8 } else { 14 });
    let dim = lerp(ink, window, 95);
    let accent = t.accent;
    let set = |name: &str, back: u32, other: u32, text: u32, active: u32| {
        format!(
            "[Colors:{name}]\nBackgroundAlternate={}\nBackgroundNormal={}\n\
             DecorationFocus={}\nDecorationHover={}\nForegroundActive={}\n\
             ForegroundInactive={}\nForegroundLink={}\nForegroundNegative=218,68,83\n\
             ForegroundNeutral=246,116,0\nForegroundNormal={}\nForegroundPositive=39,174,96\n\
             ForegroundVisited=155,89,182\n\n",
            rgb(other),
            rgb(back),
            rgb(accent),
            rgb(accent),
            rgb(active),
            rgb(if text == ink {
                dim
            } else {
                lerp(text, back, 80)
            }),
            rgb(active),
            rgb(text),
        )
    };
    let mut out = String::from(
        "[ColorEffects:Disabled]\nColor=56,56,56\nColorAmount=0\nColorEffect=0\n\
         ContrastAmount=0.65\nContrastEffect=1\nIntensityAmount=0.1\nIntensityEffect=2\n\n\
         [ColorEffects:Inactive]\nEnable=false\n\n",
    );
    let on = t.on_accent();
    out += &set("Button", button, lerp(button, accent, 90), ink, accent);
    out += &set("Complementary", window, button, ink, accent);
    out += &set("Header", button, window, ink, accent);
    out += &set("Header][Inactive", window, button, ink, accent);
    out += &set("Selection", accent, lerp(accent, window, 100), on, on);
    out += &set("Tooltip", button, window, ink, accent);
    out += &set("View", view, lerp(view, window, 128), ink, accent);
    out += &set("Window", window, button, ink, accent);
    out += &format!("[General]\nColorScheme={id}\nName={name}\nshadeSortColumn=true\n\n");
    out += "[KDE]\ncontrast=4\n\n";
    let (a, b) = (rgb(button), rgb(window));
    out += &format!(
        "[WM]\nactiveBackground={a}\nactiveBlend={a}\nactiveForeground={}\n\
         inactiveBackground={b}\ninactiveBlend={b}\ninactiveForeground={}\n",
        rgb(ink),
        rgb(dim)
    );
    out
}

fn about(id: &str, name: &str, kind: &str) -> String {
    format!(
        "{{\n    \"KPackageStructure\": \"{kind}\",\n    \"KPlugin\": {{\n        \
         \"Authors\": [ {{ \"Name\": \"SegOS\" }} ],\n        \"Id\": \"{id}\",\n        \
         \"License\": \"MIT\",\n        \"Name\": \"{name}\"\n    }},\n    \
         \"X-Plasma-APIVersion\": \"2\"\n}}\n"
    )
}

/// What Plasma makes of a look for all of KDE's programs when it starts, for
/// a desktop in which it does not: without it they are bright beside a dark
/// taskbar.
pub fn globals(t: &Theme) -> String {
    let id = colours_name(t);
    let all = colours(t, &id, &id);
    // (KDE's groups stand once in a file; this one's `[KDE]` is ours.)
    let all = all.replace("[KDE]\ncontrast=4\n\n", "");
    format!("{all}\n[Icons]\nTheme={}\n", icons(t))
}

/// The same as names alone, as Plasma keeps it for a chosen look.
pub fn chosen(t: &Theme) -> String {
    format!(
        "[General]\nColorScheme={}\n\n[Icons]\nTheme={}\n\n[KDE]\nwidgetStyle=Breeze\n",
        colours_name(t),
        icons(t)
    )
}

fn icons(t: &Theme) -> &'static str {
    if t.light { "breeze" } else { "breeze-dark" }
}

/// What a theme's "global theme" chooses.
fn defaults(t: &Theme, id: &str) -> String {
    let breeze = icons(t);
    format!(
        "[kdeglobals][KDE]\nwidgetStyle=Breeze\n\n\
         [kdeglobals][General]\nColorScheme={id}\n\n\
         [kdeglobals][Icons]\nTheme={breeze}\n\n\
         [plasmarc][Theme]\nname=segos\n\n\
         [Wallpaper]\nImage={id}\n\n\
         [kcminputrc][Mouse]\ncursorTheme=breeze_cursors\n\n\
         [kwinrc][org.kde.kdecoration2]\nlibrary=org.kde.breeze\ntheme=Breeze\n\n\
         [KSplash]\nEngine=none\nTheme=None\n"
    )
}

pub fn write(dir: &Path) -> std::io::Result<()> {
    let put = |f: String, data: &[u8]| {
        let f = dir.join(f);
        std::fs::create_dir_all(f.parent().unwrap_or(dir))?;
        std::fs::write(f, data)
    };
    let picture = |t: &Theme, (w, h): (i32, i32)| {
        crate::png::encode(w as u32, h as u32, &theme::wallpaper(t, w, h))
    };
    for t in [theme::all(false), theme::all(true)].into_iter().flatten() {
        let global = theme::plasma_name(t);
        let id = colours_name(t);
        let name = match (t.id, t.light) {
            ("segos", false) => "SegOS".to_string(),
            ("segos", true) => "SegOS Light".into(),
            (_, light) => format!("SegOS {}{}", t.name, if light { " Light" } else { "" }),
        };
        let scheme = colours(t, &id, &name);
        put(format!("color-schemes/{id}.colors"), scheme.as_bytes())?;
        let wall = format!("wallpapers/{id}");
        let text = format!(
            "{{\n    \"KPlugin\": {{\n        \"Authors\": [ {{ \"Name\": \"SegOS\" }} ],\n        \
             \"Id\": \"{id}\",\n        \"License\": \"MIT\",\n        \"Name\": \"{name}\"\n    \
             }}\n}}\n"
        );
        put(format!("{wall}/metadata.json"), text.as_bytes())?;
        let (w, h) = SIZE;
        let file = format!("{wall}/contents/images/{w}x{h}.png");
        put(file, &picture(t, SIZE))?;
        let look = format!("plasma/look-and-feel/{global}");
        let text = about(&global, &name, "Plasma/LookAndFeel");
        put(format!("{look}/metadata.json"), text.as_bytes())?;
        let text = defaults(t, &id);
        put(format!("{look}/contents/defaults"), text.as_bytes())?;
        let small = picture(t, SMALL);
        put(format!("{look}/contents/previews/preview.png"), &small)?;
        let file = "contents/layouts/org.kde.plasma.desktop-layout.js";
        put(format!("{look}/{file}"), LAYOUT.as_bytes())?;
    }
    Ok(())
}

/// The name of a theme's colours and of its wallpaper: `SegosPixelLight`.
fn colours_name(t: &Theme) -> String {
    let (first, rest) = t.id.split_at(1);
    let light = if t.light { "Light" } else { "" };
    format!("Segos{}{rest}{light}", first.to_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_for_plasma() {
        let t = theme::by_id("pixel", true).unwrap();
        assert_eq!(theme::plasma_name(t), "org.segos.pixel.light");
        assert_eq!(colours_name(t), "SegosPixelLight");
        let c = colours(t, "SegosPixelLight", "SegOS Pixel Light");
        // Eight groups of colours, and dark words on a bright window.
        assert_eq!(c.matches("[Colors:").count(), 8);
        assert!(c.contains("[Colors:Header][Inactive]\n"));
        assert!(c.contains("ForegroundNormal=35,38,41"));
        let all = globals(t);
        assert_eq!(all.matches("[Colors:Window]").count(), 1);
        assert!(all.contains("ColorScheme=SegosPixelLight\n") && !all.contains("[KDE]"));
        assert!(all.ends_with("[Icons]\nTheme=breeze\n"));
        assert!(defaults(t, "SegosPixelLight").contains("Theme=breeze\n"));
    }
}
