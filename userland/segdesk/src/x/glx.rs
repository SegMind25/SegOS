//! GLX: how programs come by OpenGL. Mesa in the program draws, with the
//! processor or the graphics driver; the server only describes the
//! formats and remembers what the programs make.

use super::*;

pub struct Context {
    config: u32,
    direct: bool,
    share: Xid,
    render_type: u32,
}

const EXTENSIONS: &str = "GLX_ARB_create_context GLX_ARB_create_context_no_error \
GLX_ARB_create_context_profile GLX_ARB_fbconfig_float GLX_ARB_framebuffer_sRGB \
GLX_ARB_multisample GLX_EXT_create_context_es2_profile GLX_EXT_create_context_es_profile \
GLX_EXT_framebuffer_sRGB GLX_EXT_import_context GLX_EXT_libglvnd GLX_EXT_no_config_context \
GLX_EXT_swap_control GLX_EXT_texture_from_pixmap GLX_EXT_visual_info GLX_EXT_visual_rating \
GLX_MESA_copy_sub_buffer GLX_OML_swap_method GLX_SGIS_multisample GLX_SGIX_fbconfig \
GLX_SGIX_pbuffer GLX_SGI_make_current_read GLX_SGI_swap_control";

const GLX_NONE: u32 = 0x8000;
const TRUE_COLOR: u32 = 0x8002;

/// A format: its number, visual, whether two buffers, bits of depth and
/// stencil, and of alpha.
struct Config {
    id: u32,
    visual: u32,
    double: bool,
    depth: u32,
    stencil: u32,
    alpha: u32,
}

fn configs() -> Vec<Config> {
    let mut v = Vec::new();
    for (visual, alpha) in [(VISUAL, 0), (VISUAL_ARGB, 8), (VISUAL, 8)] {
        for double in [true, false] {
            for (depth, stencil) in [(24, 8), (24, 0), (16, 0), (0, 0)] {
                v.push(Config {
                    id: 0x60 + v.len() as u32,
                    visual,
                    double,
                    depth,
                    stencil,
                    alpha,
                });
            }
        }
    }
    v
}

impl Config {
    fn size(&self) -> u32 {
        24 + self.alpha
    }

    /// As names and values.
    fn attributes(&self) -> Vec<(u32, u32)> {
        let argb = self.visual == VISUAL_ARGB;
        vec![
            (0x800b, self.visual),   // visual id
            (0x8013, self.id),       // the config's
            (0x8012, 1),             // for windows
            (0x8011, 1),             // draws RGBA
            (0x8010, 1 | 2 | 4),     // windows, pixmaps, pbuffers
            (0x22, TRUE_COLOR),      // visual type
            (0x20, GLX_NONE),        // no caveat
            (2, self.size()),        // buffer size
            (3, 0),                  // level
            (5, self.double as u32), // two buffers
            (6, 0),                  // no stereo
            (7, 0),                  // no auxiliary buffers
            (8, 8),                  // red, green, blue, alpha
            (9, 8),
            (10, 8),
            (11, self.alpha),
            (12, self.depth),
            (13, self.stencil),
            (14, 0), // accumulation buffers
            (15, 0),
            (16, 0),
            (17, 0),
            (0x23, GLX_NONE), // no transparent colour
            (0x24, 0),
            (0x25, 0),
            (0x26, 0),
            (0x27, 0),
            (0x28, 0),
            (100000, 0), // no multisampling
            (100001, 0),
            (0x8016, 0x1000), // the biggest pbuffer
            (0x8017, 0x1000),
            (0x8018, 0x100_0000),
            (0x8060, 0x8061), // the swap's way does not matter
            (0x20b2, 1),      // sRGB
            (0x20d0, 1),      // textures from pixmaps: RGB
            (0x20d1, argb as u32),
            (0x20d4, 1),
        ]
    }
}

impl Server {
    pub fn glx(&mut self, c: Cid, op: u8, r: &mut In) -> Res {
        let mut o = Out::default();
        match op {
            // Render, RenderLarge: from programs that let the server
            // draw. This one does not.
            1 | 2 => {}
            // CreateContext, CreateNewContext
            3 | 24 => {
                let (id, config, _screen) = (r.u32(), r.u32(), r.u32());
                let render_type = if op == 24 { r.u32() } else { 0x8014 };
                let (share, direct) = (r.u32(), r.u8() != 0);
                self.new_context(c, id, config, render_type, share, direct)?;
            }
            // CreateContextAttribsARB
            34 => {
                let (id, config, _screen, share) = (r.u32(), r.u32(), r.u32(), r.u32());
                let direct = r.u8() != 0;
                r.skip(3);
                let n = r.u32();
                let mut render_type = 0x8014;
                for _ in 0..n {
                    if let (0x8011, v) = (r.u32(), r.u32()) {
                        render_type = v;
                    }
                }
                self.new_context(c, id, config, render_type, share, direct)?;
            }
            // DestroyContext, and the drawables'
            4 | 15 | 23 | 28 | 32 => {
                let id = r.u32();
                let mine = matches!(
                    self.things.get(&id),
                    Some(Thing::Context(_) | Thing::Alias(_) | Thing::Pixmap(_))
                );
                if mine {
                    self.free(id);
                }
            }
            // MakeCurrent, MakeContextCurrent
            5 | 26 => {
                o.u32(1);
                self.reply(c, 0, o);
            }
            6 => {
                let direct = match self.things.get(&r.u32()) {
                    Some(Thing::Context(x)) => x.direct,
                    _ => false,
                };
                o.u8(direct as u8);
                self.reply(c, 0, o);
            }
            7 => {
                o.u32(1).u32(4);
                self.reply(c, 0, o);
            }
            8..=12 | 20 | 30 | 33 | 35 => {}
            // CreateGLXPixmap, CreatePixmap, CreateWindow
            13 | 22 | 31 => {
                let (_screen, _config, d, id) = (r.u32(), r.u32(), r.u32(), r.u32());
                self.size_of(d)?;
                self.add(c, id, Thing::Alias(d))?;
            }
            // GetVisualConfigs
            14 => {
                let list = configs();
                let list: Vec<&Config> = list
                    .iter()
                    .filter(|f| (f.visual == VISUAL_ARGB) == (f.alpha > 0))
                    .collect();
                let extra: [u32; 10] = [
                    0x20, GLX_NONE, 0x23, GLX_NONE, 100000, 0, 100001, 0, 0x20b2, 1,
                ];
                o.u32(list.len() as u32).u32(18 + extra.len() as u32);
                o.zero(16);
                for f in list {
                    for v in [f.visual, 4, 1, 8, 8, 8, f.alpha] {
                        o.u32(v);
                    }
                    for v in [0, 0, 0, 0, f.double as u32, 0, f.size()] {
                        o.u32(v);
                    }
                    for v in [f.depth, f.stencil, 0, 0].iter().chain(&extra) {
                        o.u32(*v);
                    }
                }
                self.reply(c, 0, o);
            }
            // VendorPrivate, VendorPrivateWithReply
            16 => {}
            17 => {
                let (vendor, _tag) = (r.u32(), r.u32());
                match vendor {
                    // GetFBConfigsSGIX
                    65540 => return self.glx_configs(c),
                    // MakeCurrentReadSGI
                    65537 => {
                        o.u32(1);
                    }
                    // QueryContextInfoEXT
                    1024 => {
                        let id = r.u32();
                        return self.glx_context(c, id);
                    }
                    _ => {}
                }
                self.reply(c, 0, o);
            }
            18 | 19 => {
                let (_screen, name) = (r.u32(), r.u32());
                let text = match (op, name) {
                    (19, 1) => "SegOS",
                    (19, 2) => "1.4",
                    (19, 0x20f6) => "mesa", // whose library the program is to use
                    _ => EXTENSIONS,
                };
                o.u32(0).u32(text.len() as u32 + 1).zero(16);
                o.bytes(text.as_bytes()).u8(0);
                self.reply(c, 0, o);
            }
            21 => return self.glx_configs(c),
            25 => {
                let id = r.u32();
                return self.glx_context(c, id);
            }
            // CreatePbuffer
            27 => {
                let (_screen, _config, id, n) = (r.u32(), r.u32(), r.u32(), r.u32());
                let (mut w, mut h) = (1, 1);
                for _ in 0..n {
                    match (r.u32(), r.u32()) {
                        (0x8041, v) => w = v,
                        (0x8040, v) => h = v,
                        _ => {}
                    }
                }
                let (w, h) = (w.clamp(1, 4096) as i32, h.clamp(1, 4096) as i32);
                self.add(c, id, Thing::Pixmap(Image::shared(w, h, 24)))?;
            }
            // GetDrawableAttributes
            29 => {
                let id = r.u32();
                let (w, h, _) = self.size_of(id)?;
                let list = [
                    (0x20d6, 0x20dc), // a texture of two dimensions
                    (0x20d4, 0),
                    (0x801f, 0),
                    (0x801d, w as u32),
                    (0x801e, h as u32),
                    (0x8010, 1),
                ];
                o.u32(list.len() as u32).zero(20);
                for (k, v) in list {
                    o.u32(k).u32(v);
                }
                self.reply(c, 0, o);
            }
            // The old single commands; those with an answer get none
            // that says anything.
            101.. => {
                if matches!(op, 104 | 108 | 111..=131 | 134.. ) {
                    self.reply(c, 0, o);
                }
            }
            _ => return Err((err::REQUEST, 0)),
        }
        Ok(())
    }

    fn new_context(
        &mut self,
        c: Cid,
        id: Xid,
        config: u32,
        render_type: u32,
        share: Xid,
        direct: bool,
    ) -> Res {
        self.add(
            c,
            id,
            Thing::Context(Context {
                config,
                direct,
                share,
                render_type,
            }),
        )
    }

    fn glx_configs(&mut self, c: Cid) -> Res {
        let list = configs();
        let n = list[0].attributes().len() as u32;
        let mut o = Out::default();
        o.u32(list.len() as u32).u32(n).zero(16);
        for f in list {
            for (k, v) in f.attributes() {
                o.u32(k).u32(v);
            }
        }
        self.reply(c, 0, o);
        Ok(())
    }

    fn glx_context(&mut self, c: Cid, id: Xid) -> Res {
        let Some(Thing::Context(x)) = self.things.get(&id) else {
            return Err((ext::GLX_ERROR, id)); // BadContext
        };
        let list = [
            (0x800a, x.share),
            (0x8013, x.config),
            (0x8011, x.render_type),
            (0x800c, 0), // the screen
        ];
        let mut o = Out::default();
        o.u32(list.len() as u32).zero(20);
        for (k, v) in list {
            o.u32(k).u32(v);
        }
        self.reply(c, 0, o);
        Ok(())
    }
}
