//! D-Bus callbacks enqueue controls. Only the Wayland thread drives playbin.
use crate::player::Player;
use media_zero::*;
use std::{
    collections::HashMap,
    os::{fd::AsRawFd, unix::net::UnixDatagram},
    sync::{Arc, Mutex, mpsc},
};
use zbus::{
    blocking::{Connection, connection::Builder},
    zvariant::{ObjectPath, OwnedValue, Str},
};
const ROOT: &str = "/org/mpris/MediaPlayer2";
const ROOT_IFACE: &str = "org.mpris.MediaPlayer2";
const IFACE: &str = "org.mpris.MediaPlayer2.Player";

pub enum Request {
    Toggle,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    Quit,
    Raise,
    Fullscreen(bool),
    Seek(f64),
    Position(f64),
    Rate(f64),
    Volume(f64),
    Loop(bool),
    Open(PathBuf),
}

struct Status {
    path: PathBuf,
    playing: bool,
    ended: bool,
    stopped: bool,
    volume: f64,
    pos: i64,
    duration: i64,
    rate: f64,
    repeat: bool,
    full: bool,
    can_next: bool,
    can_prev: bool,
}
impl Default for Status {
    fn default() -> Self {
        Self {
            path: PathBuf::new(),
            playing: false,
            ended: false,
            stopped: true,
            volume: 1.0,
            pos: 0,
            duration: 0,
            rate: 1.0,
            repeat: false,
            full: false,
            can_next: false,
            can_prev: false,
        }
    }
}
impl Status {
    fn playback(&self) -> &'static str {
        if self.path.as_os_str().is_empty() || self.ended || self.stopped {
            "Stopped"
        } else if self.playing {
            "Playing"
        } else {
            "Paused"
        }
    }
    fn metadata(&self) -> HashMap<&'static str, OwnedValue> {
        if self.path.as_os_str().is_empty() {
            return HashMap::new();
        }
        HashMap::from([
            (
                "mpris:trackid",
                ObjectPath::try_from("/org/mpris/MediaPlayer2/track/current")
                    .unwrap()
                    .into(),
            ),
            ("mpris:length", self.duration.into()),
        ])
    }
}

#[derive(Clone)]
struct Endpoint {
    state: Arc<Mutex<Status>>,
    tx: mpsc::Sender<Request>,
    wake: Arc<UnixDatagram>,
}
impl Endpoint {
    fn send(&self, r: Request) {
        let _ = self.tx.send(r);
        let _ = self.wake.send(&[1]);
    }
}

struct Root(Endpoint);
#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {
        self.0.send(Request::Raise)
    }
    #[zbus(property)]
    fn desktop_entry(&self) -> &str {
        "org.zero.Video"
    }
    #[zbus(property)]
    fn can_set_fullscreen(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn fullscreen(&self) -> bool {
        self.0.state.lock().unwrap().full
    }
    #[zbus(property)]
    fn set_fullscreen(&mut self, on: bool) {
        self.0.send(Request::Fullscreen(on))
    }

    fn quit(&self) {
        self.0.send(Request::Quit)
    }
    #[zbus(property)]
    fn identity(&self) -> &str {
        "Vídeo Zero"
    }
    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<&str> {
        vec!["file"]
    }
    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<&str> {
        vec!["video/mp4", "video/webm", "video/x-matroska", "video/quicktime"]
    }
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Endpoint {
    fn next(&self) {
        self.send(Request::Next)
    }
    fn previous(&self) {
        self.send(Request::Previous)
    }
    #[zbus(property)]
    fn shuffle(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn set_shuffle(&mut self, _on: bool) {}
    #[zbus(signal)]
    async fn seeked(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        position: i64,
    ) -> zbus::Result<()>;
    fn play_pause(&self) {
        self.send(Request::Toggle)
    }
    fn play(&self) {
        self.send(Request::Play)
    }
    fn pause(&self) {
        self.send(Request::Pause)
    }
    fn stop(&self) {
        self.send(Request::Stop)
    }
    fn seek(&self, offset: i64) {
        self.send(Request::Seek(offset as f64 / 1e6))
    }
    fn set_position(&self, track: ObjectPath<'_>, position: i64) {
        let dur = self.state.lock().unwrap().duration;
        if track.as_str() == "/org/mpris/MediaPlayer2/track/current"
            && position >= 0
            && (dur <= 0 || position <= dur)
        {
            self.send(Request::Position(position as f64 / 1e6))
        }
    }
    fn open_uri(&self, uri: &str) {
        if let Some(p) = local(uri) {
            self.send(Request::Open(p))
        }
    }
    #[zbus(property)]
    fn playback_status(&self) -> &str {
        self.state.lock().unwrap().playback()
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<&'static str, OwnedValue> {
        self.state.lock().unwrap().metadata()
    }
    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.state.lock().unwrap().volume
    }
    #[zbus(property)]
    fn set_volume(&mut self, v: f64) {
        if v.is_finite() {
            self.send(Request::Volume(v))
        }
    }
    #[zbus(property)]
    fn rate(&self) -> f64 {
        self.state.lock().unwrap().rate
    }
    #[zbus(property)]
    fn set_rate(&mut self, v: f64) {
        if v.is_finite() && v > 0.0 {
            self.send(Request::Rate(v.clamp(0.25, 3.)))
        }
    }
    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        0.25
    }
    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        3.
    }
    #[zbus(property)]
    fn loop_status(&self) -> &str {
        if self.state.lock().unwrap().repeat {
            "Track"
        } else {
            "None"
        }
    }
    #[zbus(property)]
    fn set_loop_status(&mut self, v: &str) {
        self.send(Request::Loop(v == "Track"))
    }
    #[zbus(property)]
    fn position(&self) -> i64 {
        self.state.lock().unwrap().pos
    }
    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_play(&self) -> bool {
        !self.state.lock().unwrap().path.as_os_str().is_empty()
    }
    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.can_play()
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.can_play()
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.state.lock().unwrap().can_next
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.state.lock().unwrap().can_prev
    }
}

pub enum PlaylistNav {
    None,
    Next,
    Previous,
}

pub struct Remote {
    conn: Connection,
    state: Arc<Mutex<Status>>,
    wake: UnixDatagram,
    rx: mpsc::Receiver<Request>,
}

impl Remote {
    pub fn new() -> Fallible<Self> {
        let (wake, s) = UnixDatagram::pair()?;
        wake.set_nonblocking(true)?;
        s.set_nonblocking(true)?;
        let state = Arc::new(Mutex::new(Status::default()));
        let (tx, rx) = mpsc::channel();
        let ep = Endpoint {
            state: state.clone(),
            tx,
            wake: Arc::new(s),
        };
        let conn = Builder::session()?
            .serve_at(ROOT, Root(ep.clone()))?
            .serve_at(ROOT, ep)?
            .name(format!(
                "org.mpris.MediaPlayer2.VideoZero.instance{}",
                std::process::id()
            ))?
            .build()?;
        Ok(Self {
            conn,
            state,
            wake,
            rx,
        })
    }

    pub fn spawn(notify: UnixDatagram) -> mpsc::Receiver<Self> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            if let Ok(remote) = Self::new() {
                let _ = tx.send(remote);
                let _ = notify.send(&[1]);
            }
        });
        rx
    }

    pub fn poll(
        &self,
        fds: &mut Vec<libc::pollfd>,
        p: &mut Player,
        u: &mut Ui,
        full: &mut bool,
        can_prev: bool,
        can_next: bool,
    ) -> Fallible<PlaylistNav> {
        fds.push(libc::pollfd {
            fd: self.wake.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        let mut drained = [0u8; 64];
        while self.wake.recv(&mut drained).is_ok() {}
        let mut nav = PlaylistNav::None;
        use Request::*;
        for req in self.rx.try_iter() {
            u.dirty();
            match req {
                Quit => u.quit = true,
                Raise => u.action = Action::Raise,
                Fullscreen(on) => {
                    *full = on;
                    u.action = Action::Fullscreen(on)
                }
                Open(path) => p.open(path, None)?,
                Volume(v) => p.set_volume(v),
                Loop(b) => {
                    p.looping = b;
                    remember("video-loop", b)
                }
                Next if can_next => nav = PlaylistNav::Next,
                Previous if can_prev => nav = PlaylistNav::Previous,
                _ if p.path.as_os_str().is_empty() => {}
                Play if p.paused => p.toggle()?,
                Pause if !p.paused => p.toggle()?,
                Toggle => p.toggle()?,
                Stop => p.stop()?,
                Seek(d) => p.seek(p.pos + d, p.speed)?,
                Position(v) => p.seek(v, p.speed)?,
                Rate(v) => p.seek(p.pos, v)?,
                _ => {}
            }
        }
        if let Some(pos) = p.seeked.take() {
            let _ = self
                .conn
                .emit_signal(None::<&str>, ROOT, IFACE, "Seeked", &(pos,));
        }
        let mut s = self.state.lock().unwrap();
        let full_changed = s.full != *full;
        s.full = *full;
        s.pos = (p.pos * 1e6) as i64;
        let duration = (p.duration * 1e6) as i64;
        let volume = if p.mute { 0. } else { p.volume };
        let player_changed = s.playing == p.paused
            || s.ended != p.ended
            || s.stopped != p.stopped
            || s.path != p.path
            || s.duration != duration
            || (s.volume - volume).abs() > 1e-6
            || (s.rate - p.speed).abs() > 1e-6
            || s.repeat != p.looping
            || s.can_next != can_next
            || s.can_prev != can_prev;
        let changed_player = if player_changed {
            s.playing = !p.paused;
            s.ended = p.ended;
            s.stopped = p.stopped;
            s.path.clone_from(&p.path);
            s.duration = duration;
            s.volume = volume;
            s.rate = p.speed;
            s.repeat = p.looping;
            s.can_next = can_next;
            s.can_prev = can_prev;
            let has_media = !s.path.as_os_str().is_empty();
            Some(HashMap::<&str, OwnedValue>::from([
                ("PlaybackStatus", Str::from(s.playback()).into()),
                ("Metadata", s.metadata().into()),
                ("Volume", volume.into()),
                ("Rate", s.rate.into()),
                (
                    "LoopStatus",
                    Str::from(if s.repeat { "Track" } else { "None" }).into(),
                ),
                ("CanPlay", has_media.into()),
                ("CanPause", has_media.into()),
                ("CanSeek", has_media.into()),
                ("CanGoNext", can_next.into()),
                ("CanGoPrevious", can_prev.into()),
            ]))
        } else {
            None
        };
        drop(s);

        if full_changed {
            let root_changed = HashMap::<&str, OwnedValue>::from([("Fullscreen", (*full).into())]);
            let _ = self.conn.emit_signal(
                None::<&str>,
                ROOT,
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                &(ROOT_IFACE, root_changed, Vec::<&str>::new()),
            );
        }
        if let Some(changed) = changed_player {
            let _ = self.conn.emit_signal(
                None::<&str>,
                ROOT,
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                &(IFACE, changed, Vec::<&str>::new()),
            );
        }
        Ok(nav)
    }
}
