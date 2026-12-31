//! Shared drawing and window conventions of the two Wayland media clients.
mod access;
mod symbols;
pub use symbols::*;
mod windows;
pub use access::Media;
pub use randy_wayland::{paint::*, *};
pub use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
pub use {libc, rfd, url::Url};
pub type Fallible<T = ()> = Result<T, Box<dyn std::error::Error>>;
/// Driven by Wayland events and the existing poll deadline, never a polling thread.
pub struct OverlayTimer {
    delay: Duration,
    end: Option<Instant>,
}
impl Default for OverlayTimer {
    fn default() -> Self {
        let ms = std::env::var("ZERO_UI_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|ms| (100..=3_600_000).contains(ms))
            .unwrap_or(2000);
        Self {
            delay: Duration::from_millis(ms),
            end: None,
        }
    }
}
impl OverlayTimer {
    pub fn visible(&self) -> bool {
        self.end.is_some()
    }
    pub fn show(&mut self, u: &mut Ui) {
        if !self.visible() {
            u.dirty();
        }
        self.end = Some(Instant::now() + self.delay);
    }
    pub fn hide(&mut self, u: &mut Ui) {
        if self.end.take().is_some() {
            u.dirty();
        }
    }
    pub fn tick(&mut self, u: &mut Ui, now: Instant, next: Instant) -> Instant {
        if let Some(end) = self.end {
            if now < end {
                return next.min(end);
            }
            self.hide(u);
        }
        next
    }
}

pub fn local(s: &str) -> Option<PathBuf> {
    Url::parse(s).ok()?.to_file_path().ok()
}
pub fn args() -> Vec<PathBuf> {
    std::env::args_os()
        .skip(1)
        .filter_map(|s| {
            let p = local(&s.to_string_lossy()).unwrap_or_else(|| s.into());
            std::path::absolute(p).ok()
        })
        .collect()
}
pub fn title(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
pub fn folder(p: &Path) -> Fallible {
    let dir = p.parent().ok_or("Sin carpeta")?;
    if !Command::new("gio").arg("open").arg(dir).status()?.success() {
        return Err("No se pudo abrir la carpeta".into());
    }
    Ok(())
}
pub fn launch(app: impl Media + 'static, id: &str, name: &str, size: (i32, i32)) -> Fallible {
    let size = if std::env::var_os("ZERO_TEST_MONITOR").is_some() {
        (1280, 800)
    } else {
        size
    };
    let preview = std::env::var("ZERO_PREVIEW")
        .ok()
        .map(|s| (Instant::now() + Duration::from_millis(1200), s));
    run(
        access::Accessible::new(app, id)?,
        Options {
            title: name,
            id,
            size,
            min: (288, 162),
            fixed: false,
            bench: None,
            preview,
        },
    )
}
pub const PANEL: u32 = 0x282829;
pub const SURFACE: u32 = 0x353536;
#[derive(Default)]
pub struct Controls(
    pub Vec<(Rect, &'static str)>,
    pub std::collections::HashMap<usize, String>,
);
impl Controls {
    fn start(&self) -> usize {
        self.0
            .iter()
            .rposition(|(_, id)| *id == "noop")
            .map_or(0, |i| i + 1)
    }
    pub fn clear(&mut self) {
        self.0.clear();
        self.1.clear()
    }
    pub fn name(&mut self, name: &str) {
        self.1.insert(self.0.len(), name.to_string());
    }

    pub fn hit(&self, (x, y): (i32, i32)) -> Option<&'static str> {
        self.0
            .iter()
            .rev()
            .find(|(r, _)| r.has(x, y))
            .map(|(_, id)| *id)
    }
    pub fn button(&mut self, u: &Ui, c: &mut Canvas, r: Rect, id: &'static str, s: &str) {
        if s.len() > 2
            && !matches!(
                id,
                "back" | "forward" | "volume" | "zoom" | "mute" | "play" | "full"
            )
        {
            self.name(s)
        }
        self.0.push((r, id));
        if r.has(u.cursor.0, u.cursor.1) {
            overlay(c, r.inset(2), 9, 0xffffff, 38)
        }
        match id {
            "restart" | "resume" | "details" | "install" | "retry" | "anyway" => symbol(c, r, id),
            "max" if u.max => symbol(c, r, "restore-window"),
            "volume" | "play" | "mute" => symbol(c, r, s),
            "full" if s == "exit-full" => symbol(c, r, s),
            "settings" | "full" | "close" | "max" | "min" | "menu" | "prev" | "next" | "crop"
            | "info" | "back" | "forward" | "zoom" | "zoom-in" | "left" | "right" => {
                symbol(c, r, id)
            }
            _ => c.center(r, s, 217, WHITE),
        }
    }
    pub fn header(&mut self, u: &Ui, c: &mut Canvas, photo: bool, name: &str, full: bool) {
        let w = c.w;
        if !full {
            self.0.push((Rect(0, 0, w, 46), "move"));
        }
        if photo {
            if full {
                overlay(c, Rect(0, 0, w, 46), 0, 0, 155)
            } else {
                c.rect(Rect(0, 0, w, 46), PANEL)
            }
            c.center(
                Rect(50, 0, w - if full { 166 } else { 265 }, 46),
                name,
                217,
                WHITE,
            )
        }
        self.button(
            u,
            c,
            Rect(7, 5, 36, 36),
            "full",
            if full { "exit-full" } else { "" },
        );
        let ids = if full {
            &["menu"][..]
        } else {
            &["close", "max", "min", "menu"][..]
        };
        for (i, id) in ids.iter().enumerate() {
            let x = w - 42 - 36 * i as i32;
            if photo && !full && *id != "menu" {
                c.rounded(Rect(x + 5, 10, 26, 26), 13, SURFACE)
            }
            self.button(u, c, Rect(x, 5, 36, 36), id, "")
        }
        if photo {
            for (i, id) in ["info", "crop"].iter().enumerate() {
                self.button(
                    u,
                    c,
                    Rect(w - 42 - 36 * (i + ids.len()) as i32, 5, 36, 36),
                    id,
                    "",
                )
            }
        }
    }
    pub fn menu(
        &mut self,
        u: &Ui,
        c: &mut Canvas,
        x: i32,
        bottom: i32,
        rows: &[(&'static str, &str)],
    ) {
        if rows.is_empty() {
            return;
        }
        let h = 34.min(((c.h - 20) / rows.len() as i32).max(16));
        let y = (bottom.min(c.h - 4) - h * rows.len() as i32 - 12).max(4);
        let width = 302.min(c.w - 8);
        let x = x.clamp(4, c.w - width - 4);
        let rect = Rect(x, y, width, h * rows.len() as i32 + 12);
        self.0.push((rect, "noop"));
        c.rounded(rect, 14, 0x494949);
        c.rounded(rect.inset(1), 13, PANEL);
        for (i, &(id, t)) in rows.iter().enumerate() {
            let r = Rect(x + 6, y + 6 + i as i32 * h, width - 12, h);
            self.name(t);
            self.0.push((r, id));
            if id != "noop" && r.has(u.cursor.0, u.cursor.1) {
                c.rounded(r, 8, 0x424244)
            }
            let (a, b) = t.split_once('|').unwrap_or((t, ""));
            let bw = c.width(b, 16);
            c.left(
                Rect(r.0 + 12, r.1, width - 38 - bw, h),
                a,
                17.min(h - 2),
                WHITE,
            );
            c.right(Rect(r.0, r.1, width - 24, h), b, 16.min(h - 2), DIM)
        }
    }
}
pub fn window_action(u: &mut Ui, id: &str, full: &mut bool) -> bool {
    match id {
        "full" => {
            *full = !*full;
            u.action = Action::Fullscreen(*full)
        }
        "move" => u.action = Action::Move,
        "min" => u.action = Action::Min,
        "max" => u.action = Action::Max,
        "close" => u.quit = true,
        _ => return false,
    }
    true
}
pub fn empty(b: &mut Controls, u: &Ui, c: &mut Canvas, name: &str, msg: &str) {
    let (x, y) = (c.w / 2, (c.h / 2).max(109));
    c.center(Rect(18, y - 65, c.w - 36, 36), name, 226, WHITE);
    c.center(Rect(18, y - 28, c.w - 36, 30), msg, 17, TEXT);
    let r = Rect(x - 90, (y + 24).min(c.h - 46), 180, 42);
    c.rounded(r, 12, 0x246ace);
    b.button(u, c, r, "open", "Abrir archivo…")
}

fn state_file(key: &str) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))?;
    Some(base.join("media-zero").join(key))
}
pub fn preference(key: &str) -> bool {
    state_file(key)
        .and_then(|p| std::fs::read(p).ok())
        .is_some_and(|d| d == b"1")
}
pub fn remember(key: &str, value: bool) {
    if cfg!(test) {
        return;
    }
    if let Some(p) = state_file(key)
        && let Some(dir) = p.parent()
        && std::fs::create_dir_all(dir).is_ok()
    {
        let tmp = dir.join(format!(".{key}.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, if value { "1" } else { "0" }).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}
pub fn new_window() -> Fallible {
    let mut child = Command::new(std::env::current_exe()?).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}
pub fn reveal(p: &Path) -> Fallible {
    if let Ok(uri) = Url::from_file_path(p) {
        // RFC 3986 allows unescaped `'` in file URIs, which breaks GVariant single-quoted strings.
        let safe_uri = uri.as_str().replace('\'', "%27");
        let status = Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.FileManager1",
                "--object-path",
                "/org/freedesktop/FileManager1",
                "--method",
                "org.freedesktop.FileManager1.ShowItems",
            ])
            .arg(format!("['{safe_uri}']"))
            .arg("")
            .output();
        if status.is_ok_and(|s| s.status.success()) {
            return Ok(());
        }
    }
    folder(p)
}
