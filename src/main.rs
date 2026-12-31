mod mpris;
mod player;
use media_zero::*;
use player::Player;
use std::{
    os::{
        fd::{AsRawFd, OwnedFd, FromRawFd},
        unix::net::UnixDatagram,
    },
    sync::mpsc,
};

const RATES: [f64; 5] = [0.5, 1., 1.25, 1.5, 2.];
const RATE_IDS: [&str; 5] = ["half", "normal", "quarter", "fast", "double"];
const TRACKS: [&str; 8] = ["t0", "t1", "t2", "t3", "t4", "t5", "t6", "t7"];

fn tracks_per_page(height: i32) -> usize {
    ((height - 20) / 18 - 5).clamp(2, 8) as usize
}

fn stamp(t: f64) -> String {
    let t = t.max(0.) as u64;
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}

fn setup_signalfd() -> Option<OwnedFd> {
    unsafe {
        let mut mask: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        libc::sigaddset(&mut mask, libc::SIGTERM);
        libc::sigaddset(&mut mask, libc::SIGINT);
        if libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()) != 0 {
            return None;
        }
        let fd = libc::signalfd(-1, &mask, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC);
        if fd < 0 {
            None
        } else {
            Some(OwnedFd::from_raw_fd(fd))
        }
    }
}

enum BgMsg {
    OpenFile(PathBuf),
    OpenSub(PathBuf),
    ScreenshotResult(Result<(), String>),
}

struct Video {
    remote: Option<mpris::Remote>,
    remote_rx: Option<mpsc::Receiver<mpris::Remote>>,
    bg_tx: mpsc::Sender<BgMsg>,
    bg_rx: mpsc::Receiver<BgMsg>,
    bg_wake: UnixDatagram,
    bg_notify: UnixDatagram,
    sig_fd: Option<OwnedFd>,
    p: Player,
    playlist: Vec<PathBuf>,
    playlist_idx: usize,
    b: Controls,
    menu: &'static str,
    quick_close: Rect,
    full: bool,
    last_wm_full: bool,
    overlay_timer: OverlayTimer,
    drag: &'static str,
    seek_drag_target: Option<f64>,
    last_drag_seek: Instant,
    pressed: Option<(i32, i32)>,
    last: Option<Instant>,
    last_hover: Option<&'static str>,
    volume_until: Option<Instant>,
    time_mode: u8,
    page: usize,
    initial_max: bool,
    maximized: bool,
    above: bool,
}

impl Video {
    fn new_base(p: Player, spawn_remote: bool, with_signals: bool) -> Self {
        let (bg_wake, bg_notify) = UnixDatagram::pair().unwrap();
        let _ = bg_wake.set_nonblocking(true);
        let _ = bg_notify.set_nonblocking(true);
        let (bg_tx, bg_rx) = mpsc::channel();
        let remote_rx = if spawn_remote {
            bg_notify.try_clone().ok().map(mpris::Remote::spawn)
        } else {
            None
        };
        let sig_fd = if with_signals { setup_signalfd() } else { None };
        Self {
            remote: None,
            remote_rx,
            bg_tx,
            bg_rx,
            bg_wake,
            bg_notify,
            sig_fd,
            p,
            playlist: Vec::new(),
            playlist_idx: 0,
            b: Controls::default(),
            menu: "",
            quick_close: Rect(0, 0, 0, 0),
            full: false,
            last_wm_full: false,
            overlay_timer: OverlayTimer::default(),
            drag: "",
            seek_drag_target: None,
            last_drag_seek: Instant::now(),
            pressed: None,
            last: None,
            last_hover: None,
            volume_until: None,
            time_mode: 0,
            page: 0,
            initial_max: false,
            maximized: false,
            above: false,
        }
    }

    fn dismiss_popup(&mut self) {
        if self.menu == "quick-close" {
            self.b.clear();
        }
        self.menu = "";
    }

    fn is_sub_path(path: &Path) -> bool {
        path.extension().is_some_and(|e| {
            ["srt", "ass", "vtt", "ssa", "sub"]
                .contains(&e.to_string_lossy().to_ascii_lowercase().as_str())
        })
    }

    fn open_paths(&mut self, paths: Vec<PathBuf>) -> Fallible {
        if paths.is_empty() {
            return Ok(());
        }
        if paths.len() == 1 && Self::is_sub_path(&paths[0]) && !self.p.path.as_os_str().is_empty()
        {
            return self.open(paths.into_iter().next().unwrap());
        }
        let videos: Vec<PathBuf> = paths
            .into_iter()
            .filter(|p| !Self::is_sub_path(p))
            .collect();
        if let Some(first) = videos.first().cloned() {
            self.playlist = videos;
            self.playlist_idx = 0;
            self.open(first)?;
        }
        Ok(())
    }

    fn open(&mut self, path: PathBuf) -> Fallible {
        self.dismiss_popup();
        if Self::is_sub_path(&path) && !self.p.path.as_os_str().is_empty() {
            self.p.open(self.p.path.clone(), Some(path))
        } else {
            if !self.playlist.contains(&path) {
                self.playlist = vec![path.clone()];
                self.playlist_idx = 0;
            }
            self.p.open(path, None)
        }
    }

    fn step_playlist(&mut self, delta: isize) -> Fallible {
        if self.playlist.len() <= 1 {
            return Ok(());
        }
        let next = self.playlist_idx as isize + delta;
        if next >= 0 && (next as usize) < self.playlist.len() {
            self.playlist_idx = next as usize;
            let target = self.playlist[self.playlist_idx].clone();
            self.p.open(target, None)?;
        }
        Ok(())
    }

    fn volume_popup_rect(w: i32, h: i32) -> (Rect, Rect) {
        let panel_w = 275.min((w - 10).max(120));
        let r = Rect((w - panel_w - 31).max(5), (h - 172).max(46), panel_w, 52);
        let line_x = r.0 + 73;
        let line_w = (r.0 + r.2 - 22 - line_x).max(40);
        let line = Rect(line_x, r.1 + 24, line_w, 4);
        (r, line)
    }

    fn seek_bar_rect(w: i32, h: i32) -> Rect {
        let compact = h < 292 || w < 400;
        let line = if compact { h - 50 } else { h - 64 };
        Rect(34, line, (w - 68).max(1), 4)
    }

    fn popup_contains(&self, x: i32, y: i32) -> bool {
        let mut saw_noop = false;
        for (r, id) in self.b.0.iter().rev() {
            if r.has(x, y) {
                return true;
            }
            if *id == "noop" {
                saw_noop = true;
                break;
            }
        }
        // Quick-close has no "noop" panel; handled separately.
        !saw_noop && self.quick_close.has(x, y)
    }

    fn act(&mut self, u: &mut Ui, id: &'static str) -> Fallible {
        if id == "noop" {
            return Ok(());
        }
        let old = self.menu;
        self.dismiss_popup();
        if window_action(u, id, &mut self.full) {
            self.last = None;
            return Ok(());
        }
        if matches!(id, "play" | "restart" | "back" | "forward") {
            self.last = None;
        }
        let p = &mut self.p;
        if matches!(id, "up" | "down" | "level" | "mute") && !p.path.as_os_str().is_empty() {
            self.volume_until = Some(Instant::now() + Duration::from_millis(1250));
        }
        if let Some(i) = RATE_IDS.iter().position(|&x| x == id) {
            p.seek(p.pos, RATES[i])?;
            return Ok(());
        }
        if let Some(i) = TRACKS.iter().position(|&x| x == id) {
            p.track(
                old == "audio",
                (self.page * tracks_per_page(u.height) + i) as i32,
            )?;
            return Ok(());
        }
        match id {
            "menu" | "settings" | "audio" | "subs" | "help" | "about" | "volume" if old != id => {
                if id == "menu" {
                    self.above = preference("video-above");
                }
                self.overlay_timer.show(u);
                self.menu = id;
                self.page = 0
            }
            "more" => {
                self.page += 1;
                self.menu = old
            }
            "less" => {
                self.page = self.page.saturating_sub(1);
                self.menu = old
            }
            "above" => {
                self.above = !self.above;
                #[cfg(not(test))]
                remember("video-above", self.above);
            }
            "new" => new_window()?,
            "open" => {
                let tx = self.bg_tx.clone();
                if let Ok(notify) = self.bg_notify.try_clone() {
                    std::thread::spawn(move || {
                        if let Some(path) =
                            rfd::FileDialog::new().set_title("Abrir vídeo").pick_file()
                        {
                            let _ = tx.send(BgMsg::OpenFile(path));
                            let _ = notify.send(&[1]);
                        }
                    });
                }
            }
            "prev-file" => self.step_playlist(-1)?,
            "next-file" => self.step_playlist(1)?,
            _ if p.path.as_os_str().is_empty() => {}
            "no-audio" => p.silence_audio(true)?,
            "install" => p.install()?,
            "details" => {
                u.action = Action::Copy(format!(
                    "{}\n{}\n{}",
                    p.error,
                    p.details,
                    p.missing.as_ref().map(|m| m.1.as_str()).unwrap_or("")
                ))
            }
            "anyway" => {
                p.error.clear();
                p.missing = None;
                if p.paused {
                    p.toggle()?
                }
            }
            "restart" => {
                p.seek(0., p.speed)?;
                if p.paused {
                    p.toggle()?
                }
            }
            "retry" => p.open(p.path.clone(), None)?,
            "file" => {
                let tx = self.bg_tx.clone();
                if let Ok(notify) = self.bg_notify.try_clone() {
                    std::thread::spawn(move || {
                        if let Some(sub) = rfd::FileDialog::new()
                            .add_filter("Subtítulos", &["srt", "vtt", "ass", "ssa", "sub"])
                            .pick_file()
                        {
                            let _ = tx.send(BgMsg::OpenSub(sub));
                            let _ = notify.send(&[1]);
                        }
                    });
                }
            }
            "off" => p.track(false, -1)?,
            "folder" => {
                let target = p.path.clone();
                std::thread::spawn(move || {
                    let _ = reveal(&target);
                });
            }
            "shot" => {
                if let Some(sample) = p.sample.clone() {
                    let tx = self.bg_tx.clone();
                    if let Ok(notify) = self.bg_notify.try_clone() {
                        std::thread::spawn(move || {
                            if let Some(out) = rfd::FileDialog::new()
                                .set_file_name("Fotograma.png")
                                .add_filter("PNG", &["png"])
                                .save_file()
                            {
                                let res = player::save_sample_png(&sample, &out)
                                    .map_err(|e| e.to_string());
                                let _ = tx.send(BgMsg::ScreenshotResult(res));
                                let _ = notify.send(&[1]);
                            }
                        });
                    }
                }
            }
            "repeat" => {
                p.looping = !p.looping;
                remember("video-loop", p.looping);
                self.menu = "settings"
            }
            "ab-loop" => {
                p.ab_loop = match p.ab_loop {
                    (None, _) => (Some(p.pos), None),
                    (Some(a), None) if p.pos > a + 0.1 => (Some(a), Some(p.pos)),
                    _ => (None, None),
                };
            }
            "step-next" => p.step_frame(true)?,
            "step-prev" => p.step_frame(false)?,
            "play" => p.toggle()?,
            "resume" => p.seek(p.resume, p.speed)?,
            "mute" => p.toggle_mute(),
            "up" | "down" => {
                let level = if p.mute { 0. } else { p.volume };
                p.set_volume(level + if id == "up" { 0.05 } else { -0.05 });
            }
            "back" | "forward" => p.seek(p.pos + if id == "back" { -10. } else { 10. }, p.speed)?,
            "slower" | "faster" => {
                let now = RATES.iter().position(|r| *r == p.speed).unwrap_or(1);
                let idx = if id == "faster" {
                    (now + 1).min(RATES.len() - 1)
                } else {
                    now.saturating_sub(1)
                };
                p.seek(p.pos, RATES[idx])?
            }
            "left" | "right" => {
                p.turn(if id == "right" { 1 } else { -1 });
                if p.paused {
                    p.seek(p.pos, p.speed)?
                }
            }
            "time" => {
                self.time_mode ^= 1;
                remember("video-remaining", self.time_mode == 1)
            }
            "seek" => {
                let bar = Self::seek_bar_rect(u.width, u.height);
                let frac = ((u.cursor.0 - bar.0) as f64 / bar.2 as f64).clamp(0., 1.);
                let target = p.duration * frac;
                if self.drag == "seek" {
                    // Coalesce high-frequency pointer drag seeks to keyframe seeks every 40 ms.
                    self.seek_drag_target = Some(target);
                    p.pos = target;
                    if self.last_drag_seek.elapsed() >= Duration::from_millis(40) {
                        self.last_drag_seek = Instant::now();
                        p.seek_mode(target, p.speed, false)?;
                    }
                } else {
                    self.drag = "seek";
                    self.seek_drag_target = Some(target);
                    self.last_drag_seek = Instant::now();
                    p.seek_mode(target, p.speed, false)?;
                }
            }
            "level" => {
                let (_, line) = Self::volume_popup_rect(u.width, u.height);
                let frac = (u.cursor.0 - line.0) as f64 / line.2.max(1) as f64;
                self.menu = "volume";
                if self.drag == "level" {
                    p.set_volume_drag(frac);
                } else {
                    self.drag = "level";
                    p.set_volume_drag(frac);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn popup(&mut self, u: &Ui, c: &mut Canvas) {
        let (w, h) = (c.w, c.h);
        let p = &self.p;
        let b = &mut self.b;
        match self.menu {
            "quick-close" => {
                b.clear();
                overlay(c, self.quick_close, 11, 0, 172);
                b.button(u, c, self.quick_close, "close", "");
            }
            "menu" => b.menu(
                u,
                c,
                w - 312,
                298,
                &[
                    (
                        "above",
                        if self.above {
                            "Siempre en primer plano|Sí"
                        } else {
                            "Siempre en primer plano|No"
                        },
                    ),
                    ("new", "Ventana nueva|Ctrl+N"),
                    ("open", "Abrir vídeo…|Ctrl+O"),
                    ("folder", "Mostrar en archivos"),
                    ("shot", "Guardar fotograma…|Ctrl+Alt+S"),
                    ("retry", "Volver a abrir"),
                    ("help", "Atajos del teclado|F1"),
                    ("about", "Acerca de Vídeo Zero"),
                ],
            ),
            "help" => b.menu(
                u,
                c,
                w - 312,
                364,
                &[
                    ("", "Reproducir / pausar|Espacio"),
                    ("", "Saltar 10 segundos|←  →"),
                    ("", "Fotograma anterior / sig.|,  ."),
                    ("", "Volumen / Silenciar|↑ ↓  M"),
                    ("", "Velocidad / Bucle A-B|[ ]  L"),
                    ("", "Pantalla completa|Intro, F, F11"),
                    ("", "Cerrar|Q"),
                    ("", "Volver|Esc"),
                ],
            ),
            "about" => b.menu(
                u,
                c,
                w - 312,
                132,
                &[
                    ("", "Vídeo Zero  0.1  ·  GPLv3+"),
                    ("", "Rust · Wayland · GStreamer"),
                ],
            ),
            "audio" | "subs" => {
                let audio = self.menu == "audio";
                let names = p.tracks(audio);
                let mut rows = vec![("settings", "←   Ajustes")];
                if audio {
                    rows.push(("no-audio", "Sin audio"))
                } else {
                    rows.extend([
                        ("off", "Desactivar subtítulos"),
                        ("file", "Elegir archivo…"),
                    ])
                }
                if names.is_empty() {
                    rows.push(("", "Sin pistas disponibles"))
                }
                let count = tracks_per_page(h);
                self.page = self.page.min(names.len().saturating_sub(1) / count);
                if self.page > 0 {
                    rows.push(("less", "Anteriores"))
                }
                for (i, s) in names.iter().skip(self.page * count).take(count).enumerate() {
                    rows.push((TRACKS[i], s.as_str()))
                }
                if names.len() > (self.page + 1) * count {
                    rows.push(("more", "Siguientes"))
                }
                b.menu(u, c, w - 324, h - 100, &rows)
            }
            "settings" => {
                let width = (w - 12).min(380);
                let row = ((h - 20) / 6).min(36);
                let height = row * 6 + 12;
                let x = (w - width - 23).max(6);
                let y = (h - height - 115).max(4);
                let panel = Rect(x, y, width, height);
                b.0.push((panel, "noop"));
                c.rounded(panel, 16, PANEL);
                for (i, (id, name, mark)) in [
                    ("audio", "Idioma", "→"),
                    ("subs", "Subtítulos", "→"),
                    ("repeat", "Repetir", if p.looping { "Sí" } else { "No" }),
                ]
                .iter()
                .enumerate()
                {
                    let r = Rect(x + 8, y + 6 + i as i32 * row, width - 16, row);
                    b.name(&format!("{name} {mark}"));
                    b.0.push((r, id));
                    if r.has(u.cursor.0, u.cursor.1) {
                        c.rounded(r, 8, 0x404041)
                    }
                    c.left(Rect(x + 24, r.1, width - 100, row), name, 17, WHITE);
                    c.right(Rect(x, r.1, width - 24, row), mark, 117, TEXT)
                }
                for line in [2, 3, 4] {
                    c.rect(Rect(x + 8, y + 6 + row * line, width - 16, 1), 0x494949)
                }
                let rotation = y + 6 + 3 * row;
                c.left(Rect(x + 24, rotation, width - 150, row), "Rotar", 17, WHITE);
                b.button(
                    u,
                    c,
                    Rect(x + width - 150, rotation, 68, row),
                    "left",
                    "−90°",
                );
                b.button(
                    u,
                    c,
                    Rect(x + width - 82, rotation, 72, row),
                    "right",
                    "+90°",
                );
                c.left(
                    Rect(x + 18, rotation + row, width - 36, row),
                    "Velocidad de reproducción",
                    217,
                    WHITE,
                );
                let cell = (width - 20) / 5;
                for (i, v) in RATES.iter().enumerate() {
                    let r = Rect(x + 10 + i as i32 * cell, rotation + row * 2, cell, row);
                    if p.speed == *v {
                        c.rounded(r, 18, 0x454546)
                    }
                    b.button(u, c, r, RATE_IDS[i], &format!("{v}×"))
                }
            }
            "volume" => {
                let (r, line) = Self::volume_popup_rect(w, h);
                b.0.push((r, "noop"));
                c.rounded(r, 12, PANEL);
                b.button(u, c, Rect(r.0 + 5, r.1 + 6, 42, 40), "mute", volume_icon(p));
                slider(c, line, if p.mute { 0. } else { p.volume });
                b.0.push((Rect(line.0 - 6, line.1 - 13, line.2 + 12, 30), "level"))
            }
            _ => {}
        }
    }
}

fn volume_icon(p: &Player) -> &'static str {
    match if p.mute {
        0
    } else {
        (p.volume * 100.).round() as u32
    } {
        0 => "muted",
        1..=33 => "low",
        34..=66 => "medium",
        _ => "high",
    }
}

fn slider(c: &mut Canvas, r: Rect, t: f64) {
    let filled = (t.clamp(0., 1.) * r.2 as f64) as i32;
    overlay(c, r, 2, 0xffffff, 70);
    overlay(c, Rect(r.0, r.1, filled, 4), 2, 0xffffff, 230);
    overlay(
        c,
        Rect(r.0 + filled - 10, r.1 - 8, 20, 20),
        10,
        0xffffff,
        245,
    )
}

#[inline]
fn darken_row(row: &mut [u32], v: u32) {
    let inv = 256 - v;
    for px in row {
        let a = *px;
        let rb = ((a & 0x00ff00ff) * inv) >> 8;
        let g = ((a & 0x0000ff00) * inv) >> 8;
        *px = 0xff000000 | (rb & 0x00ff00ff) | (g & 0x0000ff00);
    }
}

fn shade(c: &mut Canvas) {
    let w = c.stride() as usize;
    let h = c.h * c.k;
    let k = c.k;
    let top_rows = (74 * k).min(h);
    let bot_start = (h - 180 * k).max(0);
    for y in 0..top_rows {
        let top_v = ((74 - y / k).max(0) * 2) as u32;
        let bot_v = (180 - (h - y) / k).max(0) as u32;
        let v = top_v.max(bot_v).min(255);
        if v > 0 {
            let start = y as usize * w;
            darken_row(&mut c.p[start..start + w], v);
        }
    }
    let bot_loop_start = bot_start.max(top_rows);
    for y in bot_loop_start..h {
        let v = ((180 - (h - y) / k).max(0) as u32).min(255);
        if v > 0 {
            let start = y as usize * w;
            darken_row(&mut c.p[start..start + w], v);
        }
    }
}

fn fill_letterbox(c: &mut Canvas, video_px: Rect, color: u32) {
    let fill = color | 0xff000000;
    let stride = c.stride() as usize;
    let ch = (c.h * c.k) as usize;
    let vx0 = video_px.0.max(0) as usize;
    let vy0 = video_px.1.max(0) as usize;
    let vx1 = (video_px.0 + video_px.2).min(c.stride()) as usize;
    let vy1 = (video_px.1 + video_px.3).min(c.h * c.k) as usize;
    if vy0 > 0 {
        c.p[..vy0 * stride].fill(fill);
    }
    if vy1 < ch {
        c.p[vy1 * stride..ch * stride].fill(fill);
    }
    if vx0 > 0 || vx1 < stride {
        for y in vy0..vy1 {
            let row = y * stride;
            if vx0 > 0 {
                c.p[row..row + vx0].fill(fill);
            }
            if vx1 < stride {
                c.p[row + vx1..row + stride].fill(fill);
            }
        }
    }
}

impl Media for Video {
    fn fullscreen(&self) -> bool {
        self.full
    }
    fn natural(&self) -> Option<(u32, u32)> {
        self.p.natural_size()
    }
    fn controls(&self) -> &Controls {
        &self.b
    }
    fn description(&self) -> String {
        "Vídeo Zero".to_owned()
    }
}

impl App for Video {
    fn inhibit_idle(&self) -> bool {
        !self.p.paused && self.p.sample.is_some()
    }
    fn allow_edge_resize(&self) -> bool {
        self.menu != "quick-close"
    }
    fn media_window(&self) -> bool {
        true
    }
    fn drop_files(&mut self, u: &mut Ui, s: String) {
        let paths: Vec<PathBuf> = s.lines().filter_map(local).collect();
        if let Err(e) = self.open_paths(paths) {
            self.p.error = e.to_string()
        }
        u.dirty()
    }
    fn input(&mut self, u: &mut Ui, e: Input) {
        match &e {
            Input::PointerLeave => {
                self.overlay_timer.hide(u);
                self.volume_until = None;
                self.pressed = None;
                self.last = None;
                self.last_hover = None;
                self.drag = "";
                self.seek_drag_target = None;
                self.dismiss_popup();
                u.dirty();
                return;
            }
            Input::Motion => {
                let was_vis = self.overlay_timer.visible();
                self.overlay_timer.show(u);
                if self.drag.is_empty() && self.pressed.is_none() {
                    let hover = self.b.hit(u.cursor);
                    let on_seek = hover == Some("seek");
                    if was_vis && hover == self.last_hover && !on_seek && self.p.paused {
                        return;
                    }
                    self.last_hover = hover;
                }
                u.dirty();
            }
            Input::Button(..) | Input::Wheel(_) => {
                self.overlay_timer.show(u);
                u.dirty();
            }
            _ => {
                u.dirty();
            }
        }

        let id = match e {
            Input::Button(_, false) => {
                self.pressed = None;
                let was_drag = self.drag;
                self.drag = "";
                if was_drag == "seek"
                    && let Some(target) = self.seek_drag_target.take()
                {
                    if let Err(e) = self.p.seek_mode(target, self.p.speed, true) {
                        self.p.error = e.to_string();
                    }
                } else if was_drag == "level" {
                    self.p.flush_volume();
                }
                return;
            }
            Input::Motion if !self.drag.is_empty() => self.drag,
            Input::Motion
                if self
                    .pressed
                    .is_some_and(|(x, y)| (x - u.cursor.0).abs() + (y - u.cursor.1).abs() > 10) =>
            {
                self.pressed = None;
                self.last = None;
                if self.full { "full" } else { "move" }
            }
            Input::Button(273, true) => {
                self.pressed = None;
                self.last = None;
                self.drag = "";
                self.menu = "quick-close";
                let (x, y) = u.cursor;
                let qx = (x - 20).clamp(0, (u.width - 40).max(0));
                let qy = (y - 20).clamp(0, (u.height - 40).max(0));
                self.quick_close = Rect(qx, qy, 40, 40);
                return;
            }
            Input::Button(272, true) if self.menu == "quick-close" => {
                if self.quick_close.has(u.cursor.0, u.cursor.1) {
                    "close"
                } else {
                    ""
                }
            }
            Input::Button(272, true) => {
                let hit = self.b.hit(u.cursor);
                if !self.menu.is_empty() && !self.popup_contains(u.cursor.0, u.cursor.1) {
                    self.dismiss_popup();
                    return;
                }
                if let Some(id) = hit {
                    self.last = None;
                    id
                } else if self
                    .last
                    .take()
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(320))
                {
                    "full"
                } else {
                    self.pressed = Some(u.cursor);
                    self.last = Some(Instant::now());
                    return;
                }
            }
            Input::Wheel(d) => {
                if d < 0 {
                    "up"
                } else {
                    "down"
                }
            }
            Input::Key(k, text) if u.ctrl() && !u.super_key() => {
                let ch = text.chars().next().map(|c| c.to_ascii_lowercase());
                let mapped = if u.alt() {
                    if ch == Some('s') || (text.is_empty() && k == 31) {
                        "shot"
                    } else {
                        return;
                    }
                } else {
                    match ch {
                        Some('n') => "new",
                        Some('q') | Some('w') => "close",
                        Some('?') | Some('/') => "help",
                        Some('o') => "open",
                        None => match k {
                            49 => "new",
                            16 | 17 => "close",
                            53 => "help",
                            24 => "open",
                            _ => return,
                        },
                        _ => return,
                    }
                };
                if u.repeat {
                    return;
                }
                mapped
            }
            Input::Key(k, text) if !u.alt() && !u.super_key() => {
                let ch = text.chars().next().map(|c| c.to_ascii_lowercase());
                let mapped = match k {
                    1 if !self.menu.is_empty() => "",
                    1 if self.full => "full",
                    28 | 96 | 87 => "full",
                    57 => "play",
                    105 => "back",
                    106 => "forward",
                    103 => "up",
                    108 => "down",
                    104 => "prev-file",
                    109 => "next-file",
                    68 => "menu",
                    59 => "help",
                    _ => match ch {
                        Some('f') => "full",
                        Some('q') => "close",
                        Some('p') | Some('k') => "play",
                        Some('m') => "mute",
                        Some('[') => "slower",
                        Some(']') => "faster",
                        Some('.') => "step-next",
                        Some(',') => "step-prev",
                        Some('l') => "ab-loop",
                        None => match k {
                            33 => "full",
                            16 => "close",
                            25 | 37 => "play",
                            50 => "mute",
                            26 => "slower",
                            27 => "faster",
                            52 => "step-next",
                            51 => "step-prev",
                            38 => "ab-loop",
                            _ => return,
                        },
                        _ => return,
                    },
                };
                if u.repeat
                    && matches!(
                        mapped,
                        "full" | "close" | "play" | "mute" | "menu" | "help" | "ab-loop"
                    )
                {
                    return;
                }
                mapped
            }
            _ => return,
        };
        if let Err(e) = self.act(u, id) {
            self.p.error = e.to_string()
        }
    }

    fn tick(&mut self, u: &mut Ui, now: Instant, fds: &mut Vec<libc::pollfd>) -> Instant {
        if u.fullscreen != self.last_wm_full {
            self.last_wm_full = u.fullscreen;
            self.full = u.fullscreen;
            u.dirty();
        }
        if let Some(ref sfd) = self.sig_fd {
            fds.push(libc::pollfd {
                fd: sfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
            let n = unsafe {
                libc::read(
                    sfd.as_raw_fd(),
                    (&mut info as *mut libc::signalfd_siginfo).cast(),
                    std::mem::size_of::<libc::signalfd_siginfo>(),
                )
            };
            if n > 0 {
                u.quit = true;
                return now;
            }
        }

        fds.push(libc::pollfd {
            fd: self.bg_wake.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        let mut drained = [0u8; 64];
        while self.bg_wake.recv(&mut drained).is_ok() {}
        if let Some(rx) = &self.remote_rx
            && let Ok(remote) = rx.try_recv()
        {
            self.remote = Some(remote);
            self.remote_rx = None;
        }
        while let Ok(msg) = self.bg_rx.try_recv() {
            u.dirty();
            match msg {
                BgMsg::OpenFile(path) => {
                    if let Err(e) = self.open(path) {
                        self.p.error = e.to_string();
                    }
                }
                BgMsg::OpenSub(sub) => {
                    if !self.p.path.as_os_str().is_empty()
                        && let Err(e) = self.p.open(self.p.path.clone(), Some(sub))
                    {
                        self.p.error = e.to_string();
                    }
                }
                BgMsg::ScreenshotResult(Err(e)) => self.p.error = e,
                BgMsg::ScreenshotResult(Ok(())) => {}
            }
        }

        if self.initial_max {
            self.initial_max = false;
            u.action = Action::Max;
        }
        if u.max != self.maximized && !self.full {
            self.maximized = u.max;
            remember("video-max", u.max)
        }
        let can_prev = self.playlist_idx > 0;
        let can_next = self.playlist_idx + 1 < self.playlist.len();
        if let Some(remote) = &self.remote {
            match remote.poll(fds, &mut self.p, u, &mut self.full, can_prev, can_next) {
                Ok(mpris::PlaylistNav::Next) => {
                    if let Err(e) = self.step_playlist(1) {
                        self.p.error = e.to_string();
                    }
                    u.dirty();
                }
                Ok(mpris::PlaylistNav::Previous) => {
                    if let Err(e) = self.step_playlist(-1) {
                        self.p.error = e.to_string();
                    }
                    u.dirty();
                }
                Ok(mpris::PlaylistNav::None) => {}
                Err(e) => {
                    self.p.error = e.to_string();
                    u.dirty()
                }
            }
        }
        let was_ended = self.p.ended;
        match self.p.poll(fds) {
            Ok(true) => {
                if !was_ended && self.p.ended && !self.p.looping && can_next
                    && let Err(e) = self.step_playlist(1)
                {
                    self.p.error = e.to_string();
                }
                u.dirty()
            }
            Err(e) => {
                self.p.error = e.to_string();
                u.dirty()
            }
            _ => {}
        }
        let mut timeout = now + Duration::from_secs(3600);
        if let Some(v_at) = self.p.next_volume_deadline() {
            timeout = timeout.min(v_at);
        }
        if !self.p.paused && !self.p.ended && self.p.sample.is_none() && !self.p.path.as_os_str().is_empty() {
            // Audio-only playback: refresh MPRIS/time periodically at 2 Hz.
            timeout = timeout.min(now + Duration::from_millis(500));
        }
        if let Some(last) = self.last {
            let click_at = last + Duration::from_millis(320);
            timeout = timeout.min(click_at);
            if now >= click_at {
                self.last = None;
                if !self.p.path.as_os_str().is_empty()
                    && let Err(e) = self.p.toggle()
                {
                    self.p.error = e.to_string()
                }
                u.dirty();
            }
        }
        if let Some(end) = self.volume_until {
            if end <= now {
                self.volume_until = None;
                u.dirty()
            } else {
                timeout = timeout.min(end)
            }
        }
        if self.drag.is_empty() && self.pressed.is_none() {
            timeout = self.overlay_timer.tick(u, now, timeout);
            if !self.overlay_timer.visible() && !matches!(self.menu, "help" | "about") {
                self.dismiss_popup();
            }
        }
        timeout
    }

    fn draw(&mut self, u: &Ui, c: &mut Canvas, _: usize, _: bool) {
        let (w, h) = (c.w, c.h);
        self.b.clear();
        if self.p.sample.is_none() {
            c.rect(Rect(0, 0, w, h), 0x09090b);
            let p = &self.p;
            empty(
                &mut self.b,
                u,
                c,
                if p.error.is_empty() {
                    "Vídeo Zero"
                } else {
                    "No se pudo reproducir"
                },
                if !p.error.is_empty() {
                    "Comprueba el formato y los códecs"
                } else if p.path.as_os_str().is_empty() {
                    "Abre un vídeo o arrástralo aquí"
                } else {
                    "Preparando vídeo…"
                },
            )
        } else {
            match self.p.paint(c) {
                Ok(video_px) => fill_letterbox(c, video_px, 0x09090b),
                Err(e) => {
                    c.rect(Rect(0, 0, w, h), 0x09090b);
                    c.center(Rect(10, 80, w - 20, 40), &e.to_string(), 17, WHITE)
                }
            }
            let p = &self.p;
            let b = &mut self.b;
            let compact = h < 292 || w < 400;
            let show = self.overlay_timer.visible() || !self.menu.is_empty() || !p.error.is_empty();
            if show {
                shade(c);
            }
            if self.volume_until.is_some() {
                let volume = volume_icon(p);
                let hud = if compact {
                    Rect(44, 4, 92, 38)
                } else {
                    Rect(44, 3, 116, 40)
                };
                symbol(c, Rect(hud.0, hud.1, 32, hud.3), volume);
                c.center(
                    Rect(hud.0 + 30, hud.1, hud.2 - 32, hud.3),
                    &format!("{:.0} %", if p.mute { 0. } else { p.volume * 100. }),
                    217,
                    WHITE,
                );
            }
            if !show {
                return;
            }
            let (x, y) = (w / 2, if compact { (h - 10) / 2 } else { h / 2 - 24 });
            let side = if compact { 40 } else { 50 };
            let step = if compact { 48 } else { 59 };
            let button = |i| Rect(x + i * step - side / 2, y - side / 2, side, side);
            b.button(u, c, button(-1), "back", "");
            if p.ended {
                b.button(u, c, button(0), "restart", "Empezar de nuevo");
            } else {
                b.button(
                    u,
                    c,
                    button(0),
                    "play",
                    if p.paused { "play" } else { "pause" },
                );
                if p.resume > 0. && p.pos < 5. {
                    for (i, id, label) in [
                        (-2, "restart", "Empezar de nuevo".to_owned()),
                        (2, "resume", format!("Retomar en {}", stamp(p.resume))),
                    ] {
                        overlay(c, button(i), side / 2, 0, 140);
                        b.button(u, c, button(i), id, &label);
                    }
                }
            }
            b.button(u, c, button(1), "forward", "");
            let volume = volume_icon(p);
            let (vx, vy) = if compact {
                (x - 36, h - 36)
            } else {
                (w - 112, h - 110)
            };
            b.button(u, c, Rect(vx, vy, 36, 36), "volume", volume);
            b.button(u, c, Rect(vx + 36, vy, 36, 36), "settings", "");
            let r = Self::seek_bar_rect(w, h);
            let line = r.1;
            slider(c, r, p.pos / p.duration.max(0.001));
            // Draw A-B loop markers when active
            if p.duration > 0.1 {
                for mark in [p.ab_loop.0, p.ab_loop.1].into_iter().flatten() {
                    let mx = r.0 + ((mark / p.duration).clamp(0., 1.) * r.2 as f64) as i32;
                    c.rect(Rect(mx - 1, line - 4, 3, 12), ACCENT);
                }
            }
            let seek_hit = Rect(26, line - 10, w - 52, 24);
            b.0.push((seek_hit, "seek"));
            // Hover timestamp preview tooltip above seek bar
            if seek_hit.has(u.cursor.0, u.cursor.1) && p.duration > 0.1 && self.menu.is_empty() {
                let frac = ((u.cursor.0 - r.0) as f64 / r.2.max(1) as f64).clamp(0., 1.);
                let tip = stamp(frac * p.duration);
                let tw = (c.width(&tip, 15) + 16).max(48);
                let tx = (u.cursor.0 - tw / 2).clamp(6, (w - tw - 6).max(6));
                let ty = (line - 34).max(48);
                let tr = Rect(tx, ty, tw, 24);
                overlay(c, tr, 6, 0, 210);
                c.center(tr, &tip, 15, WHITE);
            }
            c.left(
                if compact {
                    Rect(10, h - 33, 94, 30)
                } else {
                    Rect(34, h - 52, 128, 30)
                },
                &stamp(p.pos),
                215,
                WHITE,
            );
            let end = if self.time_mode == 0 {
                stamp(p.duration)
            } else {
                format!("−{}", stamp(p.duration - p.pos))
            };
            let time = if compact {
                Rect(w - 104, h - 33, 94, 30)
            } else {
                Rect(w - 118, h - 51, 94, 30)
            };
            b.button(u, c, time, "time", &end);
        }
        self.b.header(u, c, false, "", self.full);
        if !self.p.error.is_empty() {
            let p = &self.p;
            let b = &mut self.b;
            let banner_h = if h < 180 { 32 } else { 40 };
            c.rounded(Rect(12, 50, w - 24, banner_h), 10, 0x763c35);
            c.center(Rect(20, 50, w - 40, banner_h), &p.error, 15, WHITE);
            let mut choices = vec![("retry", "Reintentar"), ("details", "Copiar detalles")];
            if p.missing.is_some() {
                choices.push((
                    "install",
                    if p.installing {
                        "Instalando…"
                    } else {
                        "Instalar códec"
                    },
                ));
                if p.sample.is_some() {
                    choices.push(("anyway", "Continuar"))
                }
            }
            let bw = ((w - 24) / choices.len() as i32).max(20);
            let by = 50 + banner_h + 4;
            let bh = 36.min((h - by - 4).max(24));
            for (i, (id, t)) in choices.iter().enumerate() {
                let r = Rect(12 + bw * i as i32, by, (bw - 3).max(16), bh);
                c.rounded(r, 8, PANEL);
                b.button(u, c, r, id, t)
            }
        }
        self.popup(u, c)
    }
}

fn main() -> Fallible {
    let mut app = Video::new_base(Player::new()?, true, true);
    app.p.looping = preference("video-loop");
    app.time_mode = preference("video-remaining") as u8;
    app.initial_max = preference("video-max");
    let files = args();
    if !files.is_empty()
        && let Err(e) = app.open_paths(files)
    {
        app.p.error = e.to_string()
    }
    launch(app, "org.zero.Video", "Vídeo Zero", (848, 477))
}

#[test]
fn timestamps() {
    assert_eq!(stamp(64.2), "1:04");
    assert_eq!(stamp(3600.), "1:00:00")
}

#[cfg(test)]
#[path = "../tests/ui.rs"]
mod ui;

#[test]
fn panels() {
    let mut v = Video::new_base(Player::with_volume_file(None).unwrap(), false, false);
    let u = ui::window();
    for id in ["menu", "audio", "subs", "help", "volume", "settings"] {
        v.menu = id;
        ui::draw(&mut v, &u);
        for (r, _) in &v.b.0 {
            assert!(r.0 >= 0 && r.1 >= 0 && r.0 + r.2 <= u.width && r.1 + r.3 <= u.height)
        }
    }
    assert_eq!(v.b.hit((160, 240)), Some("normal"));
    for (width, height) in [(288, 162), (320, 180), (300, 530), (600, 190)] {
        let mut small = ui::window();
        small.width = width;
        small.height = height;
        for id in ["menu", "audio", "subs", "help", "volume", "settings"] {
            v.menu = id;
            ui::draw(&mut v, &small);
            for (r, key) in &v.b.0 {
                assert!(
                    r.0 >= 0 && r.1 >= 0 && r.0 + r.2 <= width && r.1 + r.3 <= height,
                    "{id} {key}"
                );
            }
        }
    }
    let mut u = ui::window();
    let info = gst_video::VideoInfo::builder(gst_video::VideoFormat::Bgra, 160, 90)
        .build()
        .unwrap();
    v.p.sample = Some(
        gst::Sample::builder()
            .caps(&info.to_caps().unwrap())
            .buffer(&gst::Buffer::from_slice(vec![0u8; info.size()]))
            .build(),
    );
    v.menu = "";
    v.p.resume = 75.;
    v.input(&mut u, Input::Motion);
    for (width, height) in [(288, 162), (320, 180), (320, 560), (640, 292), (848, 477)] {
        u.width = width;
        u.height = height;
        ui::draw(&mut v, &u);
        for key in [
            "resume", "restart", "play", "back", "forward", "volume", "settings", "seek", "time",
        ] {
            let r = v.b.0.iter().find(|(_, id)| *id == key).unwrap().0;
            assert_eq!(v.b.hit(r.mid()), Some(key));
        }
    }
    u.cursor = (u.width / 2, u.height / 2 - 24);
    v.input(&mut u, Input::Button(273, true));
    v.input(&mut u, Input::Button(273, false));
    let anchor = u.cursor;
    ui::draw(&mut v, &u);
    assert_eq!(v.quick_close.mid(), anchor);
    assert_eq!(v.b.hit(anchor), Some("close"));
    assert!(!u.quit);
    u.cursor = (100, 100);
    v.input(&mut u, Input::Motion);
    ui::draw(&mut v, &u);
    assert_eq!(v.b.hit(anchor), Some("close"));
    v.input(&mut u, Input::Button(272, true));
    assert_eq!(v.menu, "");
    assert!(!u.quit);
    v.input(&mut u, Input::Button(273, true));
    ui::draw(&mut v, &u);
    v.input(&mut u, Input::Key(1, String::new()));
    assert!(v.allow_edge_resize());
    assert_eq!(v.b.hit(u.cursor), None);
    v.p.ended = true;
    ui::draw(&mut v, &u);
    assert_eq!(v.b.hit((u.width / 2, u.height / 2 - 24)), Some("restart"));
    u.cursor = (u.width / 2, u.height / 2 - 24);
    v.p.paused = true;
    v.input(&mut u, Input::Motion);
    let now = Instant::now();
    let end = v.tick(&mut u, now, &mut vec![]);
    assert!(end > now);
    v.tick(&mut u, end - Duration::from_millis(1), &mut vec![]);
    assert!(v.overlay_timer.visible());
    v.menu = "settings";
    v.tick(&mut u, end, &mut vec![]);
    assert_eq!(v.menu, "");
    assert!(!v.overlay_timer.visible());
    v.input(&mut u, Input::Motion);
    assert!(v.overlay_timer.visible());
    v.input(&mut u, Input::PointerLeave);
    v.input(&mut u, Input::Focus(true));
    assert!(!v.overlay_timer.visible());
    let mut pixels = vec![0; (u.width * u.height) as usize];
    let mut font = Type::new(false);
    let mut canvas = Canvas {
        p: &mut pixels,
        w: u.width,
        h: u.height,
        k: 1,
        font: &mut font,
    };
    v.draw(&u, &mut canvas, 0, true);
    assert!(v.b.0.is_empty());
    v.p.sample = None;
    v.p.ended = false;
    for on in [true, false] {
        v.menu = "menu";
        ui::draw(&mut v, &u);
        u.cursor = v.b.0.iter().find(|(_, id)| *id == "above").unwrap().0.mid();
        v.input(&mut u, Input::Button(272, true));
        assert_eq!(v.above, on);
    }
    v.p.path = PathBuf::from("no-mostrar.mp4");
    assert!(!v.description().contains("no-mostrar"));
    for (n, icon) in [(0., "muted"), (0.3, "low"), (0.5, "medium"), (0.9, "high")] {
        v.p.set_volume(n);
        assert_eq!(volume_icon(&v.p), icon)
    }
    v.input(&mut u, Input::Wheel(1));
    assert_eq!((v.p.volume * 100.).round(), 85.);
    v.input(&mut u, Input::Key(103, String::new()));
    assert_eq!((v.p.volume * 100.).round(), 90.);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("video-zero/volume");
    v.p = Player::with_volume_file(Some(file.clone())).unwrap();
    v.p.set_volume(0.35);
    v.p = Player::with_volume_file(Some(file.clone())).unwrap();
    v.p.path = PathBuf::from("otro.mp4");
    v.input(&mut u, Input::Wheel(-1));
    assert_eq!((v.p.volume * 100.).round(), 40.);
    v.input(&mut u, Input::Wheel(1));
    assert_eq!((v.p.volume * 100.).round(), 35.);
    v.p.toggle_mute();
    v.input(&mut u, Input::Wheel(-1));
    assert_eq!(v.p.volume, 0.05);
    assert!(!v.p.mute);
    v.input(&mut u, Input::Wheel(1));
    assert_eq!(Player::with_volume_file(Some(file)).unwrap().volume, 0.);
    let end = v.volume_until.unwrap();
    v.tick(&mut u, end, &mut vec![]);
    assert!(v.volume_until.is_none());
    v.menu = "";
    for key in [28, 96, 87, 33] {
        for expected in [true, false] {
            u.action = Action::None;
            v.input(&mut u, Input::Key(key, String::new()));
            assert_eq!(v.full, expected);
            assert!(matches!(u.action, Action::Fullscreen(on) if on == expected));
        }
    }
    for position in [(2, 30), (420, 200)] {
        u.cursor = position;
        v.input(&mut u, Input::Button(273, true));
        assert!(!v.allow_edge_resize());
        if position.0 == 2 {
            ui::draw(&mut v, &u);
        }
        v.input(&mut u, Input::Button(272, true));
        assert!(u.quit);
        u.quit = false;
    }
}

#[test]
fn video_regressions_and_features() {
    let mut v = Video::new_base(Player::with_volume_file(None).unwrap(), false, false);
    let mut u = ui::window();
    // 1. Clicking padding inside popup does NOT dismiss the popup
    v.menu = "menu";
    ui::draw(&mut v, &u);
    let panel = v.b.0.iter().find(|(_, id)| *id == "noop").unwrap().0;
    u.cursor = (panel.0 + 2, panel.1 + 2); // padding edge inside panel
    v.input(&mut u, Input::Button(272, true));
    assert_eq!(v.menu, "menu");
    // 2. Volume popup alignment stays inside panel even at w = 288 (< 311)
    let (panel, line) = Video::volume_popup_rect(288, 162);
    assert!(line.0 >= panel.0 && line.0 + line.2 <= panel.0 + panel.2);
    // 3. Ghost click timer cleared on PointerLeave and key repeat suppressed on Ctrl+N
    v.last = Some(Instant::now());
    v.input(&mut u, Input::PointerLeave);
    assert!(v.last.is_none());
    // 4. A-B loop state transitions cleanly
    v.p.path = PathBuf::from("clip.mp4");
    v.p.pos = 10.0;
    v.act(&mut u, "ab-loop").unwrap();
    assert_eq!(v.p.ab_loop, (Some(10.0), None));
    v.p.pos = 25.0;
    v.act(&mut u, "ab-loop").unwrap();
    assert_eq!(v.p.ab_loop, (Some(10.0), Some(25.0)));
    v.act(&mut u, "ab-loop").unwrap();
    assert_eq!(v.p.ab_loop, (None, None));
}
