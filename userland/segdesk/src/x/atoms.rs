//! Atoms: numbers for names. The first ones are the protocol's.

use std::collections::HashMap;

const FIRST: &str = "PRIMARY SECONDARY ARC ATOM BITMAP CARDINAL COLORMAP CURSOR \
CUT_BUFFER0 CUT_BUFFER1 CUT_BUFFER2 CUT_BUFFER3 CUT_BUFFER4 CUT_BUFFER5 CUT_BUFFER6 CUT_BUFFER7 \
DRAWABLE FONT INTEGER PIXMAP POINT RECTANGLE RESOURCE_MANAGER RGB_COLOR_MAP RGB_BEST_MAP \
RGB_BLUE_MAP RGB_DEFAULT_MAP RGB_GRAY_MAP RGB_GREEN_MAP RGB_RED_MAP STRING VISUALID WINDOW \
WM_COMMAND WM_HINTS WM_CLIENT_MACHINE WM_ICON_NAME WM_ICON_SIZE WM_NAME WM_NORMAL_HINTS \
WM_SIZE_HINTS WM_ZOOM_HINTS MIN_SPACE NORM_SPACE MAX_SPACE END_SPACE SUPERSCRIPT_X SUPERSCRIPT_Y \
SUBSCRIPT_X SUBSCRIPT_Y UNDERLINE_POSITION UNDERLINE_THICKNESS STRIKEOUT_ASCENT STRIKEOUT_DESCENT \
ITALIC_ANGLE X_HEIGHT QUAD_WIDTH WEIGHT POINT_SIZE RESOLUTION COPYRIGHT NOTICE FONT_NAME \
FAMILY_NAME FULL_NAME CAP_HEIGHT WM_CLASS WM_TRANSIENT_FOR";

pub struct Atoms {
    names: Vec<String>,
    ids: HashMap<String, u32>,
}

pub const ATOM: u32 = 4;

impl Atoms {
    pub fn new() -> Atoms {
        let mut a = Atoms {
            names: Vec::new(),
            ids: HashMap::new(),
        };
        for n in FIRST.split(' ') {
            a.id(n);
        }
        a
    }
    pub fn find(&self, name: &str) -> Option<u32> {
        self.ids.get(name).copied()
    }
    pub fn id(&mut self, name: &str) -> u32 {
        if let Some(i) = self.ids.get(name) {
            return *i;
        }
        self.names.push(name.into());
        let id = self.names.len() as u32;
        self.ids.insert(name.into(), id);
        id
    }
    pub fn name(&self, id: u32) -> Option<&str> {
        self.names.get((id as usize).checked_sub(1)?).map(|s| &**s)
    }
}

#[test]
fn first_atoms() {
    let a = Atoms::new();
    assert_eq!(a.names.len(), 68);
    assert_eq!(a.find("STRING"), Some(31));
    assert_eq!(a.find("ATOM"), Some(ATOM));
    assert_eq!(a.find("FONT"), Some(18));
    assert_eq!(a.find("WM_TRANSIENT_FOR"), Some(68));
}
