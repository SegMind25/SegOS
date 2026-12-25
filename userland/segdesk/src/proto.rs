//! Wayland requests: the core protocol (compositor, shm, seat, output,
//! data device, subsurfaces), xdg-shell and xdg-decoration.

use crate::copier::{Copier, Source};
use crate::desk::*;
use crate::gfx::Rect;
use crate::sys::Map;
use crate::wire::{Args, Event};
use std::cell::RefCell;
use std::rc::Rc;

/// The globals offered: name (index + 1), interface, version.
pub const GLOBALS: &[(&str, u32)] = &[
    ("wl_compositor", 4),
    ("wl_shm", 1),
    ("wl_seat", 5),
    ("wl_output", 4),
    ("xdg_wm_base", 3),
    ("wl_data_device_manager", 3),
    ("wl_subcompositor", 1),
    ("zxdg_decoration_manager_v1", 1),
    ("zwp_relative_pointer_manager_v1", 1),
    ("zwp_pointer_constraints_v1", 1),
    ("wp_cursor_shape_manager_v1", 1),
    ("ext_data_control_manager_v1", 1),
    ("xdg_activation_v1", 1),
    ("wp_viewporter", 1),
    ("zxdg_output_manager_v1", 3),
    ("ext_foreign_toplevel_list_v1", 1),
    ("ext_output_image_capture_source_manager_v1", 1),
    ("ext_foreign_toplevel_image_capture_source_manager_v1", 1),
    ("ext_image_copy_capture_manager_v1", 1),
    // Only offered when the GPU draws in 3D: it stays last.
    ("zwp_linux_dmabuf_v1", 4),
];

pub const SHM_ARGB: u32 = 0;
pub const SHM_XRGB: u32 = 1;

impl Desk {
    pub fn add_obj(&mut self, c: Cid, id: u32, kind: Kind, ver: u32) {
        if let Some(cl) = self.clients.get_mut(&c) {
            cl.objs.insert(id, Obj { kind, ver });
        }
    }

    pub fn remove_obj(&mut self, c: Cid, id: u32) {
        if let Some(cl) = self.clients.get_mut(&c) {
            cl.objs.remove(&id);
        }
        self.delete_id(c, id);
    }

    /// Handles one request; Err ends the client.
    pub fn request(&mut self, c: Cid, obj: u32, op: u16, args: &[u8]) -> Result<(), String> {
        let Some(o) = self
            .clients
            .get(&c)
            .and_then(|cl| cl.objs.get(&obj))
            .copied()
        else {
            // Requests to objects already destroyed are ignored, as the
            // client may not have seen delete_id yet.
            return Ok(());
        };
        let mut a = Args::new(args);
        let key = |s: u32| SKey { c, s };
        match (o.kind, op) {
            (Kind::Display, 0) => {
                // sync
                let id = a.u32();
                let serial = self.next_serial();
                self.send(c, Event::new(id, 0).u32(serial));
                self.delete_id(c, id);
            }
            (Kind::Display, 1) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::Registry, 1);
                let n = GLOBALS.len() - self.gpu.is_none() as usize;
                for (i, (name, ver)) in GLOBALS[..n].iter().enumerate() {
                    self.send(
                        c,
                        Event::new(id, 0).u32(i as u32 + 1).string(name).u32(*ver),
                    );
                }
            }
            (Kind::Registry, 0) => {
                let name = a.u32();
                let _iface = a.string();
                let ver = a.u32();
                let id = a.u32();
                let Some(&(iface, max)) = GLOBALS.get(name.wrapping_sub(1) as usize) else {
                    return Err(format!("bind to unknown global {name}"));
                };
                self.bind(c, iface, ver.clamp(1, max), id);
            }
            (Kind::Compositor, 0) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::Surface, o.ver);
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.surfaces.insert(id, Surface::default());
                }
            }
            (Kind::Compositor, 1) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::Region, 1);
            }
            (Kind::Region, 0) => {
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.regions.remove(&obj);
                }
                self.remove_obj(c, obj);
            }
            (Kind::Region, op) => {
                let r = Rect::new(a.i32(), a.i32(), a.i32(), a.i32());
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.regions.entry(obj).or_default().push((r, op == 1));
                }
            }
            (Kind::Surface, 0) => {
                self.destroy_surface(key(obj));
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.surfaces.remove(&obj);
                }
                self.remove_obj(c, obj);
            }
            (Kind::Surface, 1) => {
                let b = a.u32();
                if let Some(s) = self.surface_mut(key(obj)) {
                    s.attach = Some((b != 0).then_some(b));
                }
            }
            (Kind::Surface, 3) => {
                let id = a.u32();
                if let Some(s) = self.surface_mut(key(obj)) {
                    s.frames_pending.push(id);
                }
            }
            (Kind::Surface, 5) => {
                let id = a.u32();
                let Some(cl) = self.clients.get_mut(&c) else {
                    return Ok(());
                };
                let region = (id != 0).then(|| cl.regions.get(&id).cloned().unwrap_or_default());
                if let Some(s) = cl.surfaces.get_mut(&obj) {
                    s.input_next = Some(region);
                }
            }
            (Kind::Surface, 6) => self.commit(key(obj)),
            (Kind::Surface, _) => {}
            (Kind::Shm, 0) => {
                let id = a.u32();
                let size = a.i32();
                let fd = self
                    .clients
                    .get_mut(&c)
                    .and_then(|cl| cl.infds.pop_front())
                    .ok_or("create_pool without a file descriptor")?;
                let map = Map::new(fd, size.max(1) as usize, 0, false).ok();
                let pool = Rc::new(RefCell::new(Pool {
                    map,
                    fd,
                    gpu: None,
                    slot: None,
                    fb: None,
                }));
                self.add_obj(c, id, Kind::Pool, 1);
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.pools.insert(id, pool);
                }
            }
            (Kind::Pool, 0) => {
                let id = a.u32();
                let (offset, w, h, stride, format) = (a.i32(), a.i32(), a.i32(), a.i32(), a.u32());
                if format != SHM_ARGB && format != SHM_XRGB {
                    return Err(format!("unsupported shm format {format}"));
                }
                let cl = self.clients.get_mut(&c).ok_or("gone")?;
                let pool = cl.pools.get(&obj).cloned().ok_or("no pool")?;
                cl.buffers.insert(
                    id,
                    Buffer {
                        pool,
                        offset: offset.max(0) as usize,
                        w,
                        h,
                        stride: stride.max(0) as usize,
                        format,
                    },
                );
                self.add_obj(c, id, Kind::Buffer, 1);
            }
            (Kind::Pool, 1) => {
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.pools.remove(&obj);
                }
                self.remove_obj(c, obj);
            }
            (Kind::Pool, 2) => {
                let size = a.i32().max(1) as usize;
                if let Some(pool) = self.clients.get(&c).and_then(|cl| cl.pools.get(&obj)) {
                    let mut p = pool.borrow_mut();
                    p.map = None;
                    p.map = Map::new(p.fd, size, 0, false).ok();
                }
            }
            (Kind::Buffer, 0) => {
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.buffers.remove(&obj);
                }
                self.remove_obj(c, obj);
            }
            (Kind::Seat, 0) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::Pointer, o.ver);
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.pointers.push(id);
                }
            }
            (Kind::Seat, 1) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::Keyboard, o.ver);
                self.new_keyboard(c, id, o.ver);
            }
            (Kind::Seat, 2) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::Touch, o.ver);
            }
            (Kind::Seat | Kind::Output | Kind::Touch, _) => self.remove_obj(c, obj),
            (Kind::Pointer, 1) | (Kind::Keyboard, 0) => {
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.pointers.retain(|&p| p != obj);
                    cl.keyboards.retain(|&k| k != obj);
                }
                self.remove_obj(c, obj);
            }
            (Kind::Pointer, 0) => {
                let (_serial, s, x, y) = (a.u32(), a.u32(), a.i32(), a.i32());
                self.set_pointer(
                    c,
                    match s {
                        0 => Pointer::Hidden,
                        s => Pointer::Surface(key(s), x, y),
                    },
                );
            }
            (Kind::Pointer | Kind::Keyboard, _) => {}
            (Kind::RelativeManager, 1) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::RelativePointer, 1);
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.relatives.push(id);
                }
            }
            (Kind::RelativePointer, _) => {
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.relatives.retain(|r| *r != obj);
                }
                self.remove_obj(c, obj);
            }
            (Kind::Constraints, 1 | 2) => {
                let (id, s) = (a.u32(), a.u32());
                self.add_obj(c, id, Kind::Constraint, 1);
                self.constraints.push(Constraint {
                    c,
                    id,
                    s,
                    confine: op == 2,
                    on: false,
                    hint: None,
                });
            }
            (Kind::Constraint, 0) => {
                self.end_constraint(c, obj);
                self.remove_obj(c, obj);
            }
            (Kind::Constraint, 1) => {
                let at = (a.i32() as f64 / 256.0, a.i32() as f64 / 256.0);
                let mine = |l: &&mut Constraint| (l.c, l.id) == (c, obj);
                if let Some(l) = self.constraints.iter_mut().find(mine) {
                    l.hint = (!l.confine).then_some(at);
                }
            }
            (Kind::Constraint, _) => {}
            (Kind::ShapeManager, 1 | 2) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::ShapeDevice, 1);
            }
            (Kind::ShapeDevice, 1) => {
                let (_serial, shape) = (a.u32(), a.u32());
                self.set_pointer(c, Pointer::Shape(shape));
            }
            (
                Kind::RelativeManager | Kind::Constraints | Kind::ShapeManager | Kind::ShapeDevice,
                _,
            ) => self.remove_obj(c, obj),
            (Kind::DataManager, 0) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::DataSource, o.ver);
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.sources.insert(id, Vec::new());
                }
            }
            (Kind::DataManager, 1) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::DataDevice, o.ver);
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.data_devices.push(id);
                }
                if self.focus.is_some_and(|f| f.c == c) {
                    self.offer_selection(c);
                }
            }
            (Kind::DataSource | Kind::ControlSource, 0) => {
                let mime = a.string().unwrap_or_default();
                if let Some(cl) = self.clients.get_mut(&c)
                    && let Some(s) = cl.sources.get_mut(&obj)
                {
                    s.push(mime);
                }
            }
            (Kind::DataSource | Kind::ControlSource, 1) => {
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.sources.remove(&obj);
                    cl.source_actions.remove(&obj);
                }
                self.remove_obj(c, obj);
                if self.selection == Some((c, obj)) {
                    self.selection_lost();
                }
                let mine = |d: &crate::held::Carried| (d.c, d.source) == (c, obj);
                if self.carried.as_ref().is_some_and(mine) {
                    self.drop_carried();
                }
            }
            (Kind::DataSource, 2) => {
                let actions = a.u32();
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.source_actions.insert(obj, actions);
                }
            }
            (Kind::DataDevice, 0) => {
                let (source, _origin, icon) = (a.u32(), a.u32(), a.u32());
                self.carry(c, source, icon);
            }
            (Kind::DataDevice, 1) => {
                let source = a.u32();
                self.select((source != 0).then_some((c, source)));
                self.keep_selection();
            }
            (Kind::DataDevice, 2) => {
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.data_devices.retain(|&d| d != obj);
                }
                self.remove_obj(c, obj);
            }
            (Kind::DataOffer(sc, source), 1) | (Kind::ControlOffer(sc, source), 0) => {
                let mime = a.string().unwrap_or_default();
                let fd = self
                    .clients
                    .get_mut(&c)
                    .and_then(|cl| cl.infds.pop_front())
                    .ok_or("receive without a file descriptor")?;
                match self.clients.get_mut(&sc) {
                    _ if sc == crate::held::DESK => self.give(fd),
                    Some(from) if from.sources.contains_key(&source) => {
                        let (send, _) = from.source_ops(source);
                        from.send(Event::new(source, send).string(&mime));
                        from.outfds.push(fd);
                        from.closefds.push(fd);
                    }
                    _ => crate::sys::close_fd(fd),
                }
            }
            (Kind::DataOffer(..), 0) => {
                let _serial = a.u32();
                let mime = a.string();
                self.carried_taken(c, obj, mime.is_some(), mime.as_deref());
            }
            (Kind::DataOffer(..), 2) => {
                self.carried_done(c, obj, false);
                self.remove_obj(c, obj);
            }
            (Kind::DataOffer(..), 3) => self.carried_done(c, obj, true),
            (Kind::DataOffer(..), 4) => {
                let (wants, best) = (a.u32(), a.u32());
                self.carried_actions(c, obj, wants, best);
            }
            (Kind::DataOffer(..), _) => {}
            (Kind::ControlOffer(..), _) => self.remove_obj(c, obj),
            (Kind::ControlManager, 0) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::ControlSource, 1);
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.sources.insert(id, Vec::new());
                }
            }
            (Kind::ControlManager, 1) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::ControlDevice, 1);
                self.offer_control(c, id);
            }
            (Kind::ControlDevice, 0) => {
                let source = a.u32();
                self.select((source != 0).then_some((c, source)));
                self.keep_selection();
            }
            // (There is no second clipboard, that the middle button pastes.)
            (Kind::ControlDevice, 2) => {}
            (Kind::ControlManager | Kind::ControlDevice, _) => self.remove_obj(c, obj),
            (Kind::Viewporter, 1) => {
                let (id, s) = (a.u32(), a.u32());
                self.add_obj(c, id, Kind::Viewport(s), 1);
            }
            (Kind::Viewport(s), op) => {
                let next = self.surface_mut(key(s)).map(|s| &mut s.view_next);
                let v = [a.i32(), a.i32(), a.i32(), a.i32()];
                match (op, next) {
                    (0, next) => {
                        if let Some(n) = next {
                            *n = View::default();
                        }
                        self.remove_obj(c, obj);
                    }
                    // (-1 takes it back.)
                    (1, Some(n)) => n.part = (v[2] > 0 && v[3] > 0).then_some(v),
                    (2, Some(n)) => n.size = (v[0] > 0 && v[1] > 0).then_some((v[0], v[1])),
                    _ => {}
                }
            }
            (Kind::Outputs, 1) => {
                let (id, output) = (a.u32(), a.u32());
                self.add_obj(c, id, Kind::OutputPlace, o.ver);
                self.send(c, Event::new(id, 0).i32(0).i32(0));
                self.send(c, Event::new(id, 1).i32(self.w).i32(self.h));
                if o.ver >= 2 {
                    self.send(c, Event::new(id, 3).string("Screen"));
                }
                if o.ver >= 3 {
                    self.send(c, Event::new(output, 2));
                } else {
                    self.send(c, Event::new(id, 2));
                }
            }
            (Kind::Viewporter | Kind::Outputs | Kind::OutputPlace, _) => self.remove_obj(c, obj),
            (
                Kind::Windows
                | Kind::WindowsStopped
                | Kind::WindowHandle(_)
                | Kind::OutputSources
                | Kind::WindowSources
                | Kind::Source(_)
                | Kind::Captures
                | Kind::PointerCapture
                | Kind::Capture
                | Kind::Frame(_),
                _,
            ) => self.capture_request(c, obj, o.kind, op, &mut a)?,
            (Kind::Activation, 1) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::Token, 1);
            }
            (Kind::Activation, 2) => {
                let token = a.string().unwrap_or_default();
                let k = key(a.u32());
                let known = self.tokens.iter().position(|t| *t == token);
                if let Some(i) = known {
                    self.tokens.remove(i);
                    if self.win_index(k).is_some() {
                        self.focus_window(Some(k));
                    }
                }
            }
            (Kind::Token, 3) => {
                let n = self.next_serial();
                let token = format!("segdesk-{n}-{}", self.now_ms());
                self.send(c, Event::new(obj, 0).string(&token));
                // Only who has the keyboard may give the front away.
                if self.focus.is_some_and(|f| f.c == c) {
                    self.tokens.push(token);
                    let old = self.tokens.len().saturating_sub(16);
                    self.tokens.drain(..old);
                }
            }
            (Kind::Token, 0..=2) => {}
            (Kind::Activation | Kind::Token, _) => self.remove_obj(c, obj),
            (Kind::Dmabuf, 1) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::DmabufParams, o.ver);
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.planes.insert(id, Vec::new());
                }
            }
            (Kind::Dmabuf, 2 | 3) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::DmabufFeedback, o.ver);
                self.dmabuf_feedback(c, id);
            }
            (Kind::Dmabuf | Kind::DmabufFeedback, _) => self.remove_obj(c, obj),
            (Kind::DmabufParams, 0) => {
                self.drop_planes(c, obj);
                self.remove_obj(c, obj);
            }
            (Kind::DmabufParams, 1) => {
                let cl = self.clients.get_mut(&c).ok_or("gone")?;
                let fd = cl
                    .infds
                    .pop_front()
                    .ok_or("a plane without a file descriptor")?;
                let _index = a.u32();
                let (offset, stride) = (a.u32(), a.u32());
                let modifier = (a.u32() as u64) << 32 | a.u32() as u64;
                let plane = (fd, offset, stride, modifier);
                self.copier.start();
                cl.planes.entry(obj).or_default().push(plane);
            }
            (Kind::DmabufParams, 2) => {
                let (w, h, format) = (a.i32(), a.i32(), a.u32());
                let id = self.server_id(c);
                if self.dmabuf_buffer(c, obj, id, w, h, format) {
                    self.send(c, Event::new(obj, 0).u32(id));
                } else {
                    self.send(c, Event::new(obj, 1));
                }
            }
            (Kind::DmabufParams, 3) => {
                let (id, w, h, format) = (a.u32(), a.i32(), a.i32(), a.u32());
                if !self.dmabuf_buffer(c, obj, id, w, h, format) {
                    return Err("a dma-buf that cannot be shown".into());
                }
            }
            (Kind::DataSource | Kind::DataDevice | Kind::DataManager, _) => {}
            (Kind::Subcompositor, 1) => {
                let (id, surf, parent) = (a.u32(), a.u32(), a.u32());
                self.add_obj(c, id, Kind::Subsurface(surf), 1);
                if let Some(s) = self.surface_mut(key(surf)) {
                    s.role = Role::Sub;
                    s.parent = Some(parent);
                    s.mapped = true;
                }
                if let Some(p) = self.surface_mut(key(parent)) {
                    p.children.push(surf);
                }
            }
            (Kind::Subcompositor, _) => self.remove_obj(c, obj),
            (Kind::Subsurface(s), 0) => {
                self.unlink_sub(key(s));
                self.remove_obj(c, obj);
            }
            (Kind::Subsurface(s), 1) => {
                let (x, y) = (a.i32(), a.i32());
                if let Some(s) = self.surface_mut(key(s))
                    && s.sub_pos != (x, y)
                {
                    s.sub_pos = (x, y);
                    self.dirty = true;
                }
            }
            (Kind::Subsurface(_), _) => {}
            (Kind::WmBase, 1) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::Positioner, o.ver);
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.positioners.insert(id, Positioner::default());
                }
            }
            (Kind::WmBase, 2) => {
                let (id, surf) = (a.u32(), a.u32());
                self.add_obj(c, id, Kind::XdgSurface(surf), o.ver);
                if let Some(s) = self.surface_mut(key(surf)) {
                    s.xdg = id;
                }
            }
            (Kind::WmBase, 0) => self.remove_obj(c, obj),
            (Kind::WmBase, _) => {}
            (Kind::Positioner, 0) => {
                if let Some(cl) = self.clients.get_mut(&c) {
                    cl.positioners.remove(&obj);
                }
                self.remove_obj(c, obj);
            }
            (Kind::Positioner, op) => {
                let Some(p) = self
                    .clients
                    .get_mut(&c)
                    .and_then(|cl| cl.positioners.get_mut(&obj))
                else {
                    return Ok(());
                };
                match op {
                    1 => (p.w, p.h) = (a.i32(), a.i32()),
                    2 => p.anchor_rect = (a.i32(), a.i32(), a.i32(), a.i32()),
                    3 => p.anchor = a.u32(),
                    4 => p.gravity = a.u32(),
                    5 => p.adjust = a.u32(),
                    6 => p.offset = (a.i32(), a.i32()),
                    _ => {}
                }
            }
            (Kind::XdgSurface(_), 0) => self.remove_obj(c, obj),
            (Kind::XdgSurface(s), 1) => {
                let id = a.u32();
                self.add_obj(c, id, Kind::Toplevel(s), o.ver);
                if let Some(sf) = self.surface_mut(key(s)) {
                    sf.role = Role::Toplevel;
                    sf.toplevel = id;
                }
            }
            (Kind::XdgSurface(s), 2) => {
                let (id, parent_xdg, positioner) = (a.u32(), a.u32(), a.u32());
                self.add_obj(c, id, Kind::Popup(s), o.ver);
                self.new_popup(c, s, id, parent_xdg, positioner);
            }
            (Kind::XdgSurface(s), 3) => {
                let r = Rect::new(a.i32(), a.i32(), a.i32(), a.i32());
                let r = (r.w > 0 && r.h > 0).then_some(r);
                let k = key(s);
                let Some(sf) = self.surface_mut(k) else {
                    return Ok(());
                };
                let first = !std::mem::replace(&mut sf.own_frame, true);
                if sf.geometry != r {
                    sf.geometry = r;
                    self.dirty = true;
                }
                // Our title bar was counted until now.
                let snap = self.win_index(k).and_then(|i| self.wins[i].snap);
                if first && snap.is_some() {
                    self.snap(k, snap);
                } else if first && self.surface(k).is_some_and(|s| s.start_max) {
                    self.maximize(k, true);
                }
            }
            (Kind::XdgSurface(s), 4) => {
                if let Some(sf) = self.surface_mut(key(s)) {
                    sf.acked = true;
                }
            }
            (Kind::XdgSurface(_), _) => {}
            (Kind::Toplevel(s), 0) => {
                self.unmap(key(s));
                if let Some(sf) = self.surface_mut(key(s)) {
                    sf.role = Role::None;
                    sf.toplevel = 0;
                }
                self.remove_obj(c, obj);
            }
            (Kind::Toplevel(s), 2) => {
                let t = a.string().unwrap_or_default();
                if let Some(sf) = self.surface_mut(key(s)) {
                    sf.title = t;
                }
                self.window_named(key(s));
                self.dirty = true;
            }
            (Kind::Toplevel(s), 3) => {
                let t = a.string().unwrap_or_default();
                if let Some(sf) = self.surface_mut(key(s)) {
                    sf.app_id = t;
                }
                self.window_named(key(s));
            }
            (Kind::Toplevel(s), 5) => self.begin_move(key(s)),
            (Kind::Toplevel(s), 6) => {
                let (_seat, _serial, edges) = (a.u32(), a.u32(), a.u32());
                self.begin_resize(key(s), edges);
            }
            (Kind::Toplevel(s), 7 | 8) => {
                let size = (a.i32(), a.i32());
                if let Some(sf) = self.surface_mut(key(s)) {
                    sf.limits[op as usize - 7] = size;
                }
                self.dirty = true;
            }
            (Kind::Toplevel(s), 9) => self.maximize(key(s), true),
            (Kind::Toplevel(s), 10) => self.maximize(key(s), false),
            (Kind::Toplevel(s), 11) => self.fullscreen(key(s), true),
            (Kind::Toplevel(s), 12) => self.fullscreen(key(s), false),
            (Kind::Toplevel(s), 13) => self.minimize(key(s)),
            (Kind::Toplevel(_), _) => {}
            (Kind::Popup(s), 0) => {
                self.pops.retain(|p| p.key != key(s));
                if let Some(sf) = self.surface_mut(key(s)) {
                    sf.role = Role::None;
                    sf.popup = 0;
                }
                self.dirty = true;
                self.remove_obj(c, obj);
            }
            (Kind::Popup(s), 2) => {
                let (positioner, token) = (a.u32(), a.u32());
                self.move_popup(key(s), obj, positioner, token);
            }
            (Kind::Popup(_), _) => {}
            (Kind::DecoManager, 1) => {
                let (id, toplevel) = (a.u32(), a.u32());
                let surf = match self.clients.get(&c).and_then(|cl| cl.objs.get(&toplevel)) {
                    Some(Obj {
                        kind: Kind::Toplevel(s),
                        ..
                    }) => *s,
                    _ => return Err("decoration for a non-toplevel".into()),
                };
                self.add_obj(c, id, Kind::Deco(surf), 1);
                self.set_deco(c, id, surf, true);
            }
            (Kind::DecoManager, _) => self.remove_obj(c, obj),
            (Kind::Deco(s), 1) => {
                let mode = a.u32();
                self.set_deco(c, obj, s, mode != 1);
            }
            (Kind::Deco(s), 2) => self.set_deco(c, obj, s, true),
            (Kind::Deco(s), _) => {
                if let Some(sf) = self.surface_mut(key(s)) {
                    sf.ssd = None;
                }
                self.remove_obj(c, obj);
            }
            _ => {}
        }
        Ok(())
    }

    fn set_deco(&mut self, c: Cid, deco: u32, surf: u32, server: bool) {
        if let Some(sf) = self.surface_mut(SKey { c, s: surf }) {
            sf.ssd = Some(server);
        }
        self.send(c, Event::new(deco, 0).u32(if server { 2 } else { 1 }));
        self.dirty = true;
    }

    fn bind(&mut self, c: Cid, iface: &str, ver: u32, id: u32) {
        let kind = match iface {
            "wl_compositor" => Kind::Compositor,
            "wl_shm" => Kind::Shm,
            "wl_seat" => Kind::Seat,
            "wl_output" => Kind::Output,
            "xdg_wm_base" => Kind::WmBase,
            "wl_data_device_manager" => Kind::DataManager,
            "wl_subcompositor" => Kind::Subcompositor,
            "zwp_linux_dmabuf_v1" => Kind::Dmabuf,
            "zwp_relative_pointer_manager_v1" => Kind::RelativeManager,
            "zwp_pointer_constraints_v1" => Kind::Constraints,
            "wp_cursor_shape_manager_v1" => Kind::ShapeManager,
            "ext_data_control_manager_v1" => Kind::ControlManager,
            "xdg_activation_v1" => Kind::Activation,
            "wp_viewporter" => Kind::Viewporter,
            "zxdg_output_manager_v1" => Kind::Outputs,
            "ext_foreign_toplevel_list_v1" => Kind::Windows,
            "ext_output_image_capture_source_manager_v1" => Kind::OutputSources,
            "ext_foreign_toplevel_image_capture_source_manager_v1" => Kind::WindowSources,
            "ext_image_copy_capture_manager_v1" => Kind::Captures,
            _ => Kind::DecoManager,
        };
        self.add_obj(c, id, kind, ver);
        match kind {
            Kind::Shm => {
                self.send(c, Event::new(id, 0).u32(SHM_ARGB));
                self.send(c, Event::new(id, 0).u32(SHM_XRGB));
            }
            Kind::Seat => {
                self.send(c, Event::new(id, 0).u32(3)); // pointer | keyboard
                if ver >= 2 {
                    self.send(c, Event::new(id, 1).string("seat0"));
                }
            }
            Kind::Windows => self.list_windows(c, id),
            Kind::Output => {
                let (w, h) = (self.w, self.h);
                self.send(
                    c,
                    Event::new(id, 0)
                        .i32(0)
                        .i32(0)
                        .i32(w * 254 / 960)
                        .i32(h * 254 / 960)
                        .i32(0)
                        .string("SegOS")
                        .string("Screen")
                        .i32(0),
                );
                self.send(c, Event::new(id, 1).u32(3).i32(w).i32(h).i32(60_000));
                if ver >= 2 {
                    self.send(c, Event::new(id, 3).i32(1));
                }
                if ver >= 4 {
                    self.send(c, Event::new(id, 4).string("Screen"));
                    self.send(c, Event::new(id, 5).string("SegOS"));
                }
                if ver >= 2 {
                    self.send(c, Event::new(id, 2));
                }
            }
            _ => {}
        }
    }

    pub fn send_keymap(&mut self, c: Cid, id: u32) {
        use std::os::fd::{BorrowedFd, IntoRawFd};
        let Some((fd, size)) = self.keymap else {
            return;
        };
        // One of its own: ours may change before it is sent.
        // SAFETY: `keymap`'s descriptor is open.
        let Ok(fd) = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned() else {
            return;
        };
        let fd = fd.into_raw_fd();
        if let Some(cl) = self.clients.get_mut(&c) {
            cl.send(Event::new(id, 0).u32(1).u32(size));
            cl.outfds.push(fd);
            cl.closefds.push(fd);
        }
    }

    fn new_keyboard(&mut self, c: Cid, id: u32, ver: u32) {
        self.send_keymap(c, id);
        let Some(cl) = self.clients.get_mut(&c) else {
            return;
        };
        cl.keyboards.push(id);
        if ver >= 4 {
            cl.send(Event::new(id, 5).i32(30).i32(500));
        }
        if let Some(f) = self.focus
            && f.c == c
        {
            let serial = self.next_serial();
            let m = self.mods;
            if let Some(cl) = self.clients.get_mut(&c) {
                cl.send(Event::new(id, 1).u32(serial).u32(f.s).array(&[]));
                cl.send(
                    Event::new(id, 4)
                        .u32(serial)
                        .u32(m.depressed())
                        .u32(0)
                        .u32(m.locked())
                        .u32(crate::layout::now().group()),
                );
            }
        }
    }

    fn new_popup(&mut self, c: Cid, s: u32, _id: u32, parent_xdg: u32, positioner: u32) {
        let Some(cl) = self.clients.get(&c) else {
            return;
        };
        let parent = match cl.objs.get(&parent_xdg) {
            Some(Obj {
                kind: Kind::XdgSurface(p),
                ..
            }) => *p,
            _ => return,
        };
        let p = cl.positioners.get(&positioner).copied().unwrap_or_default();
        let pk = SKey { c, s: parent };
        let (x, y) = self.popup_place(pk, &p);
        if let Some(sf) = self.surface_mut(SKey { c, s }) {
            sf.role = Role::Popup;
            sf.popup = _id;
        }
        self.pops.push(Pop {
            key: SKey { c, s },
            parent: pk,
            x,
            y,
        });
        // Remember the size the positioner asked for, for the configure.
        let serial = self.next_serial();
        let xdg = self.surface(SKey { c, s }).map_or(0, |sf| sf.xdg);
        self.send(c, Event::new(_id, 0).i32(x).i32(y).i32(p.w).i32(p.h));
        self.send(c, Event::new(xdg, 0).u32(serial));
        if let Some(sf) = self.surface_mut(SKey { c, s }) {
            sf.configured = true;
        }
    }

    /// Where a popup goes, from its parent's window geometry.
    fn popup_place(&self, parent: SKey, p: &Positioner) -> (i32, i32) {
        match (self.origin(parent), self.surface(parent)) {
            (Some((ox, oy)), Some(s)) => {
                let g = s.geo();
                p.place((ox + g.x, oy + g.y), (self.w, self.h - self.panel()))
            }
            _ => p.wish(false, false),
        }
    }

    /// An open popup is to go elsewhere (xdg_popup.reposition).
    fn move_popup(&mut self, k: SKey, popup: u32, positioner: u32, token: u32) {
        let p = self.clients.get(&k.c).and_then(|cl| {
            let p = cl.positioners.get(&positioner)?;
            Some(*p)
        });
        let parent = self.pops.iter().find(|o| o.key == k).map(|o| o.parent);
        let (Some(p), Some(parent)) = (p, parent) else {
            return;
        };
        let (x, y) = self.popup_place(parent, &p);
        for o in self.pops.iter_mut().filter(|o| o.key == k) {
            (o.x, o.y) = (x, y);
        }
        let serial = self.next_serial();
        let xdg = self.surface(k).map_or(0, |s| s.xdg);
        self.send(k.c, Event::new(popup, 2).u32(token));
        self.send(k.c, Event::new(popup, 0).i32(x).i32(y).i32(p.w).i32(p.h));
        self.send(k.c, Event::new(xdg, 0).u32(serial));
        self.dirty = true;
    }

    fn commit(&mut self, k: SKey) {
        if self.commit_direct(k) {
            return;
        }
        let Some(cl) = self.clients.get_mut(&k.c) else {
            return;
        };
        let Some(s) = cl.surfaces.get_mut(&k.s) else {
            return;
        };
        let mut release = None;
        let mut changed = Rect::default();
        let shape = |s: &Surface| (s.w, s.h, s.geo(), s.opaque);
        let was = shape(s);
        let seen = std::mem::replace(&mut s.view, s.view_next) != s.view;
        if s.attach.is_some() || seen {
            // What the program drew, not what was made of it.
            if !s.raw.0.is_empty() {
                (s.pix, s.w, s.h) = std::mem::take(&mut s.raw);
            }
            if seen {
                changed = Rect::new(0, 0, s.w, s.h);
            }
        }
        if let Some(i) = s.input_next.take() {
            s.input = i;
        }
        let drawn = s.attach.is_some() || seen;
        if let Some(att) = s.attach.take() {
            match att.and_then(|b| cl.buffers.get(&b).map(|buf| (b, buf))) {
                Some((id, buf)) => {
                    let all = changed;
                    changed = copy_buffer(buf, s, &mut self.copier).union(&all);
                    release = Some(id);
                }
                None => {
                    s.pix.clear();
                    s.w = 0;
                    s.h = 0;
                }
            }
        }
        if drawn && let Some((pix, w, h)) = s.view.apply(&s.pix, s.w, s.h) {
            s.raw = (std::mem::replace(&mut s.pix, pix), s.w, s.h);
            (s.w, s.h) = (w, h);
            if changed != Rect::default() {
                changed = Rect::new(0, 0, w, h);
            }
        }
        let pending = std::mem::take(&mut s.frames_pending);
        s.frames.extend(pending);
        if matches!(self.pointer, Pointer::Surface(p, ..) if p == k) {
            // Only the pointer's picture.
            if let Some(b) = release {
                cl.send(Event::new(b, 0));
            }
            self.cursor_changed = true;
            self.damage.get_or_insert_default();
            return;
        }
        let (role, configured, has, acked) = (s.role, s.configured, s.w > 0, s.acked);
        let same = has && shape(s) == was;
        if let Some(b) = release {
            cl.send(Event::new(b, 0));
        }
        // A picture of the same size: only what differs is drawn again.
        match self.origin(k) {
            Some((x, y)) if same => {
                let r = Rect::new(x + changed.x, y + changed.y, changed.w, changed.h);
                self.damage = Some(self.damage.map_or(r, |d| d.union(&r)));
            }
            _ => self.dirty = true,
        }
        match role {
            Role::Toplevel if !configured => {
                if let Some(s) = self.surface_mut(k) {
                    s.configured = true;
                }
                let w = self.default_size(k);
                self.configure(k, w.0, w.1);
            }
            Role::Toplevel if has && acked && self.win_index(k).is_none() => self.map_window(k),
            Role::Toplevel if !has && self.win_index(k).is_some() => self.unmap(k),
            Role::Toplevel => self.keep_anchor(k),
            _ => {}
        }
    }

    /// A new object id of the desktop's own for client `c`.
    pub fn server_id(&mut self, c: Cid) -> u32 {
        self.clients.get_mut(&c).map_or(0, |cl| {
            cl.next_server_id += 1;
            cl.next_server_id - 1
        })
    }

    /// Makes `source` the clipboard, and tells the window with the
    /// keyboard.
    pub fn select(&mut self, source: Option<(Cid, u32)>) {
        if let Some((oc, os)) = self.selection
            && source != self.selection
            && self
                .clients
                .get(&oc)
                .is_some_and(|cl| cl.sources.contains_key(&os))
        {
            let cancelled = self.clients.get(&oc).map_or(2, |cl| cl.source_ops(os).1);
            self.send(oc, Event::new(os, cancelled));
        }
        self.selection = source;
        self.offer_to_all();
    }

    /// Tells the window with the keyboard, and the programs that watch the
    /// clipboard, what it holds.
    pub fn offer_to_all(&mut self) {
        if let Some(f) = self.focus {
            self.offer_selection(f.c);
        }
        let watch: Vec<(Cid, u32)> = self
            .clients
            .iter()
            .flat_map(|(&c, cl)| {
                let theirs = cl.objs.iter();
                let mine = theirs.filter(|(_, o)| matches!(o.kind, Kind::ControlDevice));
                mine.map(move |(&d, _)| (c, d))
            })
            .collect();
        for (c, d) in watch {
            self.offer_control(c, d);
        }
    }

    /// What the clipboard holds, and its types.
    fn offered(&self) -> Option<(Cid, u32, Vec<String>)> {
        let (sc, s) = self.selection?;
        if sc == crate::held::DESK {
            let now = self.held.lock().unwrap().now.as_ref()?.types.clone();
            return Some((sc, s, now));
        }
        let mimes = self.clients.get(&sc)?.sources.get(&s)?.clone();
        Some((sc, s, mimes))
    }

    fn offer_control(&mut self, c: Cid, device: u32) {
        let Some((sc, s, mimes)) = self.offered() else {
            return self.send(c, Event::new(device, 1).u32(0));
        };
        let id = self.server_id(c);
        self.add_obj(c, id, Kind::ControlOffer(sc, s), 1);
        self.send(c, Event::new(device, 0).u32(id));
        for m in &mimes {
            self.send(c, Event::new(id, 0).string(m));
        }
        self.send(c, Event::new(device, 1).u32(id));
    }

    /// Tells client `c` what the clipboard holds.
    pub fn offer_selection(&mut self, c: Cid) {
        let devices = match self.clients.get(&c) {
            Some(cl) => cl.data_devices.clone(),
            None => return,
        };
        let held = self.offered();
        for d in devices {
            let Some((sc, s, mimes)) = &held else {
                self.send(c, Event::new(d, 5).u32(0));
                continue;
            };
            let id = self.server_id(c);
            self.add_obj(c, id, Kind::DataOffer(*sc, *s), 3);
            self.send(c, Event::new(d, 0).u32(id));
            for m in mimes {
                self.send(c, Event::new(id, 0).string(m));
            }
            self.send(c, Event::new(d, 5).u32(id));
        }
    }

    /// Which device draws, and the pixel formats the desktop shows.
    fn dmabuf_feedback(&mut self, c: Cid, id: u32) {
        let Some(gpu) = &self.gpu else { return };
        let (fd, dev) = (gpu.table, [gpu.dev as u32, (gpu.dev >> 32) as u32]);
        if let Some(cl) = self.clients.get_mut(&c) {
            cl.outfds.push(fd);
        }
        let n = gpu.formats;
        self.send(c, Event::new(id, 1).u32(n * 16));
        self.send(c, Event::new(id, 2).array(&dev));
        self.send(c, Event::new(id, 4).array(&dev));
        self.send(c, Event::new(id, 6).u32(0));
        // Indices into the table, 16 bits each.
        let indices: Vec<u32> = (0..n / 2).map(|i| (2 * i + 1) << 16 | (2 * i)).collect();
        self.send(c, Event::new(id, 5).array(&indices));
        self.send(c, Event::new(id, 3));
        self.send(c, Event::new(id, 0));
    }

    fn drop_planes(&mut self, c: Cid, params: u32) {
        if let Some(planes) = self
            .clients
            .get_mut(&c)
            .and_then(|cl| cl.planes.remove(&params))
        {
            for (fd, ..) in planes {
                crate::sys::close_fd(fd);
            }
        }
    }

    /// Makes buffer `id` of the dma-buf given to `params`.
    fn dmabuf_buffer(&mut self, c: Cid, params: u32, id: u32, w: i32, h: i32, format: u32) -> bool {
        let Some(cl) = self.clients.get_mut(&c) else {
            return false;
        };
        let planes = cl.planes.insert(params, Vec::new()).unwrap_or_default();
        let known = FORMATS.iter().find(|f| f.0 == format);
        let (Some(&(fd, offset, stride, modifier)), Some(&(_, _, shm)), true) =
            (planes.first(), known, planes.len() == 1 && w > 0 && h > 0)
        else {
            for (fd, ..) in planes {
                crate::sys::close_fd(fd);
            }
            return false;
        };
        // (Tiles are whole.)
        let rows = match modifier {
            X_TILED => (h as usize).next_multiple_of(8),
            _ => h as usize,
        };
        let len = offset as usize + stride as usize * rows;
        let map = Map::new(fd, len, 0, false).ok();
        let shown = map.is_some() || self.copier.on();
        let pool = Rc::new(RefCell::new(Pool {
            map,
            fd,
            gpu: Some((format, modifier)),
            slot: None,
            fb: None,
        }));
        cl.buffers.insert(
            id,
            Buffer {
                pool,
                offset: offset as usize,
                w,
                h,
                stride: stride as usize,
                format: shm,
            },
        );
        self.add_obj(c, id, Kind::Buffer, 1);
        shown
    }

    /// Size suggested to a new window: 0 x 0, its choice, or the screen's
    /// if it asked to be maximized.
    pub fn default_size(&self, k: SKey) -> (i32, i32) {
        if self.surface(k).is_some_and(|s| s.start_max || s.full) {
            self.full_size(k)
        } else {
            (0, 0)
        }
    }

    /// Sends a toplevel its size and states (activated, maximized).
    pub fn configure(&mut self, k: SKey, w: i32, h: i32) {
        let Some(s) = self.surface(k) else {
            return;
        };
        let (toplevel, xdg) = (s.toplevel, s.xdg);
        if toplevel == 0 {
            return;
        }
        let mut states = Vec::new();
        let snap = match self.win_index(k) {
            Some(i) => self.wins[i].snap,
            None => s.start_max.then_some(Snap::Full),
        };
        let knows_tiles = self.clients.get(&k.c).is_some_and(|c| c.ver(toplevel) >= 2);
        match snap {
            _ if s.full => states.push(2),
            Some(Snap::Full) => states.push(1),
            // Edges that touch something: 5 left, 6 right, 7 top, 8 bottom.
            Some(Snap::Left | Snap::Right) if knows_tiles => {
                states.extend([5 + snap.is_some_and(Snap::right) as u32, 7, 8]);
            }
            Some(p) if knows_tiles => {
                let low = matches!(p, Snap::BottomLeft | Snap::BottomRight);
                states.extend([5 + p.right() as u32, 7 + low as u32]);
            }
            _ => {}
        }
        if self.drag.is_some_and(|d| d.key == k && d.edges != 0) {
            states.push(3);
        }
        if self.focus == Some(k) {
            states.push(4);
        }
        if let Some(s) = self.surface_mut(k) {
            let g = s.geo();
            let new = (w, h) != (0, 0) && (w, h) != (g.w, g.h);
            s.before_sent = new.then_some((g.w, g.h));
            s.sent = (w, h);
        }
        let serial = self.next_serial();
        self.send(k.c, Event::new(toplevel, 0).i32(w).i32(h).array(&states));
        self.send(k.c, Event::new(xdg, 0).u32(serial));
    }

    fn destroy_surface(&mut self, k: SKey) {
        self.unmap(k);
        self.pops.retain(|p| p.key != k && p.parent != k);
        self.unlink_sub(k);
        if self.ptr_focus == Some(k) {
            self.ptr_focus = None;
            self.pressed = 0;
        }
        if matches!(self.pointer, Pointer::Surface(p, ..) if p == k) {
            self.pointer = Pointer::Shape(1);
            self.cursor_changed = true;
        }
        self.dirty = true;
    }

    fn unlink_sub(&mut self, k: SKey) {
        let parent = self.surface(k).and_then(|s| s.parent);
        if let Some(p) = parent
            && let Some(ps) = self.surface_mut(SKey { c: k.c, s: p })
        {
            ps.children.retain(|&c| c != k.s);
        }
        if let Some(s) = self.surface_mut(k) {
            s.parent = None;
            if s.role == Role::Sub {
                s.role = Role::None;
            }
        }
        self.dirty = true;
    }

    /// Reads a client's requests; false when it has gone.
    pub fn read_client(&mut self, c: Cid) -> bool {
        {
            let Some(cl) = self.clients.get_mut(&c) else {
                return false;
            };
            let mut buf = [0u8; 16384];
            let mut fds = Vec::new();
            match crate::sys::recv_with_fds(cl.fd(), &mut buf, &mut fds) {
                Ok(0) => return false,
                Ok(n) => cl.inbuf.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return false,
            }
            cl.infds.extend(fds);
            let (m, used) = crate::wire::messages(&cl.inbuf);
            cl.inbuf.drain(..used);
            cl.queue.extend(m);
        }
        self.answer_client(c)
    }

    /// Does what client `c` asked for, up to a picture that the graphics
    /// card is not done with: the rest waits for that. (Else the desktop
    /// would wait, and everything with it.) False: it is to go.
    pub fn answer_client(&mut self, c: Cid) -> bool {
        loop {
            let Some(cl) = self.clients.get_mut(&c) else {
                return false;
            };
            let Some((obj, op, _)) = cl.queue.front() else {
                return true;
            };
            cl.drawing = cl.unfinished(*obj, *op);
            if cl.drawing.is_some() {
                return true;
            }
            let Some((obj, op, args)) = cl.queue.pop_front() else {
                return true;
            };
            if let Err(e) = self.request(c, obj, op, &args) {
                eprintln!("segdesk: client {c}: {e}");
                return false;
            }
        }
    }

    pub fn drop_client(&mut self, c: Cid) {
        let keys: Vec<SKey> = self
            .clients
            .get(&c)
            .map(|cl| cl.surfaces.keys().map(|&s| SKey { c, s }).collect())
            .unwrap_or_default();
        for k in keys {
            self.destroy_surface(k);
        }
        self.clients.remove(&c);
        self.constraints.retain(|l| l.c != c);
        self.forget_captures(c);
        if self.selection.is_some_and(|(s, _)| s == c) {
            self.selection_lost();
        }
        if let Some(d) = &mut self.carried {
            if d.c == c {
                self.drop_carried();
            } else if d.over.is_some_and(|k| k.c == c) {
                d.over = None;
            }
        }
        self.dirty = true;
    }
}

/// One row of a picture in Intel's tiles (`X_TILED`).
fn untiled(bytes: &[u8], stride: usize, y: usize, len: usize, line: &mut Vec<u8>) {
    line.clear();
    let row = y / 8 * 8 * stride + y % 8 * 512;
    for from in (0..len).step_by(512) {
        let n = (len - from).min(512);
        let at = row + from * 8;
        match bytes.get(at..at + n) {
            Some(b) => line.extend_from_slice(b),
            None => line.resize(line.len() + n, 0),
        }
    }
}

/// Copies an shm buffer's pixels into the surface.
/// Takes the picture in `buf`; returns the part of it that is new.
pub fn copy_buffer(buf: &Buffer, s: &mut Surface, copier: &mut Copier) -> Rect {
    let mut pool = buf.pool.borrow_mut();
    let pool = &mut *pool;
    let copied = pool.gpu.is_some_and(|(format, modifier)| {
        let from = Source {
            fd: pool.fd,
            w: buf.w,
            h: buf.h,
            offset: buf.offset,
            stride: buf.stride,
            format,
            modifier,
            map: pool.map.as_ref(),
        };
        copier.fetch(&mut pool.slot, &from)
    });
    let (map, offset, stride) = match &pool.slot {
        Some(slot) if copied => (&slot.map, 0, buf.w as usize * 4),
        _ => match &pool.map {
            Some(map) => (map, buf.offset, buf.stride),
            None => return Rect::default(),
        },
    };
    let mapped = pool.gpu.is_some() && !copied;
    let (w, h) = (buf.w.max(0) as usize, buf.h.max(0) as usize);
    let bytes = map.bytes();
    if w == 0 || h == 0 || stride < w * 4 || offset + (h - 1) * stride + w * 4 > bytes.len() {
        return Rect::default();
    }
    if mapped {
        // What the GPU drew, finished and where the processor sees it.
        let _ = crate::sys::dmabuf_sync(pool.fd, true);
    }
    // The first and last of the rows and columns that differ.
    let (mut top, mut bottom, mut left, mut right) = (h, 0, w, 0);
    if s.pix.len() != w * h {
        s.pix = vec![0; w * h];
    }
    let tiled = mapped && pool.gpu.is_some_and(|g| g.1 == X_TILED);
    let mut line = Vec::new();
    for y in 0..h {
        let row = if tiled {
            untiled(&bytes[offset..], stride, y, w * 4, &mut line);
            &line[..]
        } else {
            &bytes[offset + y * stride..offset + y * stride + w * 4]
        };
        let old = &mut s.pix[y * w..(y + 1) * w];
        let new = || {
            row.chunks_exact(4)
                .map(|p| u32::from_ne_bytes([p[0], p[1], p[2], p[3]]))
        };
        let Some(first) = old.iter().zip(new()).position(|(a, b)| *a != b) else {
            continue;
        };
        let last = old.iter().zip(new()).rposition(|(a, b)| *a != b);
        (top, bottom) = (top.min(y), y + 1);
        (left, right) = (left.min(first), right.max(last.unwrap_or(first) + 1));
        for (d, p) in old.iter_mut().zip(new()) {
            *d = p;
        }
    }
    if mapped {
        let _ = crate::sys::dmabuf_sync(pool.fd, false);
    }
    s.w = w as i32;
    s.h = h as i32;
    s.opaque = buf.format == SHM_XRGB;
    if top >= bottom {
        return Rect::default();
    }
    let (x, y) = (left as i32, top as i32);
    Rect::new(x, y, right as i32 - x, bottom as i32 - y)
}

#[cfg(test)]
mod tests {
    #[test]
    fn tiles_are_put_in_rows() {
        // Two tiles by two: each byte says which row and tile it is of.
        let mut b = vec![0u8; 4 * 4096];
        for (i, b) in b.iter_mut().enumerate() {
            let (tile, row) = (i / 4096, i % 4096 / 512);
            *b = ((tile / 2 * 8 + row) * 2 + tile % 2) as u8;
        }
        let mut line = Vec::new();
        for y in 0..16 {
            super::untiled(&b, 1024, y, 700, &mut line);
            assert_eq!(line.len(), 700);
            assert!(line[..512].iter().all(|&b| b as usize == y * 2));
            assert!(line[512..].iter().all(|&b| b as usize == y * 2 + 1));
        }
    }
}
