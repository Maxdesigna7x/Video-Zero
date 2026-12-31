//! Ctrl+Q reaches the other windows of this app in the same Wayland session.
//! Every receiver still goes through the ordinary unsaved-changes check.
use super::*;
use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    os::{
        fd::AsRawFd,
        unix::{fs::DirBuilderExt, net::UnixDatagram},
    },
};
pub struct Windows {
    socket: UnixDatagram,
    path: PathBuf,
}
impl Windows {
    pub fn register(id: &str) -> Option<Self> {
        let mut key = DefaultHasher::new();
        std::env::var_os("WAYLAND_DISPLAY")?.hash(&mut key);
        let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?)
            .join(format!("{id}-{:x}", key.finish()));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .ok()?;
        let path = dir.join(std::process::id().to_string());
        let _ = fs::remove_file(&path);
        let socket = UnixDatagram::bind(&path).ok()?;
        socket.set_nonblocking(true).ok()?;
        Some(Self { socket, path })
    }
    pub fn close_others(&self) {
        let Ok(peers) = fs::read_dir(self.path.parent().unwrap()) else {
            return;
        };
        for peer in peers.flatten() {
            let path = peer.path();
            if path != self.path && peer.file_name().to_string_lossy().parse::<u32>().is_ok() {
                if let Err(e) = self.socket.send_to(b"quit", &path)
                    && matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                    )
                {
                    let _ = fs::remove_file(&path);
                }
            }
        }
    }
    pub fn closing(&self, fds: &mut Vec<libc::pollfd>) -> bool {
        fds.push(libc::pollfd {
            fd: self.socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        let mut b = [0; 5];
        matches!(self.socket.recv(&mut b), Ok(4)) && &b[..4] == b"quit"
    }
}
impl Drop for Windows {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

// Respect compositor bounds, client minimums and an explicit benchmark geometry.
#[derive(Default)]
pub struct Sizing {
    pub bounds: (i32, i32, i32),
    previous: Option<(u32, u32)>,
}
impl Sizing {
    pub fn update(
        &mut self,
        u: &mut Ui,
        natural: Option<(u32, u32)>,
        video: bool,
        fullscreen: bool,
    ) {
        let Some((w, h)) = natural else { return };
        if w == 0 || h == 0 || self.previous == natural {
            return;
        }
        let initial = self.previous.is_none();
        self.previous = natural;
        if fullscreen
            || u.max
            || (!initial && !video)
            || std::env::var_os("ZERO_TEST_MONITOR").is_some()
        {
            return;
        }
        let (mw, mh, k) = self.bounds;
        if mw < 480 || mh < 495 {
            return;
        }
        let (w, h) = (w as f64, h as f64);
        let area = mw as f64 * mh as f64;
        let fraction = if area * (k as f64).powi(2) <= 1280. * 1024. {
            0.8
        } else {
            0.4
        };
        let factor = if initial {
            (area * fraction / (w * h)).sqrt().min(1.)
        } else {
            (u.width as f64 * u.height as f64 / (w * h)).sqrt()
        };
        // Keep one scale for both axes, including clips smaller than the window minimum.
        let factor = if video {
            factor.max(u.min.0 as f64 / w).max(u.min.1 as f64 / h)
        } else {
            factor
        };
        let scale = factor.min((mw - 20) as f64 / w).min((mh - 105) as f64 / h);
        let bar = if video { 0 } else { 46 };
        u.width = ((w * scale).round() as i32).clamp(u.min.0, 8192);
        u.height = ((h * scale).round() as i32 + bar).clamp(u.min.1, 8192);
        u.dirty()
    }
}
