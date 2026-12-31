//! SHM and xdg-shell. Derived locally from Mission Center Zero, GPL-3.0-or-later.
pub mod paint;
use memmap2::MmapMut;
use paint::{Canvas, Rect, Type};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd},
        unix::net::UnixStream,
    },
    time::{Duration, Instant},
};
use wayland_client::protocol::{
    wl_data_device as dd, wl_data_device_manager as ddm, wl_data_offer as offer,
    wl_data_source as ds,
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_region,
        wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface, wl_touch,
    },
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1 as frac_mgr, wp_fractional_scale_v1 as frac_scale,
};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1 as idle, zwp_idle_inhibitor_v1 as inhibitor,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_pinch_v1 as pinch, zwp_pointer_gestures_v1 as gestures,
};
use wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1 as token, xdg_activation_v1 as activation,
};
use wayland_protocols::{
    wp::cursor_shape::v1::client::{
        wp_cursor_shape_device_v1 as cursor, wp_cursor_shape_manager_v1 as manager,
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

type Q = QueueHandle<Window>;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Edge = xdg_toplevel::ResizeEdge;
type Shape = cursor::Shape;

struct Slot {
    pixels: MmapMut,
    handle: wl_buffer::WlBuffer,
    in_use: bool,
    generation: u64,
}
impl Slot {
    fn new(shm: &wl_shm::WlShm, q: &Q, w: i32, h: i32) -> io::Result<Self> {
        let bytes = w
            .checked_mul(h)
            .and_then(|n| n.checked_mul(4))
            .filter(|n| *n > 0 && *n < 512 * 1024 * 1024)
            .ok_or_else(|| io::Error::other("Superficie demasiado grande"))?;
        // SAFETY: memfd_create returns a new descriptor owned only by this File.
        let raw = unsafe { libc::memfd_create(c"randy-zero".as_ptr(), libc::MFD_CLOEXEC) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let file = unsafe { File::from_raw_fd(raw) };
        file.set_len(bytes as u64)?;
        // The private file is never truncated. Compositor access is read-only and
        // no mutable slice is used between surface.commit and wl_buffer.release.
        let pixels = unsafe { MmapMut::map_mut(&file)? };
        let pool = shm.create_pool(file.as_fd(), bytes, q, ());
        let handle = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, q, ());
        pool.destroy();
        Ok(Self {
            pixels,
            handle,
            in_use: false,
            generation: 0,
        })
    }
    fn snapshot(&self, path: &str, w: i32, h: i32) -> io::Result<()> {
        let mut f = io::BufWriter::new(File::create(path)?);
        write!(f, "P6\n{w} {h}\n255\n")?;
        for p in self.pixels.as_chunks::<4>().0 {
            f.write_all(&[p[2], p[1], p[0]])?
        }
        f.flush()
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        self.handle.destroy()
    }
}

pub enum Input {
    Motion,
    PointerLeave,
    Button(u32, bool),
    Wheel(i32),
    Key(u32, String),
    Paste(String),
    Focus(bool),
}
#[derive(Default)]
pub enum Action {
    #[default]
    None,
    Move,
    DragWindow,
    Max,
    Fullscreen(bool),
    Raise,
    Min,
    Copy(String),
    DragFile(String),
    Paste,
}
pub struct Ui {
    pub width: i32,
    pub height: i32,
    pub cursor: (i32, i32),
    pub mods: u32,
    pub max: bool,
    pub fullscreen: bool,
    pub suspended: bool,
    pub repeat: bool,
    pub quit: bool,
    pub redraw: bool,
    pub action: Action,
    pub min: (i32, i32),
    pub fixed: bool,
    pub focus: bool,
}
impl Ui {
    pub fn dirty(&mut self) {
        self.redraw = true;
    }
    pub fn ctrl(&self) -> bool {
        self.mods & 4 != 0
    }
    pub fn shift(&self) -> bool {
        self.mods & 1 != 0
    }
    pub fn alt(&self) -> bool {
        self.mods & 8 != 0
    }
    pub fn super_key(&self) -> bool {
        self.mods & 64 != 0
    }
}
pub trait App {
    fn request_close(&mut self, u: &mut Ui) {
        u.quit = true
    }
    fn swipe(&mut self, _: &mut Ui, _: i32) {}
    fn touch_pan(&self) -> bool {
        true
    }
    fn inhibit_idle(&self) -> bool {
        false
    }
    fn configure_bounds(&mut self, _width: i32, _height: i32, _scale: i32) {}
    fn allow_edge_resize(&self) -> bool {
        true
    }
    fn media_window(&self) -> bool {
        false
    }
    fn opaque_region(&self, _u: &Ui) -> Option<Rect> {
        None
    }
    fn damage(&self, _u: &Ui) -> Option<Rect> {
        None
    }
    fn smooth_scroll(&mut self, _u: &mut Ui, _dy: f64) -> bool {
        false
    }
    fn suspended(&mut self, _u: &mut Ui, _suspended: bool) {}
    fn pinch(&mut self, _u: &mut Ui, _factor: f64, _turn: i32) {}
    fn drop_files(&mut self, _u: &mut Ui, _uris: String) {}

    fn input(&mut self, u: &mut Ui, event: Input);
    fn draw(&mut self, u: &Ui, canvas: &mut Canvas, slot: usize, fresh: bool);
    fn tick(&mut self, u: &mut Ui, now: Instant, fds: &mut Vec<libc::pollfd>) -> Instant;
}
pub struct Options<'a> {
    pub title: &'a str,
    pub id: &'a str,
    pub size: (i32, i32),
    pub min: (i32, i32),
    pub fixed: bool,
    pub bench: Option<Instant>,
    pub preview: Option<(Instant, String)>,
}

#[derive(Default)]
struct ScrollAccum {
    v120: i32,
    px: f64,
    frame_v120: i32,
    frame_axis: f64,
    saw_120: bool,
    saw_axis: bool,
}
impl ScrollAccum {
    fn queue_120(&mut self, value120: i32) {
        self.saw_120 = true;
        self.frame_v120 += value120;
    }
    fn queue_axis(&mut self, value: f64) {
        self.saw_axis = true;
        self.frame_axis += value;
    }
    /// Flush one wl_pointer.frame regardless of whether Axis arrived before or after AxisValue120.
    fn flush_frame(&mut self) -> (i32, Option<f64>) {
        let out = if self.saw_120 {
            self.v120 += self.frame_v120;
            let steps = self.v120 / 120;
            if steps != 0 {
                self.v120 -= steps * 120;
            }
            (steps, None)
        } else if self.saw_axis {
            (0, Some(self.frame_axis))
        } else {
            (0, None)
        };
        self.frame_v120 = 0;
        self.frame_axis = 0.0;
        self.saw_120 = false;
        self.saw_axis = false;
        out
    }
    fn push_axis_detent(&mut self, value: f64) -> i32 {
        const DETENT: f64 = 15.0;
        self.px += value;
        let steps = (self.px / DETENT).trunc() as i32;
        if steps != 0 {
            self.px -= steps as f64 * DETENT;
        }
        steps
    }
    fn reset(&mut self) {
        *self = Self::default();
    }
}

fn can_allocate_slot(slots_len: usize, all_slots_in_use: bool) -> bool {
    !(slots_len >= 2 && all_slots_in_use)
}

struct Window {
    app: Ui,
    model: Box<dyn App>,
    font: Type,
    slots: Vec<Slot>,
    retired: Vec<Slot>,
    compositor: Option<wl_compositor::WlCompositor>,
    frac_mgr: Option<frac_mgr::WpFractionalScaleManagerV1>,
    frac_scale: Option<frac_scale::WpFractionalScaleV1>,
    outputs: Vec<(wl_output::WlOutput, i32)>,
    has_preferred_scale: bool,
    last_opaque: Option<Option<Rect>>,
    activation: Option<activation::XdgActivationV1>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    surface: Option<wl_surface::WlSurface>,
    shm: Option<wl_shm::WlShm>,
    top: Option<xdg_toplevel::XdgToplevel>,
    seat: Option<wl_seat::WlSeat>,
    touch: Option<wl_touch::WlTouch>,
    contacts: Vec<(i32, f64, f64)>,
    origin: (i32, i32),
    multitouch: bool,
    dragged: bool,
    pointer: Option<wl_pointer::WlPointer>,
    scroll: ScrollAccum,
    gestures: Option<gestures::ZwpPointerGesturesV1>,
    pinch: Option<pinch::ZwpPointerGesturePinchV1>,
    pinch_scale: f64,
    pinch_angle: f64,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    manager: Option<manager::WpCursorShapeManagerV1>,
    shape: Option<cursor::WpCursorShapeDeviceV1>,
    serial: u32,
    last_shape: Option<Shape>,
    last_move: Option<Instant>,
    scale: i32,
    max: bool,
    ready: bool,
    waiting: bool,
    suspended: bool,

    event_serial: u32,
    repeat: Option<(u32, Instant)>,
    delay: u64,
    interval: u64,
    group: u32,
    clipboard: Clipboard,
    drops: Clipboard,
    idle: Option<idle::ZwpIdleInhibitManagerV1>,
    inhibitor: Option<inhibitor::ZwpIdleInhibitorV1>,
    #[cfg(feature = "keyboard")]
    keys: Keys,
}
impl Window {
    fn retire_buffers(&mut self) {
        // A frame callback can arrive before release of the previous buffer.
        self.retired
            .extend(self.slots.drain(..).filter(|slot| slot.in_use));
    }
    fn resize(&mut self, w: i32, h: i32, scale: i32) {
        if (self.app.width, self.app.height, self.scale) != (w, h, scale) {
            self.app.width = w;
            self.app.height = h;
            self.scale = scale;
            self.retire_buffers();
            self.last_opaque = None;
            self.app.dirty()
        }
    }
    fn edge(&self) -> Edge {
        let (x, y) = self.app.cursor;
        if self.app.fixed
            || self.max
            || self.app.fullscreen
            || x < 0
            || y < 0
            || !self.model.allow_edge_resize()
        {
            return Edge::None;
        }
        let (l, r, t, b) = (
            x < 5,
            x >= self.app.width - 5,
            y < 5,
            y >= self.app.height - 5,
        );
        match (l, r, t, b) {
            (true, _, true, _) => Edge::TopLeft,
            (true, _, _, true) => Edge::BottomLeft,
            (_, true, true, _) => Edge::TopRight,
            (_, true, _, true) => Edge::BottomRight,
            (true, _, _, _) => Edge::Left,
            (_, true, _, _) => Edge::Right,
            (_, _, true, _) => Edge::Top,
            (_, _, _, true) => Edge::Bottom,
            _ => Edge::None,
        }
    }
    fn update_cursor(&mut self) {
        let Some(dev) = &self.shape else { return };
        let shape = match self.edge() {
            Edge::Left | Edge::Right => Shape::EwResize,
            Edge::Top | Edge::Bottom => Shape::NsResize,
            Edge::TopLeft | Edge::BottomRight => Shape::NwseResize,
            Edge::TopRight | Edge::BottomLeft => Shape::NeswResize,

            _ if !self.model.media_window() && !self.app.fixed && self.app.cursor.1 > 38 => {
                Shape::Text
            }
            _ => Shape::Default,
        };
        if self.serial != 0 && self.last_shape != Some(shape) {
            dev.set_shape(self.serial, shape);
            self.last_shape = Some(shape);
        }
    }
    fn event(&mut self, e: Input) {
        self.model.input(&mut self.app, e);
    }
    fn move_to(&mut self, x: i32, y: i32) {
        self.app.cursor = (x, y);
        self.event(Input::Motion);
    }
    fn action(&mut self, q: &Q) {
        let Some(top) = self.top.as_ref() else { return };
        match std::mem::take(&mut self.app.action) {
            // A drag past the movement threshold cannot be a title-bar double click.
            Action::DragWindow => {
                self.last_move = None;
                if let Some(seat) = &self.seat {
                    top._move(seat, self.event_serial);
                }
            }
            Action::Move => {
                if self
                    .last_move
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(330))
                    && !self.app.fixed
                {
                    if self.max {
                        top.unset_maximized()
                    } else {
                        top.set_maximized()
                    }
                    self.last_move = None;
                } else if let Some(seat) = &self.seat {
                    top._move(seat, self.event_serial);
                    self.last_move = Some(Instant::now());
                }
            }
            Action::Max => {
                if self.max {
                    top.unset_maximized()
                } else {
                    top.set_maximized()
                }
            }
            Action::Raise => {
                if let (Some(manager), Some(surface)) = (&self.activation, &self.surface) {
                    let token = manager.get_activation_token(q, ());
                    token.set_surface(surface);
                    if let Some(seat) = &self.seat
                        && self.event_serial != 0
                    {
                        token.set_serial(self.event_serial, seat)
                    }
                    token.commit()
                }
            }
            Action::Fullscreen(true) => top.set_fullscreen(None),
            Action::Fullscreen(false) => top.unset_fullscreen(),
            Action::Min => top.set_minimized(),
            Action::DragFile(uri) => {
                if let (Some(manager), Some(device), Some(surface)) = (
                    &self.clipboard.manager,
                    &self.clipboard.device,
                    &self.surface,
                ) {
                    let source = manager.create_data_source(q, format!("{uri}\r\n"));
                    source.offer("text/uri-list".into());
                    source.set_actions(ddm::DndAction::Copy);
                    device.start_drag(Some(&source), surface, None, self.event_serial);
                }
            }
            Action::Copy(s) => self.clipboard.copy(q, self.event_serial, s),
            Action::Paste => self.clipboard.paste(),
            Action::None => {}
        }
    }
    fn render(&mut self, q: &Q, preview: Option<&str>) -> Result<bool> {
        // Note: only check active `self.slots` so rapid resizes that move buffers
        // to `self.retired` never deadlock allocation of a new-size slot.
        if !self.ready
            || self.waiting
            || self.suspended
            || !self.app.redraw
            || !can_allocate_slot(self.slots.len(), self.slots.iter().all(|s| s.in_use))
        {
            return Ok(false);
        }
        let s = self.surface.as_ref().unwrap();
        let (w, h) = (self.app.width * self.scale, self.app.height * self.scale);
        let idx = if let Some(i) = self.slots.iter().position(|b| !b.in_use) {
            i
        } else {
            self.slots
                .push(Slot::new(self.shm.as_ref().unwrap(), q, w, h)?);
            self.slots.len() - 1
        };
        let slot = &mut self.slots[idx];
        let fresh = slot.generation == 0;

        // The slot is released by the compositor, and memfd pages are aligned to u32.
        let (head, p, tail) = unsafe { slot.pixels.align_to_mut::<u32>() };
        assert!(head.is_empty() && tail.is_empty());
        self.font.clear_clip();
        let mut canvas = Canvas {
            p,
            w: self.app.width,
            h: self.app.height,
            k: self.scale,
            font: &mut self.font,
        };
        self.model.draw(&self.app, &mut canvas, idx, fresh);
        self.font.clear_clip();
        slot.generation += 1;
        if let Some(path) = preview {
            slot.snapshot(path, w, h)?
        }
        let opaque = self.model.opaque_region(&self.app);
        if self.last_opaque != Some(opaque) {
            if let Some(r) = opaque
                && let Some(comp) = &self.compositor
            {
                let region = comp.create_region(q, ());
                region.add(r.0, r.1, r.2, r.3);
                s.set_opaque_region(Some(&region));
                region.destroy();
            } else {
                s.set_opaque_region(None);
            }
            self.last_opaque = Some(opaque);
        }
        let dmg = if fresh {
            Rect(0, 0, w, h)
        } else {
            self.model
                .damage(&self.app)
                .map(|r| r.scale(self.scale).intersect(Rect(0, 0, w, h)))
                .unwrap_or(Rect(0, 0, w, h))
        };
        if dmg.2 > 0 && dmg.3 > 0 {
            s.damage_buffer(dmg.0, dmg.1, dmg.2, dmg.3);
        }
        s.set_buffer_scale(self.scale);
        s.attach(Some(&slot.handle), 0, 0);
        s.frame(q, ());
        s.commit();
        self.waiting = true;
        slot.in_use = true;
        self.app.redraw = false;
        Ok(true)
    }
}
delegate_noop!(Window:ignore idle::ZwpIdleInhibitManagerV1);
delegate_noop!(Window:ignore inhibitor::ZwpIdleInhibitorV1);
delegate_noop!(Window:ignore activation::XdgActivationV1);
impl Dispatch<token::XdgActivationTokenV1, ()> for Window {
    fn event(
        w: &mut Self,
        obj: &token::XdgActivationTokenV1,
        e: token::Event,
        _: &(),
        _: &Connection,
        _: &Q,
    ) {
        if let token::Event::Done { token } = e
            && let (Some(manager), Some(surface)) = (&w.activation, &w.surface)
        {
            manager.activate(token, surface)
        }
        obj.destroy()
    }
}
delegate_noop!(Window:ignore wl_compositor::WlCompositor);
delegate_noop!(Window:ignore wl_region::WlRegion);
delegate_noop!(Window:ignore wl_shm::WlShm);
delegate_noop!(Window:ignore wl_shm_pool::WlShmPool);
delegate_noop!(Window:ignore manager::WpCursorShapeManagerV1);
delegate_noop!(Window:ignore cursor::WpCursorShapeDeviceV1);
delegate_noop!(Window:ignore frac_mgr::WpFractionalScaleManagerV1);

impl Dispatch<frac_scale::WpFractionalScaleV1, ()> for Window {
    fn event(
        w: &mut Self,
        _: &frac_scale::WpFractionalScaleV1,
        e: frac_scale::Event,
        _: &(),
        _: &Connection,
        _: &Q,
    ) {
        if let frac_scale::Event::PreferredScale { scale } = e {
            w.has_preferred_scale = true;
            let k = ((scale as i32 + 119) / 120).clamp(1, 4);
            w.resize(w.app.width, w.app.height, k);
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for Window {
    fn event(
        w: &mut Self,
        out: &wl_output::WlOutput,
        e: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &Q,
    ) {
        if let wl_output::Event::Scale { factor } = e {
            let k = factor.clamp(1, 4);
            if let Some(entry) = w.outputs.iter_mut().find(|(o, _)| o == out) {
                entry.1 = k;
            }
            if !w.has_preferred_scale {
                let max_k = w.outputs.iter().map(|(_, s)| *s).max().unwrap_or(1);
                w.resize(w.app.width, w.app.height, max_k);
            }
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Window {
    fn event(
        w: &mut Self,
        r: &wl_registry::WlRegistry,
        e: wl_registry::Event,
        _: &(),
        _: &Connection,
        q: &Q,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version: v,
        } = e
        {
            match interface.as_str() {
                "wl_compositor" if v >= 4 => {
                    let comp = r.bind::<wl_compositor::WlCompositor, _, _>(name, v.min(6), q, ());
                    w.surface = Some(comp.create_surface(q, ()));
                    w.compositor = Some(comp);
                }
                "wp_fractional_scale_manager_v1" => {
                    w.frac_mgr = Some(r.bind(name, 1, q, ()));
                }
                "wl_output" if v >= 2 => {
                    let out = r.bind::<wl_output::WlOutput, _, _>(name, v.min(4), q, ());
                    w.outputs.push((out, 1));
                }
                "wl_data_device_manager" if !w.app.fixed && v >= 3 => {
                    w.clipboard.manager = Some(r.bind(name, 3, q, ()))
                }
                "zwp_idle_inhibit_manager_v1" if w.model.media_window() => {
                    w.idle = Some(r.bind(name, 1, q, ()))
                }
                "zwp_pointer_gestures_v1" if w.model.media_window() => {
                    w.gestures = Some(r.bind(name, 1, q, ()))
                }
                "xdg_activation_v1" if w.model.media_window() => {
                    w.activation = Some(r.bind(name, 1, q, ()))
                }
                "wl_shm" => w.shm = Some(r.bind(name, 1, q, ())),
                "xdg_wm_base" => w.wm = Some(r.bind(name, v.min(6), q, ())),
                "wl_seat" if w.seat.is_none() => w.seat = Some(r.bind(name, v.min(8), q, ())),
                "wp_cursor_shape_manager_v1" => w.manager = Some(r.bind(name, 1, q, ())),
                _ => (),
            }
        }
    }
}
impl Dispatch<wl_surface::WlSurface, ()> for Window {
    fn event(
        w: &mut Self,
        _: &wl_surface::WlSurface,
        e: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &Q,
    ) {
        match e {
            wl_surface::Event::PreferredBufferScale { factor } => {
                w.has_preferred_scale = true;
                w.resize(w.app.width, w.app.height, factor.clamp(1, 4))
            }
            wl_surface::Event::Enter { output } if !w.has_preferred_scale => {
                if let Some(&(_, k)) = w.outputs.iter().find(|(o, _)| *o == output) {
                    w.resize(w.app.width, w.app.height, k);
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<wl_buffer::WlBuffer, ()> for Window {
    fn event(
        w: &mut Self,
        b: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &Q,
    ) {
        if let Some(s) = w.slots.iter_mut().find(|s| s.handle == *b) {
            s.in_use = false
        } else {
            w.retired.retain(|slot| slot.handle != *b);
        }
    }
}
impl Dispatch<wl_callback::WlCallback, ()> for Window {
    fn event(
        w: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &Q,
    ) {
        w.waiting = false
    }
}
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Window {
    fn event(
        _: &mut Self,
        b: &xdg_wm_base::XdgWmBase,
        e: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &Q,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = e {
            b.pong(serial)
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for Window {
    fn event(
        w: &mut Self,
        x: &xdg_surface::XdgSurface,
        e: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &Q,
    ) {
        if let xdg_surface::Event::Configure { serial } = e {
            x.ack_configure(serial);
            w.ready = true;
            w.app.dirty()
        }
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Window {
    fn event(
        w: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        e: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &Q,
    ) {
        match e {
            xdg_toplevel::Event::Close => w.model.request_close(&mut w.app),
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let has = |s: xdg_toplevel::State| {
                    states
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .copied()
                        .any(|b| b == (s as u32).to_ne_bytes())
                };
                w.max = has(xdg_toplevel::State::Maximized);
                w.app.max = w.max;
                w.app.fullscreen = has(xdg_toplevel::State::Fullscreen);
                let prev_suspended = w.suspended;
                w.suspended = has(xdg_toplevel::State::Suspended);
                w.app.suspended = w.suspended;
                if prev_suspended != w.suspended {
                    w.model.suspended(&mut w.app, w.suspended);
                }
                w.app.dirty();
                if !w.app.fixed && width > 0 && height > 0 {
                    w.resize(
                        width.clamp(w.app.min.0, 8192),
                        height.clamp(w.app.min.1, 8192),
                        w.scale,
                    )
                }
            }
            xdg_toplevel::Event::ConfigureBounds { width, height } => {
                w.model.configure_bounds(width, height, w.scale);
                if !w.app.fixed && !w.ready && width > 0 && height > 0 {
                    w.resize(
                        width.clamp(w.app.min.0, w.app.width),
                        height.clamp(w.app.min.1, w.app.height),
                        w.scale,
                    )
                }
            }
            _ => (),
        }
    }
}
impl Dispatch<wl_seat::WlSeat, ()> for Window {
    fn event(w: &mut Self, s: &wl_seat::WlSeat, e: wl_seat::Event, _: &(), _: &Connection, q: &Q) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = e
        {
            if caps.contains(wl_seat::Capability::Pointer) {
                if w.pointer.is_none() {
                    let p = s.get_pointer(q, ());
                    w.shape = w.manager.as_ref().map(|m| m.get_pointer(&p, q, ()));
                    w.pinch = w.gestures.as_ref().map(|g| g.get_pinch_gesture(&p, q, ()));
                    w.pointer = Some(p)
                }
            } else if let Some(p) = w.pointer.take() {
                if let Some(g) = w.pinch.take() {
                    g.destroy()
                }
                if let Some(d) = w.shape.take() {
                    d.destroy()
                }
                if p.version() >= 3 {
                    p.release()
                }
            }
            if w.model.media_window() && caps.contains(wl_seat::Capability::Touch) {
                if w.touch.is_none() {
                    w.touch = Some(s.get_touch(q, ()))
                }
            } else if let Some(t) = w.touch.take() {
                w.contacts.clear();
                if t.version() >= 3 {
                    t.release()
                }
            }
            if caps.contains(wl_seat::Capability::Keyboard) {
                if w.keyboard.is_none() {
                    w.keyboard = Some(s.get_keyboard(q, ()))
                }
            } else if let Some(k) = w.keyboard.take() {
                if k.version() >= 3 {
                    k.release()
                }
            }
        }
    }
}
delegate_noop!(Window:ignore gestures::ZwpPointerGesturesV1);
impl Dispatch<pinch::ZwpPointerGesturePinchV1, ()> for Window {
    fn event(
        w: &mut Self,
        _: &pinch::ZwpPointerGesturePinchV1,
        e: pinch::Event,
        _: &(),
        _: &Connection,
        _: &Q,
    ) {
        match e {
            pinch::Event::Begin { .. } => {
                w.pinch_scale = 1.;
                w.pinch_angle = 0.;
            }
            pinch::Event::Update {
                scale, rotation, ..
            } if scale > 0. => {
                w.model.pinch(&mut w.app, scale / w.pinch_scale, 0);
                w.pinch_scale = scale;
                w.pinch_angle += rotation;
            }
            pinch::Event::End { cancelled: 0, .. } => {
                w.model
                    .pinch(&mut w.app, 1., (w.pinch_angle / 90.).round() as i32);
            }
            _ => {}
        }
    }
}
impl Dispatch<wl_touch::WlTouch, ()> for Window {
    fn event(
        w: &mut Self,
        _: &wl_touch::WlTouch,
        e: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &Q,
    ) {
        use wl_touch::Event::*;
        match e {
            Down {
                serial, id, x, y, ..
            } => {
                w.event_serial = serial;
                if w.contacts.is_empty() {
                    w.multitouch = false;
                    w.dragged = false;
                    w.origin = (x as i32, y as i32);
                    w.move_to(w.origin.0, w.origin.1);
                } else {
                    if w.dragged {
                        w.event(Input::Button(272, false));
                        w.dragged = false
                    }
                    w.multitouch = true;
                    w.pinch_angle = 0.;
                }
                w.contacts.push((id, x, y))
            }
            Motion { id, x, y, .. } => {
                let Some(index) = w.contacts.iter().position(|(i, _, _)| *i == id) else {
                    return;
                };
                let (_, ox, oy) = w.contacts[index];
                w.contacts[index] = (id, x, y);
                if w.contacts.len() == 2 {
                    let (_, px, py) = w.contacts[1 - index];
                    let before = (ox - px).hypot(oy - py);
                    let after = (x - px).hypot(y - py);
                    if before > 5. && after > 5. {
                        let delta = (y - py).atan2(x - px) - (oy - py).atan2(ox - px);
                        w.pinch_angle += (delta.to_degrees() + 180.).rem_euclid(360.) - 180.;
                        w.app.cursor = (((x + px) / 2.) as i32, ((y + py) / 2.) as i32);
                        w.model.pinch(&mut w.app, after / before, 0);
                    }
                } else if !w.multitouch {
                    if !w.dragged
                        && w.model.touch_pan()
                        && ((x - w.origin.0 as f64).abs() + (y - w.origin.1 as f64).abs()) > 5.
                    {
                        w.app.cursor = w.origin;
                        w.event(Input::Button(272, true));
                        w.dragged = true;
                    }
                    w.move_to(x as i32, y as i32);
                }
            }
            Up { id, .. } => {
                if w.contacts.len() == 2 && w.multitouch {
                    w.model
                        .pinch(&mut w.app, 1., (w.pinch_angle / 90.).round() as i32)
                }
                w.contacts.retain(|(i, _, _)| *i != id);
                if w.contacts.is_empty() && !w.multitouch {
                    let dx = w.app.cursor.0 - w.origin.0;
                    let dy = w.app.cursor.1 - w.origin.1;
                    if w.dragged {
                        w.event(Input::Button(272, false))
                    } else if dx.abs() > 48 && dx.abs() > dy.abs() {
                        w.model.swipe(&mut w.app, dx)
                    } else if dx.abs() + dy.abs() < 24 {
                        w.event(Input::Button(272, true));
                        w.event(Input::Button(272, false))
                    }
                }
            }
            Cancel => {
                if w.dragged {
                    w.event(Input::Button(272, false))
                }
                w.contacts.clear();
                w.dragged = false;
            }
            _ => {}
        }
    }
}
impl Dispatch<wl_pointer::WlPointer, ()> for Window {
    fn event(
        w: &mut Self,
        p: &wl_pointer::WlPointer,
        e: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &Q,
    ) {
        use wl_pointer::Event::*;
        match e {
            Enter {
                serial,
                surface_x,
                surface_y,
                ..
            } => {
                w.serial = serial;
                w.last_shape = None;
                w.scroll.reset();
                w.move_to(surface_x as i32, surface_y as i32)
            }
            Motion {
                surface_x,
                surface_y,
                ..
            } => w.move_to(surface_x as i32, surface_y as i32),
            Leave { .. } => {
                w.serial = 0;
                w.scroll.reset();
                w.app.cursor = (-1, -1);
                w.event(Input::PointerLeave)
            }
            Button {
                serial,
                button,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                w.event_serial = serial;
                if button == 272 && w.edge() != Edge::None {
                    if let (Some(top), Some(seat)) = (&w.top, &w.seat) {
                        top.resize(seat, serial, w.edge());
                    }
                } else {
                    w.event(Input::Button(button, true));
                }
            }
            Button { button, .. } => w.event(Input::Button(button, false)),
            AxisValue120 {
                axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
                value120,
            } if value120 != 0 => {
                w.scroll.queue_120(value120);
            }
            Axis {
                axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
                value,
                ..
            } if value != 0. => {
                w.scroll.queue_axis(value);
                if p.version() < 5 {
                    let (_, axis) = w.scroll.flush_frame();
                    if let Some(dy) = axis && !w.model.smooth_scroll(&mut w.app, dy) {
                        let steps = w.scroll.push_axis_detent(dy);
                        if steps != 0 {
                            w.event(Input::Wheel(steps));
                        }
                    }
                }
            }
            AxisStop {
                axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
                ..
            } => w.scroll.reset(),
            Frame => {
                let (steps120, axis) = w.scroll.flush_frame();
                if steps120 != 0 {
                    w.event(Input::Wheel(steps120));
                } else if let Some(dy) = axis && !w.model.smooth_scroll(&mut w.app, dy) {
                    let steps = w.scroll.push_axis_detent(dy);
                    if steps != 0 {
                        w.event(Input::Wheel(steps));
                    }
                }
            }
            _ => (),
        }
        w.update_cursor();
    }
}

#[derive(Default)]
struct Clipboard {
    manager: Option<ddm::WlDataDeviceManager>,
    device: Option<dd::WlDataDevice>,
    offer: Option<offer::WlDataOffer>,
    active_offer: Option<offer::WlDataOffer>,
    reader: Option<UnixStream>,
    buf: Vec<u8>,
}
const MIME: &str = "text/plain;charset=utf-8";
impl Clipboard {
    fn copy(&mut self, q: &Q, serial: u32, text: String) {
        if let (Some(m), Some(d)) = (&self.manager, &self.device) {
            let s = m.create_data_source(q, text);
            s.offer(MIME.into());
            s.offer("text/plain".into());
            d.set_selection(Some(&s), serial);
        }
    }
    fn paste(&mut self) {
        if let Some(o) = &self.offer {
            let Some(mime) = o.data::<Mime>().and_then(|d| d.text.lock().ok()?.clone()) else {
                return;
            };
            if let Ok((r, w)) = UnixStream::pair() {
                if r.set_nonblocking(true).is_err() {
                    return;
                }
                o.receive(mime, w.as_fd());
                self.reader = Some(r);
                self.buf.clear();
            }
        }
    }
    fn poll(&mut self, fds: &mut Vec<libc::pollfd>) -> Option<String> {
        let r = self.reader.as_mut()?;
        let mut bytes = [0; 8192];
        loop {
            match r.read(&mut bytes) {
                Ok(0) => {
                    self.reader = None;
                    if let Some(o) = self.active_offer.take() {
                        o.finish();
                        o.destroy();
                    }
                    return Some(String::from_utf8_lossy(&self.buf).into_owned());
                }
                Ok(n) if self.buf.len() + n <= 16 * 1024 * 1024 => {
                    self.buf.extend_from_slice(&bytes[..n])
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    fds.push(libc::pollfd {
                        fd: r.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    });
                    return None;
                }
                _ => {
                    self.reader = None;
                    if let Some(o) = self.active_offer.take() {
                        o.destroy();
                    }
                    return None;
                }
            }
        }
    }
}
delegate_noop!(Window:ignore ddm::WlDataDeviceManager);
impl Dispatch<ds::WlDataSource, String> for Window {
    fn event(
        _: &mut Self,
        s: &ds::WlDataSource,
        e: ds::Event,
        data: &String,
        _: &Connection,
        _: &Q,
    ) {
        match e {
            ds::Event::Send { fd, .. } => {
                let body = data.clone();
                std::thread::spawn(move || {
                    let _ = File::from(fd).write_all(body.as_bytes());
                });
            }
            ds::Event::Cancelled | ds::Event::DndFinished => s.destroy(),
            _ => (),
        }
    }
}
#[derive(Default)]
struct Mime {
    text: std::sync::Mutex<Option<String>>,
    uri: std::sync::atomic::AtomicBool,
}
impl Dispatch<offer::WlDataOffer, Mime> for Window {
    fn event(
        _: &mut Self,
        _: &offer::WlDataOffer,
        e: offer::Event,
        data: &Mime,
        _: &Connection,
        _: &Q,
    ) {
        if let offer::Event::Offer { mime_type } = e {
            if mime_type == "text/uri-list" {
                data.uri.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let mut m = data.text.lock().unwrap();
            if mime_type == MIME || (m.is_none() && mime_type == "text/plain") {
                *m = Some(mime_type)
            }
        }
    }
}
impl Dispatch<dd::WlDataDevice, ()> for Window {
    fn event(w: &mut Self, _: &dd::WlDataDevice, e: dd::Event, _: &(), _: &Connection, _: &Q) {
        match e {
            dd::Event::Selection { id } => {
                if let Some(old) = w.clipboard.offer.take() {
                    old.destroy()
                }
                w.clipboard.offer = id;
            }
            dd::Event::Enter {
                id: Some(o),
                serial,
                ..
            } => {
                if w.model.media_window()
                    && o.data::<Mime>()
                        .is_some_and(|m| m.uri.load(std::sync::atomic::Ordering::Relaxed))
                {
                    o.accept(serial, Some("text/uri-list".into()));
                    o.set_actions(ddm::DndAction::Copy, ddm::DndAction::Copy);
                    if let Some(old) = w.drops.offer.replace(o) {
                        old.destroy();
                    }
                } else {
                    o.destroy()
                }
            }
            dd::Event::Leave => {
                if let Some(o) = w.drops.offer.take() {
                    o.destroy()
                }
            }
            dd::Event::Drop => {
                if let Some(o) = w.drops.offer.take() {
                    if let Some(old) = w.drops.active_offer.take() {
                        old.destroy();
                    }
                    if let Ok((r, s)) = UnixStream::pair()
                        && r.set_nonblocking(true).is_ok()
                    {
                        o.receive("text/uri-list".into(), s.as_fd());
                        w.drops.reader = Some(r);
                        w.drops.buf.clear();
                        // Keep offer alive until EOF so strict sources (Chromium/GTK4/Dolphin)
                        // do not abort the transfer before the pipe is drained.
                        w.drops.active_offer = Some(o);
                    } else {
                        o.destroy();
                    }
                }
            }
            _ => (),
        }
    }
    wayland_client::event_created_child!(Window,dd::WlDataDevice,[0=>(offer::WlDataOffer,Mime::default())]);
}

#[cfg(feature = "keyboard")]
use kbvm::{
    lookup::LookupTable,
    xkb::{
        Context,
        compose::{ComposeTable, FeedResult, State},
    },
};
#[cfg(feature = "keyboard")]
#[derive(Default)]
struct Keys {
    bytes: Vec<u8>,
    table: Option<LookupTable>,
    compose: Option<(ComposeTable, State)>,
}
impl Window {
    #[cfg_attr(not(feature = "keyboard"), allow(unused_mut))]
    fn press(&mut self, key: u32, repeat: bool) {
        let mut text = String::new();
        let mut repeats = !matches!(key, 29 | 42 | 54 | 56 | 97 | 100 | 125 | 126);
        #[cfg(feature = "keyboard")]
        {
            use kbvm::{GroupIndex, Keycode, ModifierMask};
            let keys = &mut self.keys;
            if keys.table.is_none() && !keys.bytes.is_empty() {
                let ctx = Context::default();
                if let Ok(map) = ctx.keymap_from_bytes(Vec::new(), None, &keys.bytes) {
                    keys.table = Some(map.to_builder().build_lookup_table());
                }
                keys.bytes = Vec::new();
            }
            if let Some(t) = &keys.table {
                let k = Keycode::from_evdev(key);
                repeats = t.repeats(k);
                // When Ctrl is held, strip Ctrl (4) and Alt/Mod1 (8) from the lookup mask so
                // shortcuts like Ctrl+Q and Ctrl+Alt+S yield the layout's base character while
                // preserving AltGr (Mod5 = 128) for normal typing like `[` / `]` on Spanish layouts.
                let lookup_mods = ModifierMask(if self.app.ctrl() {
                    self.app.mods & !(4 | 8)
                } else {
                    self.app.mods
                });
                for p in t.lookup(GroupIndex(self.group), lookup_mods, k) {
                    let sym = p.keysym();
                    if !self.app.ctrl() {
                        if keys.compose.is_none()
                            && (sym.0 == 0xff20 || (0xfe50..=0xfe93).contains(&sym.0))
                        {
                            keys.compose = Context::default()
                                .compose_table_builder()
                                .build(Vec::new())
                                .map(|t| {
                                    let state = t.create_state();
                                    (t, state)
                                });
                        }
                        if let Some((t, state)) = &mut keys.compose {
                            match t.feed(state, sym) {
                                Some(FeedResult::Pending | FeedResult::Aborted) => return,
                                Some(FeedResult::Composed {
                                    string: Some(s), ..
                                }) => {
                                    text.push_str(s);
                                    continue;
                                }
                                _ => (),
                            }
                        }
                    }
                    if let Some(ch) = p.char() {
                        text.push(ch)
                    }
                }
            }
        }
        self.app.repeat = repeat;
        self.event(Input::Key(key, text));
        self.app.repeat = false;
        if !repeat && repeats && !matches!(key, 28 | 96) && self.interval != 0 {
            self.repeat = Some((key, Instant::now() + Duration::from_millis(self.delay)));
        }
    }
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for Window {
    fn event(
        w: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        e: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &Q,
    ) {
        use wl_keyboard::Event::*;
        match e {
            #[cfg(feature = "keyboard")]
            Keymap { fd, size, .. } => {
                use std::os::unix::fs::FileExt;
                // SCM_RIGHTS can share the file position with other clients.
                // Read the entire keymap at offset zero without moving it.
                let mut bytes = vec![0; size.min(8 << 20) as usize];
                if size <= 8 << 20 && File::from(fd).read_exact_at(&mut bytes, 0).is_ok() {
                    if bytes.last() == Some(&0) {
                        bytes.pop();
                    }
                    w.keys = Keys {
                        bytes,
                        ..Keys::default()
                    };
                }
            }
            Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                w.app.mods = mods_depressed | mods_latched | mods_locked;
                w.group = group;
            }
            RepeatInfo { rate, delay } => {
                w.delay = delay.max(1) as u64;
                w.interval = if rate <= 0 {
                    0
                } else {
                    (1000 / rate).max(1) as u64
                };
            }
            Key {
                serial,
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => {
                w.event_serial = serial;
                w.press(key, false);
            }
            Key { key, .. } if w.repeat.is_some_and(|x| x.0 == key) => w.repeat = None,
            Enter { .. } => {
                w.app.focus = true;
                w.event(Input::Focus(true));
            }
            Leave { .. } => {
                w.app.focus = false;
                w.repeat = None;
                w.app.mods = 0;
                w.event(Input::Focus(false));
            }
            _ => (),
        }
    }
}
use wayland_client::backend::WaylandError;
fn ready<T>(
    result: std::result::Result<T, WaylandError>,
) -> std::result::Result<Option<T>, WaylandError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(e),
    }
}
pub fn run(model: impl App + 'static, opt: Options) -> Result<()> {
    let conn = Connection::connect_to_env()?;
    let mut queue = conn.new_event_queue::<Window>();
    let q = queue.handle();
    conn.display().get_registry(&q, ());
    conn.flush()?;
    let app = Ui {
        width: opt.size.0,
        height: opt.size.1,
        min: opt.min,
        fixed: opt.fixed,
        cursor: (-1, -1),
        mods: 0,
        max: false,
        fullscreen: false,
        suspended: false,
        repeat: false,
        quit: false,
        redraw: true,
        action: Action::None,
        focus: false,
    };
    let mono = !opt.fixed && !model.media_window();
    let mut w = Window {
        app,
        model: Box::new(model),
        font: Type::new(mono),
        slots: vec![],
        retired: vec![],
        compositor: None,
        frac_mgr: None,
        frac_scale: None,
        outputs: Vec::new(),
        has_preferred_scale: false,
        last_opaque: None,
        activation: None,
        wm: None,
        surface: None,
        shm: None,
        top: None,
        seat: None,
        touch: None,
        contacts: Vec::new(),
        origin: (0, 0),
        multitouch: false,
        dragged: false,
        pointer: None,
        scroll: ScrollAccum::default(),
        gestures: None,
        pinch: None,
        pinch_scale: 1.,
        pinch_angle: 0.,
        keyboard: None,
        manager: None,
        shape: None,
        serial: 0,
        last_shape: None,
        last_move: None,
        scale: 1,
        max: false,
        ready: false,
        waiting: false,
        suspended: false,
        event_serial: 0,
        repeat: None,
        delay: 400,
        interval: 35,
        group: 0,
        clipboard: Clipboard::default(),
        drops: Clipboard::default(),
        idle: None,
        inhibitor: None,
        #[cfg(feature = "keyboard")]
        keys: Keys::default(),
    };
    queue.roundtrip(&mut w)?;
    if let (Some(m), Some(s)) = (&w.clipboard.manager, &w.seat) {
        w.clipboard.device = Some(m.get_data_device(s, &q, ()));
    }
    let surf = w.surface.as_ref().ok_or("Falta wl_compositor")?;
    if let Some(mgr) = &w.frac_mgr {
        w.frac_scale = Some(mgr.get_fractional_scale(surf, &q, ()));
    }
    if w.shm.is_none() {
        return Err("Falta wl_shm".into());
    }
    let xdg =
        w.wm.as_ref()
            .ok_or("Falta xdg-shell")?
            .get_xdg_surface(surf, &q, ());
    let top = xdg.get_toplevel(&q, ());
    top.set_title(opt.title.into());
    top.set_app_id(opt.id.into());
    top.set_min_size(opt.min.0, opt.min.1);
    w.top = Some(top);
    surf.commit();
    let mut fds = Vec::with_capacity(8);
    let mut dims = opt.size;
    let mut finishing = false;
    loop {
        queue.dispatch_pending(&mut w)?;
        if w.app.quit {
            break;
        }
        fds.clear();
        let now = Instant::now();
        if let Some(s) = w.drops.poll(&mut fds) {
            w.model.drop_files(&mut w.app, s);
        }
        if let Some(s) = w.clipboard.poll(&mut fds) {
            w.event(Input::Paste(s))
        }
        if let Some((key, t)) = w.repeat
            && now >= t
        {
            w.press(key, true);
            w.repeat = Some((key, now + Duration::from_millis(w.interval)));
        }
        w.action(&q);
        let mut until = w.model.tick(&mut w.app, now, &mut fds);
        w.action(&q);
        if w.app.quit {
            break;
        }
        if !w.suspended && w.model.inhibit_idle() {
            if w.inhibitor.is_none()
                && let (Some(manager), Some(surface)) = (&w.idle, &w.surface)
            {
                w.inhibitor = Some(manager.create_inhibitor(surface, &q, ()));
            }
        } else if let Some(inhibitor) = w.inhibitor.take() {
            inhibitor.destroy()
        }
        if let Some((_, t)) = w.repeat {
            until = until.min(t)
        }
        if dims != (w.app.width, w.app.height) {
            dims = (w.app.width, w.app.height);
            w.retire_buffers();
            w.last_opaque = None;
            w.app.dirty();
            if opt.fixed {
                let top = w.top.as_ref().unwrap();
                top.set_min_size(dims.0, dims.1);
                top.set_max_size(dims.0, dims.1);
            }
        }
        let mut preview = None;
        if let Some((time, p)) = &opt.preview {
            if now >= *time {
                w.app.dirty();
                preview = Some(p.as_str())
            } else {
                until = until.min(*time)
            }
        }
        if !finishing && w.render(&q, preview)? {
            finishing = opt.bench.is_some() || preview.is_some();
        }
        // Only request POLLOUT when the compositor has applied backpressure.
        let blocked = ready(conn.flush())?.is_none();
        if finishing && !blocked {
            if let Some(start) = opt.bench {
                println!("{:.4}", start.elapsed().as_secs_f64() * 1000.);
            }
            break;
        }
        let Some(guard) = conn.prepare_read() else {
            continue;
        };
        fds.push(libc::pollfd {
            fd: guard.connection_fd().as_raw_fd(),
            events: libc::POLLIN | if blocked { libc::POLLOUT } else { 0 },
            revents: 0,
        });
        let ms = (until
            .saturating_duration_since(Instant::now())
            .as_secs_f64()
            * 1000.)
            .ceil() as i32;
        // All fds are owned by the app, clipboard or connection during poll.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, ms) } < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.into());
        }
        let events = fds.last().unwrap().revents;
        if events & libc::POLLNVAL != 0 {
            return Err(io::Error::from_raw_os_error(libc::EBADF).into());
        }
        let closed = events & (libc::POLLHUP | libc::POLLERR) != 0;
        // delete_id messages and partial packets need not produce a user event.
        if (events & libc::POLLIN != 0 || closed) && ready(guard.read())?.is_none() && closed {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe).into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_retire_does_not_deadlock() {
        // After retire_buffers(), slots is empty while retired may have >= 2 buffers.
        // can_allocate_slot must STILL allow allocating a fresh slot!
        assert!(can_allocate_slot(0, true));
        assert!(can_allocate_slot(1, true));
        assert!(can_allocate_slot(2, false));
        assert!(!can_allocate_slot(2, true));
    }

    #[test]
    fn high_res_scroll_accumulates_detents() {
        let mut s = ScrollAccum::default();
        // High-res wheel sending 4 x 30 = 120 (1 detent), with Axis arriving BEFORE AxisValue120
        for i in 0..4 {
            s.queue_axis(3.75);
            s.queue_120(30);
            let (steps, axis) = s.flush_frame();
            assert!(axis.is_none(), "Axis must be ignored when AxisValue120 is present in the same frame");
            assert_eq!(steps, if i == 3 { 1 } else { 0 });
        }
        // Standard mouse wheel: Axis(15.0) before AxisValue120(120) must emit EXACTLY 1 step (no double scroll)
        s.queue_axis(15.0);
        s.queue_120(120);
        assert_eq!(s.flush_frame(), (1, None));
        // Smooth touchpad without v120: micro-deltas accumulate until 15.0
        for _ in 0..14 {
            s.queue_axis(1.0);
            let (steps, axis) = s.flush_frame();
            assert_eq!(steps, 0);
            assert_eq!(s.push_axis_detent(axis.unwrap()), 0);
        }
        s.queue_axis(1.0);
        let (_, axis) = s.flush_frame();
        assert_eq!(s.push_axis_detent(axis.unwrap()), 1);
    }
}
