//! The same hit regions drive keyboard navigation and the AT-SPI bridge.
use super::*;
use accesskit::{
    Action as A, ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, Node,
    NodeId, Role, TreeId, TreeInfo, TreeUpdate,
};
use std::{
    os::{fd::AsRawFd, unix::net::UnixDatagram},
    sync::Arc,
};
pub trait Media: App {
    fn natural(&self) -> Option<(u32, u32)>;
    fn fullscreen(&self) -> bool;
    fn controls(&self) -> &Controls;
    fn description(&self) -> String;
}
struct Bridge(Arc<UnixDatagram>);
impl ActivationHandler for Bridge {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        let _ = self.0.send(&[0]);
        None
    }
}
impl ActionHandler for Bridge {
    fn do_action(&mut self, r: ActionRequest) {
        let id = r.target_node.0;
        if id > 0 && id < 255 && matches!(r.action, A::Focus | A::Click) {
            let _ = self.0.send(&[id as u8, (r.action == A::Click) as u8]);
        }
    }
}
impl DeactivationHandler for Bridge {
    fn deactivate_accessibility(&mut self) {}
}
pub struct Accessible<M> {
    app: M,
    windows: Option<windows::Windows>,
    sizing: windows::Sizing,
    video: bool,
    adapter: accesskit_unix::Adapter,
    rx: UnixDatagram,
    focus: Option<usize>,
}
impl<M: Media> Accessible<M> {
    pub fn new(app: M, id: &str) -> Fallible<Self> {
        let (rx, tx) = UnixDatagram::pair()?;
        rx.set_nonblocking(true)?;
        tx.set_nonblocking(true)?;
        let tx = Arc::new(tx);
        Ok(Self {
            windows: windows::Windows::register(id),
            sizing: Default::default(),
            video: id == "org.zero.Video",
            adapter: accesskit_unix::Adapter::new(
                Bridge(tx.clone()),
                Bridge(tx.clone()),
                Bridge(tx),
            ),
            app,
            rx,
            focus: None,
        })
    }
    fn click(&mut self, u: &mut Ui, i: usize) {
        if let Some(&(r, _)) = self.app.controls().0.get(i) {
            let saved = u.cursor;
            u.cursor = r.mid();
            self.app.input(u, Input::Button(272, true));
            self.app.input(u, Input::Button(272, false));
            u.cursor = saved;
            self.focus = None;
        }
    }
}
fn label(id: &str) -> &str {
    match id {
        "menu" => "Menú principal",
        "info" => "Propiedades",
        "full" => "Pantalla completa",
        "max" => "Maximizar",
        "min" => "Minimizar",
        "close" => "Cerrar",
        "crop" => "Editar imagen",
        "play" => "Reproducir o pausar",
        "prev" => "Imagen anterior",
        "next" => "Imagen siguiente",
        "zoom" => "Opciones de zoom",
        "zoom-in" => "Ampliar",
        "mute" => "Silenciar o activar sonido",
        "settings" => "Opciones de reproducción",
        "audio" => "Idioma",
        "subs" => "Subtítulos",
        "repeat" => "Repetir",
        "volume" => "Volumen",
        "seek" => "Posición de reproducción",
        "level" => "Ajustar volumen",
        "folder" => "Abrir carpeta",
        "back" => "Retroceder diez segundos",
        "forward" => "Avanzar diez segundos",
        _ => id,
    }
}
fn tree<M: Media>(app: &M, focus: Option<usize>) -> TreeUpdate {
    let mut root = Node::new(Role::Window);
    root.set_label(app.description());
    let mut nodes = vec![];
    let mut focused = NodeId(0);
    let controls = app.controls();
    for (i, &(r, key)) in controls.0.iter().enumerate().skip(controls.start()) {
        if matches!(key, "move" | "noop") {
            continue;
        }
        let id = NodeId(i as u64 + 1);
        let mut node = Node::new(if key.is_empty() {
            Role::Label
        } else {
            Role::Button
        });
        let name = controls
            .1
            .get(&i)
            .map_or_else(|| label(key), String::as_str);
        node.set_label(name);
        node.set_bounds(accesskit::Rect {
            x0: r.0 as _,
            y0: r.1 as _,
            x1: (r.0 + r.2) as _,
            y1: (r.1 + r.3) as _,
        });
        if !key.is_empty() {
            node.add_action(A::Click);
            node.add_action(A::Focus)
        }
        if focus == Some(i) {
            focused = id
        }
        root.push_child(id);
        nodes.push((id, node))
    }
    nodes.push((NodeId(0), root));
    TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: focused,
    }
}
impl<M: Media> App for Accessible<M> {
    fn configure_bounds(&mut self, w: i32, h: i32, k: i32) {
        self.sizing.bounds = (w, h, k)
    }
    fn allow_edge_resize(&self) -> bool {
        self.app.allow_edge_resize()
    }
    fn media_window(&self) -> bool {
        true
    }
    fn opaque_region(&self, u: &Ui) -> Option<Rect> {
        if u.max || u.fullscreen || self.app.fullscreen() {
            Some(Rect(0, 0, u.width, u.height))
        } else {
            self.app.opaque_region(u)
        }
    }
    fn damage(&self, u: &Ui) -> Option<Rect> {
        self.app.damage(u)
    }
    fn smooth_scroll(&mut self, u: &mut Ui, dy: f64) -> bool {
        self.app.smooth_scroll(u, dy)
    }
    fn suspended(&mut self, u: &mut Ui, suspended: bool) {
        self.app.suspended(u, suspended)
    }
    fn request_close(&mut self, u: &mut Ui) {
        self.app.request_close(u)
    }
    fn touch_pan(&self) -> bool {
        self.app.touch_pan()
    }
    fn swipe(&mut self, u: &mut Ui, dx: i32) {
        self.app.swipe(u, dx)
    }
    fn inhibit_idle(&self) -> bool {
        self.app.inhibit_idle()
    }
    fn pinch(&mut self, u: &mut Ui, f: f64, t: i32) {
        self.app.pinch(u, f, t)
    }
    fn drop_files(&mut self, u: &mut Ui, s: String) {
        self.app.drop_files(u, s)
    }
    fn input(&mut self, u: &mut Ui, e: Input) {
        match &e {
            Input::Key(k, text)
                if u.ctrl()
                    && !u.alt()
                    && !u.super_key()
                    && (text.eq_ignore_ascii_case("q") || (text.is_empty() && *k == 16)) =>
            {
                if let Some(w) = &self.windows {
                    w.close_others()
                }
                self.app.request_close(u);
                return;
            }
            Input::Key(15, _) => {
                self.app.input(u, Input::Motion);
                u.dirty();
                let controls = self.app.controls();
                let ids: Vec<_> = controls
                    .0
                    .iter()
                    .enumerate()
                    .skip(controls.start())
                    .filter_map(|(i, (_, id))| (!matches!(*id, "move" | "noop" | "")).then_some(i))
                    .collect();
                if !ids.is_empty() {
                    let n = ids.len();
                    let current = ids.iter().position(|i| Some(*i) == self.focus);
                    let next = if u.shift() {
                        (current.unwrap_or(0) + n - 1) % n
                    } else {
                        current.map_or(0, |i| (i + 1) % n)
                    };
                    self.focus = Some(ids[next]);
                    u.dirty()
                }
                return;
            }
            Input::Key(28 | 57, _) if self.focus.is_some() => {
                self.click(u, self.focus.unwrap());
                return;
            }
            Input::Focus(f) => self.adapter.update_window_focus_state(*f),
            Input::PointerLeave | Input::Button(..) | Input::Key(..) => self.focus = None,
            _ => {}
        }
        self.app.input(u, e)
    }
    fn draw(&mut self, u: &Ui, c: &mut Canvas, slot: usize, fresh: bool) {
        self.app.draw(u, c, slot, fresh);
        if self.app.controls().0.is_empty() {
            self.focus = None;
        }
        if let Some(i) = self.focus
            && let Some((r, _)) = self.app.controls().0.get(i)
        {
            c.rect(Rect(r.0 + 4, r.1 + r.3 - 3, r.2 - 8, 2), ACCENT)
        }
        if !u.max && !u.fullscreen && !self.app.fullscreen() {
            window_corners(c)
        }
        self.adapter
            .update_if_active(|| tree(&self.app, self.focus))
    }
    fn tick(&mut self, u: &mut Ui, now: Instant, fds: &mut Vec<libc::pollfd>) -> Instant {
        fds.push(libc::pollfd {
            fd: self.rx.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        let mut buf = [0; 2];
        while let Ok(n) = self.rx.recv(&mut buf) {
            if n == 2 && buf[0] > 0 {
                let i = buf[0] as usize - 1;
                self.focus = Some(i);
                if buf[1] == 1 {
                    self.click(u, i)
                }
            }
            u.dirty()
        }
        if self.windows.as_ref().is_some_and(|w| w.closing(fds)) {
            self.app.request_close(u)
        }
        let next = self.app.tick(u, now, fds);
        self.sizing
            .update(u, self.app.natural(), self.video, self.app.fullscreen());
        next
    }
}
