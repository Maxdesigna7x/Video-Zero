use gst::{ClockTime, State, prelude::*};
use gst_video::prelude::*;
use media_zero::*;
use std::{
    fs::File,
    os::{fd::AsRawFd, unix::net::UnixDatagram},
    sync::{Arc, Mutex, mpsc},
};

#[repr(C)]
struct YuvConstants {
    _private: [u8; 0],
}

#[link(name = "yuv")]
unsafe extern "C" {
    static kYuvI601Constants: YuvConstants;
    static kYuvJPEGConstants: YuvConstants;
    static kYuvH709Constants: YuvConstants;
    static kYuvF709Constants: YuvConstants;
    static kYuv2020Constants: YuvConstants;
    static kYuvV2020Constants: YuvConstants;

    fn ARGBScale(
        src: *const u8,
        stride: i32,
        w: i32,
        h: i32,
        dst: *mut u8,
        out_stride: i32,
        ow: i32,
        oh: i32,
        filter: i32,
    ) -> i32;

    fn I420Scale(
        src_y: *const u8,
        src_stride_y: i32,
        src_u: *const u8,
        src_stride_u: i32,
        src_v: *const u8,
        src_stride_v: i32,
        src_width: i32,
        src_height: i32,
        dst_y: *mut u8,
        dst_stride_y: i32,
        dst_u: *mut u8,
        dst_stride_u: i32,
        dst_v: *mut u8,
        dst_stride_v: i32,
        dst_width: i32,
        dst_height: i32,
        filtering: i32,
    ) -> i32;

    fn I420ToARGBMatrix(
        src_y: *const u8,
        src_stride_y: i32,
        src_u: *const u8,
        src_stride_u: i32,
        src_v: *const u8,
        src_stride_v: i32,
        dst_argb: *mut u8,
        dst_stride_argb: i32,
        yuvconstants: *const YuvConstants,
        width: i32,
        height: i32,
    ) -> i32;

    fn NV12Scale(
        src_y: *const u8,
        src_stride_y: i32,
        src_uv: *const u8,
        src_stride_uv: i32,
        src_width: i32,
        src_height: i32,
        dst_y: *mut u8,
        dst_stride_y: i32,
        dst_uv: *mut u8,
        dst_stride_uv: i32,
        dst_width: i32,
        dst_height: i32,
        filtering: i32,
    ) -> i32;

    fn NV12ToARGBMatrix(
        src_y: *const u8,
        src_stride_y: i32,
        src_uv: *const u8,
        src_stride_uv: i32,
        dst_argb: *mut u8,
        dst_stride_argb: i32,
        yuvconstants: *const YuvConstants,
        width: i32,
        height: i32,
    ) -> i32;
}

fn yuv_matrix(info: &gst_video::VideoInfo) -> *const YuvConstants {
    let color = info.colorimetry();
    let full = color.range() == gst_video::VideoColorRange::Range0_255;
    unsafe {
        match color.matrix() {
            gst_video::VideoColorMatrix::Bt709 => {
                if full {
                    &kYuvF709Constants
                } else {
                    &kYuvH709Constants
                }
            }
            gst_video::VideoColorMatrix::Bt2020 => {
                if full {
                    &kYuvV2020Constants
                } else {
                    &kYuv2020Constants
                }
            }
            gst_video::VideoColorMatrix::Bt601
            | gst_video::VideoColorMatrix::Smpte240m
            | gst_video::VideoColorMatrix::Fcc => {
                if full {
                    &kYuvJPEGConstants
                } else {
                    &kYuvI601Constants
                }
            }
            _ => {
                // Default HD (>= 720p) to BT.709, SD to BT.601.
                if info.height() >= 720 || info.width() >= 1280 {
                    if full {
                        &kYuvF709Constants
                    } else {
                        &kYuvH709Constants
                    }
                } else if full {
                    &kYuvJPEGConstants
                } else {
                    &kYuvI601Constants
                }
            }
        }
    }
}

pub fn hw_enabled() -> bool {
    std::env::var("ZERO_VIDEO_HW")
        .ok()
        .is_some_and(|v| {
            let s = v.trim().to_ascii_lowercase();
            !s.is_empty() && !matches!(s.as_str(), "0" | "false" | "no" | "off")
        })
}

fn fnv1a_64(bytes: &[u8], len: u64) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    for b in len.to_le_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn uri(p: &Path) -> Fallible<String> {
    Ok(Url::from_file_path(p).map_err(|_| "Ruta inválida")?.into())
}
fn state_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))?;
    Some(base.join("video-zero"))
}
fn history(p: &Path) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let len = p.metadata().ok()?.len();
    let h = fnv1a_64(p.as_os_str().as_bytes(), len);
    Some(state_dir()?.join(format!("{h:016x}")))
}

fn find_sidecar_subtitle(video: &Path) -> Option<PathBuf> {
    let parent = video.parent()?;
    let stem = video.file_stem()?.to_string_lossy();
    for suffix in ["", ".es", ".en"] {
        for ext in ["srt", "vtt", "ass", "ssa"] {
            let candidate = parent.join(format!("{stem}{suffix}.{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn parse_orientation_turns(tag: &str) -> i32 {
    match tag {
        "rotate-90" => 1,
        "rotate-180" => 2,
        "rotate-270" => 3,
        _ => 0,
    }
}

enum Event {
    Error(String, String),
    Missing(String, String),
    Installed(PathBuf, gst_pbutils::InstallPluginsReturn),
    Orientation(i32),
    End,
    Ready,
}

pub struct Player {
    switch_until: Option<Instant>,
    pub missing: Option<(String, String)>,
    pub details: String,
    pub installing: bool,
    reply: mpsc::Sender<Event>,
    notify: UnixDatagram,
    pipeline: gst::Element,
    sink: gst_app::AppSink,
    rotate: gst::Element,
    wake: UnixDatagram,
    events: mpsc::Receiver<Event>,
    pending: Arc<Mutex<Option<gst::Sample>>>,
    subs: bool,
    pub audio_off: bool,
    pub sample: Option<gst::Sample>,
    frame_gen: u64,
    scaled_cache: Option<(u64, i32, i32, Vec<u32>)>,
    yuv_scratch: Vec<u8>,
    pub path: PathBuf,
    pub paused: bool,
    pub ended: bool,
    pub stopped: bool,
    volume_file: Option<PathBuf>,
    volume_save_at: Option<Instant>,
    pub volume: f64,
    pub mute: bool,
    pub looping: bool,
    pub ab_loop: (Option<f64>, Option<f64>),
    pub speed: f64,
    pub angle: i32,
    base_angle: i32,
    pub pos: f64,
    pub duration: f64,
    pub resume: f64,
    restore: Option<f64>,
    pub error: String,
    pub seeked: Option<i64>,
}

impl Player {
    pub fn new() -> Fallible<Self> {
        Self::with_volume_file(state_dir().map(|d| d.join("volume")))
    }
    pub fn with_volume_file(volume_file: Option<PathBuf>) -> Fallible<Self> {
        gst::init()?;
        static AV1: std::sync::Once = std::sync::Once::new();
        AV1.call_once(|| {
            if gst::ElementFactory::find("dav1ddec").is_none()
                && let Err(e) = gstdav1d::plugin_register_static()
            {
                eprintln!("AV1: {e}")
            }
        });
        let pipeline = gst::ElementFactory::make("playbin").build()?;
        if !hw_enabled() {
            let flags = pipeline.property_value("flags");
            if let Some(class) = gst::glib::FlagsClass::with_type(flags.type_())
                && let Ok(v) = class.set_by_nick(flags, "force-sw-decoders")
            {
                pipeline.set_property_from_value("flags", &v)
            }
        }
        let rotate = gst::ElementFactory::make("videoflip").build()?;
        rotate.set_property_from_str("method", "automatic");
        let (wake, signal) = UnixDatagram::pair()?;
        wake.set_nonblocking(true)?;
        signal.set_nonblocking(true)?;
        let (tx, events) = mpsc::channel();
        let reply = tx.clone();
        let wake_install = signal.try_clone()?;
        let notify = signal.try_clone()?;
        pipeline
            .bus()
            .ok_or("Sin bus")?
            .set_sync_handler(move |_, msg| {
                let event = match msg.view() {
                    gst::MessageView::Error(e) => Event::Error(
                        e.error().to_string(),
                        e.debug().map(|d| d.to_string()).unwrap_or_default(),
                    ),
                    gst::MessageView::Element(_)
                        if msg
                            .structure()
                            .is_some_and(|s| s.name() == "missing-plugin") =>
                    {
                        match gst_pbutils::MissingPluginMessage::parse(msg) {
                            Ok(m) => {
                                Event::Missing(m.description().into(), m.installer_detail().into())
                            }
                            Err(_) => return gst::BusSyncReply::Drop,
                        }
                    }
                    gst::MessageView::Tag(t) => {
                        if let Some(orient) = t.tags().get::<gst::tags::ImageOrientation>() {
                            Event::Orientation(parse_orientation_turns(orient.get()))
                        } else {
                            return gst::BusSyncReply::Drop;
                        }
                    }
                    gst::MessageView::Eos(_) => Event::End,
                    gst::MessageView::AsyncDone(_) => Event::Ready,
                    _ => return gst::BusSyncReply::Drop,
                };
                let _ = tx.send(event);
                let _ = notify.send(&[1]);
                gst::BusSyncReply::Drop
            });
        let pending = Arc::new(Mutex::new(None));
        let queue = pending.clone();
        let submit = Arc::new(move |s: gst::Sample| {
            *queue.lock().unwrap() = Some(s);
            let _ = signal.send(&[1]);
            Ok(gst::FlowSuccess::Ok)
        });
        let first = submit.clone();
        // Accept native planar YUV directly so GStreamer skips single-threaded videoconvert/videoscale.
        let caps = gst::Caps::builder("video/x-raw")
            .field("format", gst::List::new(["I420", "NV12", "BGRA"]))
            .build();
        let sink = gst_app::AppSink::builder()
            .sync(true)
            .max_buffers(1)
            .drop(true)
            .caps(&caps)
            .callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_preroll(move |sink| {
                        first(sink.pull_preroll().map_err(|_| gst::FlowError::Eos)?)
                    })
                    .new_sample(move |sink| {
                        submit(sink.pull_sample().map_err(|_| gst::FlowError::Eos)?)
                    })
                    .build(),
            )
            .build();
        pipeline.set_property("video-sink", &sink);
        pipeline.set_property("video-filter", &rotate);
        let volume = volume_file
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| (0.0..=1.0).contains(v))
            .unwrap_or(1.);
        Ok(Self {
            switch_until: None,
            missing: None,
            details: String::new(),
            installing: false,
            reply,
            notify: wake_install,
            pipeline,
            sink,
            rotate,
            wake,
            events,
            pending,
            subs: true,
            audio_off: false,
            sample: None,
            frame_gen: 0,
            scaled_cache: None,
            yuv_scratch: Vec::new(),
            path: PathBuf::new(),
            paused: true,
            ended: false,
            stopped: true,
            volume_file,
            volume_save_at: None,
            volume,
            mute: false,
            looping: false,
            ab_loop: (None, None),
            speed: 1.,
            angle: 0,
            base_angle: 0,
            pos: 0.,
            duration: 0.,
            resume: 0.,
            restore: None,
            error: String::new(),
            seeked: None,
        })
    }
    fn save(&self) {
        if self.duration > 0.
            && let Some(p) = history(&self.path)
        {
            if self.pos > 3. && self.pos < self.duration - 2. && !self.ended {
                if let Some(d) = p.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                let _ = std::fs::write(p, self.pos.to_string());
            } else {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    pub fn open(&mut self, p: PathBuf, sub: Option<PathBuf>) -> Fallible {
        self.save();
        self.pipeline.set_state(State::Null)?;
        while self.events.try_recv().is_ok() {}
        self.pending.lock().unwrap().take();
        self.restore = sub.as_ref().map(|_| self.pos);
        if sub.is_none() {
            self.speed = 1.;
            self.angle = 0;
            self.base_angle = 0;
            self.ab_loop = (None, None);
            self.rotate.set_property_from_str("method", "automatic");
            self.paused = false;
        }
        let effective_sub = sub.or_else(|| find_sidecar_subtitle(&p));
        self.path = p;
        self.ended = false;
        self.stopped = false;
        self.sample = None;
        self.scaled_cache = None;
        self.error.clear();
        self.details.clear();
        self.missing = None;
        self.pos = 0.;
        self.duration = 0.;
        self.resume = history(&self.path)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.);
        self.pipeline.set_property("uri", uri(&self.path)?);
        self.pipeline
            .set_property("suburi", effective_sub.as_deref().map(uri).transpose()?);
        self.subs = true;
        self.pipeline.set_property("volume", self.volume.powi(3));
        self.pipeline.set_property("mute", self.mute);
        self.silence_audio(false)?;
        self.pipeline.set_state(if self.paused {
            State::Paused
        } else {
            State::Playing
        })?;
        Ok(())
    }
    pub fn install(&mut self) -> Fallible {
        if self.installing {
            return Ok(());
        }
        let detail = self
            .missing
            .as_ref()
            .ok_or("No hay códecs pendientes")?
            .1
            .clone();
        if !gst_pbutils::missing_plugins::install_plugins_supported() {
            return Err(
                "No hay instalador de GStreamer. Copia los detalles para identificar el códec."
                    .into(),
            );
        }
        self.installing = true;
        let path = self.path.clone();
        let tx = self.reply.clone();
        let notify = self.notify.try_clone()?;
        std::thread::spawn(move || {
            let result =
                gst_pbutils::missing_plugins::install_plugins_sync(&[detail.as_str()], None);
            let _ = tx.send(Event::Installed(path, result));
            let _ = notify.send(&[1]);
        });
        Ok(())
    }
    pub fn silence_audio(&mut self, off: bool) -> Fallible {
        self.audio_off = off;
        let flags = self.pipeline.property_value("flags");
        let class =
            gst::glib::FlagsClass::with_type(flags.type_()).ok_or("No hay opciones de audio")?;
        if class.is_set_by_nick(&flags, "audio") != off {
            return Ok(());
        }
        let flags = if off {
            class.unset_by_nick(flags, "audio")
        } else {
            class.set_by_nick(flags, "audio")
        }
        .map_err(|_| "No se pudo seleccionar el audio")?;
        self.pipeline.set_property_from_value("flags", &flags);
        Ok(())
    }
    fn text_enabled(&mut self, show: bool) -> Fallible {
        let bin = self
            .pipeline
            .downcast_ref::<gst::Bin>()
            .ok_or("Sin reproductor")?;
        for element in bin.iterate_recurse().into_iter().flatten() {
            if element
                .factory()
                .is_some_and(|f| f.name() == "subtitleoverlay")
            {
                element.set_property("silent", !show);
                self.subs = show;
                return Ok(());
            }
        }
        if show {
            return Err("Sin capa de subtítulos".into());
        }
        Ok(())
    }
    pub fn tracks(&self, audio: bool) -> Vec<String> {
        let kind = if audio { "audio" } else { "text" };
        let current = self.pipeline.property::<i32>(&format!("current-{kind}"));
        (0..self.pipeline.property::<i32>(&format!("n-{kind}")))
            .map(|i| {
                let tags = self
                    .pipeline
                    .emit_by_name::<Option<gst::TagList>>(&format!("get-{kind}-tags"), &[&i]);
                let mut label = tags
                    .as_ref()
                    .and_then(|t| {
                        t.get::<gst::tags::LanguageCode>()
                            .map(|v| {
                                match v.get() {
                                    "es" | "spa" => "Español",
                                    "en" | "eng" => "Inglés",
                                    "pt" | "por" => "Portugués",
                                    "fr" | "fra" => "Francés",
                                    "de" | "deu" => "Alemán",
                                    "ja" | "jpn" => "Japonés",
                                    "it" | "ita" => "Italiano",
                                    other => other,
                                }
                                .to_owned()
                            })
                            .or_else(|| t.get::<gst::tags::Title>().map(|v| v.get().to_owned()))
                    })
                    .unwrap_or_else(|| "Sin idioma".into());
                if let Some(t) = tags
                    .as_ref()
                    .and_then(|tags| tags.get::<gst::tags::Title>())
                    && t.get() != label
                {
                    label.push_str(" · ");
                    label.push_str(t.get())
                }
                if audio
                    && let Some(pad) = self
                        .pipeline
                        .emit_by_name::<Option<gst::Pad>>("get-audio-pad", &[&i])
                    && let Some(caps) = pad.current_caps()
                    && let Some(Ok(n)) = caps.structure(0).map(|s| s.get::<i32>("channels"))
                {
                    label.push_str(&format!(" · {n} canales"))
                }
                // Prevent `|` inside embedded track titles from breaking menu column splitting.
                let safe_label = label.replace('|', "·");
                let active = current == i && if audio { !self.audio_off } else { self.subs };
                format!(
                    "Pista {} · {}{}",
                    i + 1,
                    safe_label,
                    if active { "|Activa" } else { "" }
                )
            })
            .collect()
    }
    pub fn track(&mut self, audio: bool, i: i32) -> Fallible {
        if audio {
            self.silence_audio(false)?;
        } else {
            self.text_enabled(i >= 0)?;
        }
        let key = if audio {
            "current-audio"
        } else {
            "current-text"
        };
        if i >= 0 && self.pipeline.property::<i32>(key) != i {
            self.pipeline.set_property(key, i);
            if audio && !self.paused {
                self.switch_until = Some(Instant::now() + Duration::from_millis(120))
            }
        }
        Ok(())
    }
    pub fn turn(&mut self, delta: i32) {
        self.angle = (self.angle + delta).rem_euclid(4);
        if self.angle == 0 {
            self.rotate.set_property_from_str("method", "automatic");
        } else {
            let total = (self.base_angle + self.angle).rem_euclid(4);
            self.rotate.set_property_from_str(
                "method",
                ["none", "clockwise", "rotate-180", "counterclockwise"][total as usize],
            );
        }
    }
    pub fn set_volume(&mut self, v: f64) {
        self.set_volume_inner(v, false);
    }
    pub fn set_volume_drag(&mut self, v: f64) {
        self.set_volume_inner(v, true);
    }
    fn set_volume_inner(&mut self, v: f64, defer_save: bool) {
        if !v.is_finite() {
            return;
        }
        self.volume = v.clamp(0., 1.);
        self.mute = false;
        self.pipeline.set_property("volume", self.volume.powi(3));
        self.pipeline.set_property("mute", false);
        if self.volume_file.is_some() {
            if defer_save {
                self.volume_save_at = Some(Instant::now() + Duration::from_millis(300));
            } else {
                self.flush_volume();
            }
        }
    }
    pub fn flush_volume(&mut self) {
        self.volume_save_at = None;
        if let Some(path) = &self.volume_file
            && let Err(e) = self.save_volume(path)
        {
            eprintln!("No se pudo guardar el volumen: {e}");
        }
    }
    fn save_volume(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write;
        let dir = path.parent().unwrap();
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        write!(file, "{}", self.volume)?;
        file.persist(path)?;
        Ok(())
    }
    pub fn toggle_mute(&mut self) {
        self.mute = !self.mute;
        self.pipeline.set_property("mute", self.mute)
    }
    fn settle_track(&mut self) {
        if let Some(t) = self.switch_until.take() {
            let rem = t.saturating_duration_since(Instant::now());
            if !rem.is_zero() {
                std::thread::sleep(rem);
            }
        }
    }
    pub fn stop(&mut self) -> Fallible {
        self.settle_track();
        if !self.paused {
            self.pipeline.set_state(State::Paused)?;
            self.paused = true;
        }
        self.seek(0., self.speed)?;
        self.stopped = true;
        Ok(())
    }
    pub fn toggle(&mut self) -> Fallible {
        self.settle_track();
        if self.ended {
            self.seek(0., self.speed)?
        }
        let target = if self.paused {
            State::Playing
        } else {
            State::Paused
        };
        self.pipeline.set_state(target)?;
        self.paused = !self.paused;
        self.stopped = false;
        if self.paused {
            let _ = self.pipeline.state(ClockTime::from_mseconds(120));
        }
        Ok(())
    }
    pub fn step_frame(&mut self, forward: bool) -> Fallible {
        if self.path.as_os_str().is_empty() {
            return Ok(());
        }
        if !self.paused {
            self.toggle()?;
        }
        if forward {
            let ev = gst::event::Step::new(gst::format::Buffers::from_u64(1), 1.0, true, false);
            if !self.sink.send_event(ev) {
                self.seek(self.pos + 1.0 / 30.0, self.speed)?;
            }
        } else {
            let step = self
                .sample
                .as_ref()
                .and_then(|s| s.caps())
                .and_then(|c| gst_video::VideoInfo::from_caps(c).ok())
                .map(|i| {
                    let fps = i.fps();
                    if fps.numer() > 0 && fps.denom() > 0 {
                        fps.denom() as f64 / fps.numer() as f64
                    } else {
                        1.0 / 30.0
                    }
                })
                .unwrap_or(1.0 / 30.0);
            self.seek((self.pos - step).max(0.0), self.speed)?;
        }
        Ok(())
    }
    pub fn seek(&mut self, secs: f64, speed: f64) -> Fallible {
        self.seek_mode(secs, speed, true)
    }
    pub fn seek_mode(&mut self, secs: f64, speed: f64, accurate: bool) -> Fallible {
        if !secs.is_finite() || !speed.is_finite() || speed <= 0.0 {
            return Ok(());
        }
        self.settle_track();
        let pos = if self.duration > 0.0 {
            secs.clamp(0., self.duration)
        } else {
            secs.max(0.)
        };
        let flags = if accurate {
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE
        } else {
            gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT | gst::SeekFlags::SNAP_NEAREST
        };
        self.pipeline.seek(
            speed,
            flags,
            gst::SeekType::Set,
            ClockTime::from_mseconds((pos * 1000.) as u64),
            gst::SeekType::None,
            ClockTime::NONE,
        )?;
        self.pos = pos;
        self.seeked = Some((pos * 1e6) as i64);
        self.speed = speed;
        self.ended = false;
        self.stopped = false;
        self.resume = 0.;
        Ok(())
    }
    pub fn next_volume_deadline(&self) -> Option<Instant> {
        self.volume_save_at
    }
    pub fn poll(&mut self, fds: &mut Vec<libc::pollfd>) -> Fallible<bool> {
        fds.push(libc::pollfd {
            fd: self.wake.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        if let Some(at) = self.volume_save_at
            && Instant::now() >= at
        {
            self.flush_volume();
        }
        // Drain wakeup datagrams without unconditionally flagging a redraw.
        let mut drained = [0u8; 64];
        while self.wake.recv(&mut drained).is_ok() {}
        let mut changed = false;
        if let Some(s) = self.pending.lock().unwrap().take() {
            self.sample = Some(s);
            self.frame_gen = self.frame_gen.wrapping_add(1);
            self.scaled_cache = None;
            changed = true
        }
        while let Ok(e) = self.events.try_recv() {
            changed = true;
            match e {
                Event::Orientation(turns) => {
                    self.base_angle = turns;
                    changed = false;
                }
                Event::Missing(name, detail) => {
                    self.error = format!("Falta el complemento {name}");
                    self.missing = Some((name, detail));
                    if self.sample.is_some() && !self.paused {
                        self.toggle()?
                    }
                }
                Event::Installed(path, result) => {
                    self.installing = false;
                    if path != self.path {
                        continue;
                    }
                    if matches!(
                        result,
                        gst_pbutils::InstallPluginsReturn::Success
                            | gst_pbutils::InstallPluginsReturn::PartialSuccess
                    ) {
                        gst::Registry::update()?;
                        self.open(path, None)?;
                    } else {
                        self.error = format!("No se instaló el complemento · {result:?}")
                    }
                }
                Event::Error(msg, details) => {
                    self.details = details;
                    self.paused = true;
                    self.error = msg;
                    self.pipeline.set_state(State::Null)?;
                }
                Event::End if self.looping => self.seek(0., self.speed)?,
                Event::End => {
                    self.paused = true;
                    self.ended = true;
                    self.pos = self.duration;
                    self.pipeline.set_state(State::Paused)?;
                }
                Event::Ready => {
                    self.duration = self
                        .pipeline
                        .query_duration::<ClockTime>()
                        .map_or(0., |t| t.seconds_f64());
                    if let Some(pos) = self.restore.take() {
                        self.seek(pos, self.speed)?
                    }
                }
            }
        }
        if (changed || (!self.paused && !self.ended && self.sample.is_none()))
            && !self.ended
            && let Some(t) = self.pipeline.query_position::<ClockTime>()
        {
            self.pos = t.seconds_f64();
            if let (Some(a), Some(b)) = self.ab_loop
                && b > a + 0.1
                && self.pos >= b
            {
                self.seek(a, self.speed)?;
            }
        }
        Ok(changed)
    }

    pub fn natural_size(&self) -> Option<(u32, u32)> {
        let caps = self.sample.as_ref()?.caps()?;
        let info = gst_video::VideoInfo::from_caps(caps).ok()?;
        let w = info.width();
        let h = info.height();
        let par = info.par();
        let dw = if par.numer() > 0 && par.denom() > 0 && par.numer() != par.denom() {
            ((w as f64 * par.numer() as f64 / par.denom() as f64).round() as u32).max(1)
        } else {
            w
        };
        Some((dw, h))
    }

    pub fn paint(&mut self, c: &mut Canvas) -> Fallible<Rect> {
        let s = self.sample.as_ref().ok_or("Sin fotograma")?;
        let info = gst_video::VideoInfo::from_caps(s.caps().ok_or("Formato desconocido")?)?;
        let (w, h) = (info.width() as i32, info.height() as i32);
        if !(1..=65535).contains(&w) || !(1..=65535).contains(&h) {
            return Err("Fotograma no válido".into());
        }
        let par = info.par();
        let disp_w = if par.numer() > 0 && par.denom() > 0 && par.numer() != par.denom() {
            ((w as f64 * par.numer() as f64 / par.denom() as f64).round() as i32).max(1)
        } else {
            w
        };
        let (cw, ch) = (c.stride(), c.h * c.k);
        let (ow, oh) = fit(disp_w, h, cw, ch);
        let ox = (cw - ow) / 2;
        let oy = (ch - oh) / 2;
        let dst_rect = Rect(ox, oy, ow, oh);

        // Reuse cached scaled frame when paused (zero libyuv work on UI hover/redraw).
        if let Some((cached_gen, cached_w, cached_h, ref buf)) = self.scaled_cache
            && cached_gen == self.frame_gen
            && cached_w == ow
            && cached_h == oh
        {
            let cw_u = cw as usize;
            let ow_u = ow as usize;
            for (row, src_line) in buf.chunks_exact(ow_u).enumerate() {
                let at = (oy as usize + row) * cw_u + ox as usize;
                c.p[at..at + ow_u].copy_from_slice(src_line);
            }
            return Ok(dst_rect);
        }

        let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(
            s.buffer().ok_or("Sin datos")?,
            &info,
        )?;
        let start = (oy * cw + ox) as usize;
        let dst_ptr: *mut u8 = c.p[start..].as_mut_ptr().cast();
        let dst_stride = 4 * cw;

        let status = match info.format() {
            gst_video::VideoFormat::I420 => {
                let (sy, su, sv) = (
                    frame.plane_stride()[0],
                    frame.plane_stride()[1],
                    frame.plane_stride()[2],
                );
                let py = frame.plane_data(0)?;
                let pu = frame.plane_data(1)?;
                let pv = frame.plane_data(2)?;
                let mat = yuv_matrix(&info);
                if ow == w && oh == h {
                    unsafe {
                        I420ToARGBMatrix(
                            py.as_ptr(),
                            sy,
                            pu.as_ptr(),
                            su,
                            pv.as_ptr(),
                            sv,
                            dst_ptr,
                            dst_stride,
                            mat,
                            ow,
                            oh,
                        )
                    }
                } else {
                    let uv_w = (ow + 1) / 2;
                    let uv_h = (oh + 1) / 2;
                    let y_len = (ow * oh) as usize;
                    let uv_len = (uv_w * uv_h) as usize;
                    let total = y_len + uv_len * 2;
                    if self.yuv_scratch.len() < total {
                        self.yuv_scratch.resize(total, 0);
                    }
                    let (dy, rest) = self.yuv_scratch[..total].split_at_mut(y_len);
                    let (du, dv) = rest.split_at_mut(uv_len);
                    let s1 = unsafe {
                        I420Scale(
                            py.as_ptr(),
                            sy,
                            pu.as_ptr(),
                            su,
                            pv.as_ptr(),
                            sv,
                            w,
                            h,
                            dy.as_mut_ptr(),
                            ow,
                            du.as_mut_ptr(),
                            uv_w,
                            dv.as_mut_ptr(),
                            uv_w,
                            ow,
                            oh,
                            2,
                        )
                    };
                    if s1 != 0 {
                        s1
                    } else {
                        unsafe {
                            I420ToARGBMatrix(
                                dy.as_ptr(),
                                ow,
                                du.as_ptr(),
                                uv_w,
                                dv.as_ptr(),
                                uv_w,
                                dst_ptr,
                                dst_stride,
                                mat,
                                ow,
                                oh,
                            )
                        }
                    }
                }
            }
            gst_video::VideoFormat::Nv12 => {
                let (sy, suv) = (frame.plane_stride()[0], frame.plane_stride()[1]);
                let py = frame.plane_data(0)?;
                let puv = frame.plane_data(1)?;
                let mat = yuv_matrix(&info);
                if ow == w && oh == h {
                    unsafe {
                        NV12ToARGBMatrix(
                            py.as_ptr(),
                            sy,
                            puv.as_ptr(),
                            suv,
                            dst_ptr,
                            dst_stride,
                            mat,
                            ow,
                            oh,
                        )
                    }
                } else {
                    let uv_w = ((ow + 1) / 2) * 2;
                    let uv_h = (oh + 1) / 2;
                    let y_len = (ow * oh) as usize;
                    let uv_len = (uv_w * uv_h) as usize;
                    let total = y_len + uv_len;
                    if self.yuv_scratch.len() < total {
                        self.yuv_scratch.resize(total, 0);
                    }
                    let (dy, duv) = self.yuv_scratch[..total].split_at_mut(y_len);
                    let s1 = unsafe {
                        NV12Scale(
                            py.as_ptr(),
                            sy,
                            puv.as_ptr(),
                            suv,
                            w,
                            h,
                            dy.as_mut_ptr(),
                            ow,
                            duv.as_mut_ptr(),
                            uv_w,
                            ow,
                            oh,
                            2,
                        )
                    };
                    if s1 != 0 {
                        s1
                    } else {
                        unsafe {
                            NV12ToARGBMatrix(
                                dy.as_ptr(),
                                ow,
                                duv.as_ptr(),
                                uv_w,
                                dst_ptr,
                                dst_stride,
                                mat,
                                ow,
                                oh,
                            )
                        }
                    }
                }
            }
            gst_video::VideoFormat::Bgra => {
                let bytes = frame.plane_data(0)?;
                let stride = frame.plane_stride()[0];
                if stride < w * 4 || bytes.len() < stride as usize * h as usize {
                    return Err("Fotograma no válido".into());
                }
                unsafe {
                    ARGBScale(
                        bytes.as_ptr(),
                        stride,
                        w,
                        h,
                        dst_ptr,
                        dst_stride,
                        ow,
                        oh,
                        2,
                    )
                }
            }
            _ => return Err("Formato de vídeo no admitido".into()),
        };
        if status != 0 {
            return Err("No se pudo escalar".into());
        }

        // Cache scaled ARGB frame when paused so UI animations/hover cost ~0 CPU.
        if self.paused {
            let cw_u = cw as usize;
            let ow_u = ow as usize;
            let mut buf = Vec::with_capacity(ow_u * oh as usize);
            for row in 0..oh as usize {
                let at = (oy as usize + row) * cw_u + ox as usize;
                buf.extend_from_slice(&c.p[at..at + ow_u]);
            }
            self.scaled_cache = Some((self.frame_gen, ow, oh, buf));
        }

        Ok(dst_rect)
    }

    #[cfg(test)]
    pub fn screenshot(&self, p: &Path) -> Fallible {
        let sample = self.sample.clone().ok_or("Sin fotograma")?;
        save_sample_png(&sample, p)
    }
}

pub fn save_sample_png(s: &gst::Sample, p: &Path) -> Fallible {
    let info = gst_video::VideoInfo::from_caps(s.caps().ok_or("Formato desconocido")?)?;
    let frame =
        gst_video::VideoFrameRef::from_buffer_ref_readable(s.buffer().ok_or("Sin datos")?, &info)?;
    let (w, h) = (info.width() as i32, info.height() as i32);
    if !(1..=65535).contains(&w) || !(1..=65535).contains(&h) {
        return Err("Fotograma no válido".into());
    }
    let bgra_owned: Vec<u8>;
    let (bgra, stride): (&[u8], usize) = match info.format() {
        gst_video::VideoFormat::Bgra => (frame.plane_data(0)?, frame.plane_stride()[0] as usize),
        gst_video::VideoFormat::I420 => {
            let mut out = vec![0u8; (w * h * 4) as usize];
            let mat = yuv_matrix(&info);
            let st = unsafe {
                I420ToARGBMatrix(
                    frame.plane_data(0)?.as_ptr(),
                    frame.plane_stride()[0],
                    frame.plane_data(1)?.as_ptr(),
                    frame.plane_stride()[1],
                    frame.plane_data(2)?.as_ptr(),
                    frame.plane_stride()[2],
                    out.as_mut_ptr(),
                    w * 4,
                    mat,
                    w,
                    h,
                )
            };
            if st != 0 {
                return Err("No se pudo convertir fotograma".into());
            }
            bgra_owned = out;
            (&bgra_owned, (w * 4) as usize)
        }
        gst_video::VideoFormat::Nv12 => {
            let mut out = vec![0u8; (w * h * 4) as usize];
            let mat = yuv_matrix(&info);
            let st = unsafe {
                NV12ToARGBMatrix(
                    frame.plane_data(0)?.as_ptr(),
                    frame.plane_stride()[0],
                    frame.plane_data(1)?.as_ptr(),
                    frame.plane_stride()[1],
                    out.as_mut_ptr(),
                    w * 4,
                    mat,
                    w,
                    h,
                )
            };
            if st != 0 {
                return Err("No se pudo convertir fotograma".into());
            }
            bgra_owned = out;
            (&bgra_owned, (w * 4) as usize)
        }
        _ => return Err("Formato no compatible".into()),
    };
    let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for row in bgra.chunks_exact(stride).take(h as usize) {
        for b in row[..w as usize * 4].as_chunks::<4>().0 {
            rgb.extend([b[2], b[1], b[0]])
        }
    }
    let mut enc = png::Encoder::new(File::create(p)?, w as u32, h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.write_header()?.write_image_data(&rgb)?;
    Ok(())
}

impl Drop for Player {
    fn drop(&mut self) {
        if self.volume_save_at.is_some() {
            self.flush_volume();
        }
        self.save();
        let _ = self.pipeline.set_state(State::Null);
    }
}

fn fit(w: i32, h: i32, cw: i32, ch: i32) -> (i32, i32) {
    let ratio = (cw as f64 / w as f64).min(ch as f64 / h as f64);
    (
        ((w as f64 * ratio).round() as i32).clamp(1, cw),
        ((h as f64 * ratio).round() as i32).clamp(1, ch),
    )
}

#[test]
fn aspect() {
    assert_eq!(fit(1920, 1080, 288, 162), (288, 162));
    assert_eq!(fit(1080, 1920, 288, 162), (91, 162));
    assert_eq!(fit(320, 180, 1920, 1080), (1920, 1080));
    assert_eq!(fit(1920, 1080, 640, 480), (640, 360));
    assert_eq!(fit(1080, 1920, 640, 480), (270, 480))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn until(p: &mut Player, ready: impl Fn(&Player) -> bool) {
        let limit = Instant::now() + Duration::from_secs(6);
        while !ready(p) {
            p.poll(&mut vec![]).unwrap();
            assert!(p.error.is_empty(), "{}", p.error);
            assert!(
                Instant::now() < limit,
                "Timeout at {} / {}",
                p.pos,
                p.duration
            );
            std::thread::sleep(Duration::from_millis(8));
        }
    }
    #[test]
    fn playback() {
        let dir = std::env::temp_dir().join(format!("video-zero-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("muestra con espacios.mkv");
        let srt = dir.join("texto.srt");
        std::fs::write(&srt, "1\n00:00:00,100 --> 00:00:02,900\nPrueba\n").unwrap();
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=320x180:rate=24",
                    "-f",
                    "lavfi",
                    "-i",
                    "anullsrc",
                    "-i"
                ])
                .arg(&srt)
                .args([
                    "-map",
                    "0",
                    "-map",
                    "1",
                    "-map",
                    "1",
                    "-map",
                    "2",
                    "-metadata:s:a:0",
                    "language=eng",
                    "-metadata:s:a:1",
                    "language=spa",
                    "-t",
                    "3",
                    "-c:v",
                    "libx264",
                    "-c:a",
                    "aac",
                    "-c:s",
                    "srt"
                ])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let volume_file = dir.join("volume");
        std::fs::write(&volume_file, "0.35").unwrap();
        let mut p = Player::with_volume_file(Some(volume_file)).unwrap();
        let audio = gst::ElementFactory::make("fakesink")
            .property("sync", true)
            .build()
            .unwrap();
        p.pipeline.set_property("audio-sink", &audio);
        p.open(path.clone(), None).unwrap();
        until(&mut p, |p| {
            p.sample.is_some() && p.pos > 0.15 && p.duration > 2.9
        });
        assert!((p.pipeline.property::<f64>("volume") - 0.35_f64.powi(3)).abs() < 1e-6);
        assert_eq!(p.tracks(true).len(), 2);
        assert_eq!(p.tracks(false).len(), 1);
        p.track(true, 1).unwrap();
        p.track(false, -1).unwrap();
        p.track(false, 0).unwrap();
        p.set_volume(0.4);
        p.toggle_mute();
        assert!(p.pipeline.property::<bool>("mute"));
        p.toggle().unwrap();
        assert!(p.paused);
        p.turn(1);
        p.seek(1., 1.5).unwrap();
        until(&mut p, |p| p.natural_size() == Some((180, 320)));
        // Test painting YUV directly onto Canvas
        let mut buf = vec![0u32; 320 * 180];
        let mut font = Type::new(false);
        let mut c = Canvas {
            p: &mut buf,
            w: 320,
            h: 180,
            k: 1,
            font: &mut font,
        };
        let vr = p.paint(&mut c).unwrap();
        assert!(vr.2 > 0 && vr.3 > 0);
        assert!(buf.iter().any(|&px| px != 0));
        let png = dir.join("frame.png");
        p.screenshot(&png).unwrap();
        assert!(png.metadata().unwrap().len() > 500);
        p.toggle().unwrap();
        p.looping = true;
        p.seek(2.8, 2.).unwrap();
        until(&mut p, |p| p.pos < 1.);
        p.looping = false;
        p.seek(2.8, 1.).unwrap();
        until(&mut p, |p| p.ended);
        p.toggle().unwrap();
        until(&mut p, |p| p.pos > 0.1 && p.pos < 1.);
        p.open(path, Some(srt)).unwrap();
        until(&mut p, |p| p.sample.is_some() && p.tracks(false).len() >= 2);
        drop(p);
        std::fs::remove_dir_all(dir).unwrap()
    }
}

#[cfg(test)]
mod codecs {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[test]
    fn formats() {
        let dir = tempfile::tempdir().unwrap();
        let mut failures = vec![];
        for (ext, video, audio) in [
            ("mp4", "libx264", "aac"),
            ("mp4", "libx265", "aac"),
            ("webm", "libvpx", "libvorbis"),
            ("webm", "libvpx-vp9", "libopus"),
            ("webm", "libaom-av1", "libopus"),
            ("mp4", "libaom-av1", "aac"),
            ("ogv", "libtheora", "libvorbis"),
            ("avi", "mpeg4", "libmp3lame"),
            ("mkv", "mpeg2video", "ac3"),
            ("mov", "prores_ks", "pcm_s16le"),
            ("mkv", "ffv1", "flac"),
            ("avi", "mjpeg", "pcm_s16le"),
        ] {
            let file = dir.path().join(format!("{video}.{ext}"));
            let mut ff = Command::new("ffmpeg");
            ff.args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x96:rate=25",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000",
                "-t",
                "1",
                "-c:v",
                video,
                "-c:a",
                audio,
                "-threads",
                "2",
            ]);
            match video {
                "libx265" => {
                    ff.args(["-x265-params", "log-level=error:pools=1", "-tag:v", "hvc1"]);
                }
                "libaom-av1" => {
                    ff.args(["-cpu-used", "8"]);
                }
                "prores_ks" => {
                    ff.args(["-profile:v", "0"]);
                }
                _ => {}
            }
            let status = ff.arg(&file).status().unwrap();
            assert!(status.success(), "ffmpeg {video}.{ext}");
            let mut p = Player::with_volume_file(None).unwrap();
            let audio_sink = gst::ElementFactory::make("fakesink")
                .property("sync", true)
                .build()
                .unwrap();
            p.pipeline.set_property("audio-sink", &audio_sink);
            p.open(file, None).unwrap();
            let limit = Instant::now() + Duration::from_secs(6);
            let frames = AtomicUsize::new(0);
            while frames.load(Ordering::Relaxed) < 3 && Instant::now() < limit {
                if p.poll(&mut vec![]).unwrap() && p.sample.is_some() {
                    frames.fetch_add(1, Ordering::Relaxed);
                }
                if !p.error.is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            if !p.error.is_empty() || frames.load(Ordering::Relaxed) < 3 {
                failures.push(format!(
                    "{video}.{ext}: frames={} err={}",
                    frames.load(Ordering::Relaxed),
                    p.error
                ));
            }
        }
        assert!(failures.is_empty(), "{failures:?}");
    }
}
