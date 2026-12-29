mod mpris;
mod player;
use media_zero::*;
use player::Player;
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
struct Video {
    remote: Option<mpris::Remote>,
    p: Player,
    b: Controls,
    menu: &'static str,
    quick_close: Rect,
    full: bool,
    overlay_timer: OverlayTimer,
    drag: &'static str,
    pressed: Option<(i32, i32)>,
    last: Option<Instant>,
    volume_until: Option<Instant>,
    time_mode: u8,
    page: usize,
    initial_max: bool,
    maximized: bool,
    above: bool,
}
impl Video {
    fn dismiss_popup(&mut self) {
        if self.menu == "quick-close" {
            self.b.clear();
        }
        self.menu = "";
    }
    fn open(&mut self, path: PathBuf) -> Fallible {
        self.dismiss_popup();
        if path.extension().is_some_and(|e| {
            ["srt", "ass", "vtt", "ssa", "sub"]
                .contains(&e.to_string_lossy().to_ascii_lowercase().as_str())
        }) && !self.p.path.as_os_str().is_empty()
        {
            self.p.open(self.p.path.clone(), Some(path))
        } else {
            self.p.open(path, None)
        }
    }
    fn act(&mut self, u: &mut Ui, id: &'static str) -> Fallible {
        if id == "noop" {
            return Ok(());
        }
        let old = self.menu;
        self.dismiss_popup();
        if window_action(u, id, &mut self.full) {
            return Ok(());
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
                if let Some(path) = rfd::FileDialog::new().set_title("Abrir vídeo").pick_file() {
                    self.open(path)?
                }
            }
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
                if let Some(sub) = rfd::FileDialog::new()
                    .add_filter("Subtítulos", &["srt", "vtt", "ass", "ssa", "sub"])
                    .pick_file()
                {
                    p.open(p.path.clone(), Some(sub))?
                }
            }
            "off" => p.track(false, -1)?,
            "folder" => reveal(&p.path)?,
            "shot" => {
                if let Some(out) = rfd::FileDialog::new()
                    .set_file_name("Fotograma.png")
                    .add_filter("PNG", &["png"])
                    .save_file()
                {
                    p.screenshot(&out)?
                }
            }
            "repeat" => {
                p.looping = !p.looping;
                remember("video-loop", p.looping);
                self.menu = "settings"
            }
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
                self.drag = id;
                p.seek(
                    p.duration * (u.cursor.0 - 34) as f64 / (u.width - 68) as f64,
                    p.speed,
                )?
            }
            "level" => {
                self.menu = "volume";
                self.drag = id;
                p.set_volume((u.cursor.0 - (u.width - 233)) as f64 / 180.)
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
                330,
                &[
                    ("", "Reproducir / pausar|Espacio"),
                    ("", "Saltar 10 segundos|←  →"),
                    ("", "Volumen|↑  ↓"),
                    ("", "Silenciar|M"),
                    ("", "Velocidad|[  ]"),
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
                let r = Rect((w - 306).max(5), (h - 172).max(46), 275, 52);
                b.0.push((r, "noop"));
                c.rounded(r, 12, PANEL);
                b.button(u, c, Rect(r.0 + 5, r.1 + 6, 42, 40), "mute", volume_icon(p));
                let line = Rect(w - 233, r.1 + 24, 180, 4);
                slider(c, line, if p.mute { 0. } else { p.volume });
                b.0.push((Rect(line.0 - 6, line.1 - 13, 192, 30), "level"))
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
fn shade(c: &mut Canvas) {
    let w = c.stride() as usize;
    let h = c.h * c.k;
    for (y, row) in c.p.chunks_exact_mut(w).enumerate() {
        let v = ((74 - y as i32 / c.k).max(0) * 2).max((180 - (h - y as i32) / c.k).max(0)) as u32;
        if v > 0 {
            for px in row {
                *px = mix(*px, 0, v)
            }
        }
    }
}
impl Media for Video {
    fn fullscreen(&self) -> bool {
        self.full
    }
    fn natural(&self) -> Option<(u32, u32)> {
        let caps = self.p.sample.as_ref()?.caps()?.structure(0)?;
        Some((
            caps.get::<i32>("width").ok()?.try_into().ok()?,
            caps.get::<i32>("height").ok()?.try_into().ok()?,
        ))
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
        if let Some(p) = s.lines().find_map(local)
            && let Err(e) = self.open(p)
        {
            self.p.error = e.to_string()
        }
        u.dirty()
    }
    fn input(&mut self, u: &mut Ui, e: Input) {
        u.dirty();
        match &e {
            Input::PointerLeave => {
                self.overlay_timer.hide(u);
                self.volume_until = None;
                self.pressed = None;
                self.drag = "";
                self.dismiss_popup();
                return;
            }
            Input::Motion | Input::Button(..) | Input::Wheel(_) => self.overlay_timer.show(u),
            _ => {}
        }
        let id = match e {
            Input::Button(_, false) => {
                self.pressed = None;
                self.drag = "";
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
                self.quick_close = Rect(x - 20, y - 20, 40, 40);
                return;
            }
            Input::Button(272, true) if self.menu == "quick-close" => {
                // The second click can arrive before the next frame.
                if self.quick_close.has(u.cursor.0, u.cursor.1) {
                    "close"
                } else {
                    ""
                }
            }
            Input::Button(272, true) => {
                let hit = self.b.hit(u.cursor);
                if !self.menu.is_empty()
                    && !self
                        .b
                        .0
                        .iter()
                        .rev()
                        .take_while(|(_, id)| *id != "noop")
                        .any(|(r, _)| r.has(u.cursor.0, u.cursor.1))
                {
                    self.dismiss_popup();
                    return;
                }
                if let Some(id) = hit {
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
            Input::Key(k, _) if u.ctrl() => match k {
                49 => "new",
                16 => "close",
                53 => "help",
                24 => "open",
                31 if u.alt() => "shot",
                17 => "close",
                _ => return,
            },
            Input::Key(k, _) => match k {
                1 if !self.menu.is_empty() => "",
                1 if self.full => "full",
                28 | 96 | 87 | 33 => "full",
                16 => "close",
                57 | 25 | 37 => "play",
                105 => "back",
                106 => "forward",
                103 => "up",
                108 => "down",
                50 => "mute",
                26 => "slower",
                27 => "faster",
                68 => "menu",
                59 => "help",
                _ => return,
            },
            _ => return,
        };
        if let Err(e) = self.act(u, id) {
            self.p.error = e.to_string()
        }
    }
    fn tick(&mut self, u: &mut Ui, now: Instant, fds: &mut Vec<libc::pollfd>) -> Instant {
        if self.initial_max {
            self.initial_max = false;
            u.action = Action::Max;
        }
        if u.max != self.maximized && !self.full {
            self.maximized = u.max;
            remember("video-max", u.max)
        }
        if let Some(remote) = &self.remote
            && let Err(e) = remote.poll(fds, &mut self.p, u, &mut self.full)
        {
            self.p.error = e.to_string();
            u.dirty()
        }
        match self.p.poll(fds) {
            Ok(true) => u.dirty(),
            Err(e) => {
                self.p.error = e.to_string();
                u.dirty()
            }
            _ => {}
        }
        let mut timeout = now + Duration::from_secs(3600);
        if let Some(last) = self.last {
            timeout = last + Duration::from_millis(320);
            if now >= timeout {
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
        let p = &self.p;
        let b = &mut self.b;
        b.clear();
        c.rect(Rect(0, 0, w, h), 0x09090b);
        if p.sample.is_none() {
            empty(
                b,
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
            if let Err(e) = p.paint(c) {
                c.center(Rect(10, 80, w - 20, 40), &e.to_string(), 17, WHITE)
            }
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
                    Rect(18, 56, 116, 40)
                };
                overlay(c, hud, 13, 0, 172);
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
            let line = if compact { h - 50 } else { h - 64 };
            let r = Rect(34, line, w - 68, 4);
            slider(c, r, p.pos / p.duration.max(0.001));
            b.0.push((Rect(26, line - 10, w - 52, 24), "seek"));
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
        b.header(u, c, false, "", self.full);
        if !p.error.is_empty() {
            c.rounded(Rect(12, 54, w - 24, 40), 10, 0x763c35);
            c.center(Rect(20, 54, w - 40, 40), &p.error, 16, WHITE);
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
            let bw = (w - 24) / choices.len() as i32;
            for (i, (id, t)) in choices.iter().enumerate() {
                let r = Rect(12 + bw * i as i32, 98, bw - 3, 36);
                c.rounded(r, 8, PANEL);
                b.button(u, c, r, id, t)
            }
        }
        self.popup(u, c)
    }
}
fn main() -> Fallible {
    let mut app = Video {
        remote: mpris::Remote::new().ok(),
        p: Player::new()?,
        b: Controls::default(),
        menu: "",
        quick_close: Rect(0, 0, 0, 0),
        full: false,
        overlay_timer: OverlayTimer::default(),
        drag: "",
        pressed: None,
        last: None,
        volume_until: None,
        time_mode: 0,
        page: 0,
        initial_max: false,
        maximized: false,
        above: false,
    };
    app.p.looping = preference("video-loop");
    app.time_mode = preference("video-remaining") as u8;
    app.initial_max = preference("video-max");
    if let Some(path) = args().into_iter().next()
        && let Err(e) = app.open(path)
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
    let mut v = Video {
        remote: None,
        p: Player::with_volume_file(None).unwrap(),
        b: Controls::default(),
        menu: "",
        quick_close: Rect(0, 0, 0, 0),
        full: false,
        overlay_timer: OverlayTimer::default(),
        drag: "",
        pressed: None,
        last: None,
        volume_until: None,
        time_mode: 0,
        page: 0,
        initial_max: false,
        maximized: false,
        above: false,
    };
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
