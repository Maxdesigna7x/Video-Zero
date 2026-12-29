use gst::{ClockTime, State, prelude::*};
use gst_video::prelude::*;
use media_zero::*;
use std::{
    fs::File,
    hash::{DefaultHasher, Hash, Hasher},
    os::{fd::AsRawFd, unix::net::UnixDatagram},
    sync::{Arc, Mutex, mpsc},
};

#[link(name = "yuv")]
unsafe extern "C" {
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
    let mut hash = DefaultHasher::new();
    p.hash(&mut hash);
    p.metadata().ok()?.len().hash(&mut hash);
    Some(state_dir()?.join(format!("{:x}", hash.finish())))
}
enum Event {
    Error(String, String),
    Missing(String, String),
    Installed(PathBuf, gst_pbutils::InstallPluginsReturn),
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
    rotate: gst::Element,
    wake: UnixDatagram,
    events: mpsc::Receiver<Event>,
    pending: Arc<Mutex<Option<gst::Sample>>>,
    subs: bool,
    pub sample: Option<gst::Sample>,
    pub path: PathBuf,
    pub paused: bool,
    pub ended: bool,
    volume_file: Option<PathBuf>,
    pub volume: f64,
    pub mute: bool,
    pub looping: bool,
    pub speed: f64,
    pub angle: i32,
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
            if gst::ElementFactory::find("dav1ddec").is_none() {
                if let Err(e) = gstdav1d::plugin_register_static() {
                    eprintln!("AV1: {e}")
                }
            }
        });
        let pipeline = gst::ElementFactory::make("playbin").build()?;
        if std::env::var_os("ZERO_VIDEO_HW").is_none() {
            let flags = pipeline.property_value("flags");
            if let Some(class) = gst::glib::FlagsClass::with_type(flags.type_())
                && let Ok(v) = class.set_by_nick(flags, "force-sw-decoders")
            {
                pipeline.set_property_from_value("flags", &v)
            }
        }
        let rotate = gst::ElementFactory::make("videoflip").build()?;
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
        let sink = gst_app::AppSink::builder()
            .sync(true)
            .max_buffers(1)
            .drop(true)
            .caps(
                &gst::Caps::builder("video/x-raw")
                    .field("format", "BGRA")
                    .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
                    .build(),
            )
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
            rotate,
            wake,
            events,
            pending,
            subs: true,
            sample: None,
            path: PathBuf::new(),
            paused: true,
            ended: false,
            volume_file,
            volume,
            mute: false,
            looping: false,
            speed: 1.,
            angle: 0,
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
            self.rotate.set_property_from_str("method", "none");
            self.paused = false;
        }
        self.path = p;
        self.ended = false;
        self.sample = None;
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
            .set_property("suburi", sub.as_deref().map(uri).transpose()?);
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
    pub fn silence_audio(&self, off: bool) -> Fallible {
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
        // Changing playbin flags rebuilds the sink graph, which can race a
        // simultaneous flush seek. Mute the existing overlay in place.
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
                format!(
                    "Pista {} · {}{}",
                    i + 1,
                    label,
                    if current == i && (audio || self.subs) {
                        "|Activa"
                    } else {
                        ""
                    }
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
            // Flushing playbin while input-selector is renegotiating the new
            // audio caps can deadlock. Never flush on track selection itself.
            if audio && !self.paused {
                self.switch_until = Some(Instant::now() + Duration::from_millis(120))
            }
        }
        Ok(())
    }
    pub fn turn(&mut self, delta: i32) {
        self.angle = (self.angle + delta).rem_euclid(4);
        self.rotate.set_property_from_str(
            "method",
            ["none", "clockwise", "rotate-180", "counterclockwise"][self.angle as usize],
        );
    }
    pub fn set_volume(&mut self, v: f64) {
        self.volume = v.clamp(0., 1.);
        self.mute = false;
        self.pipeline.set_property("volume", self.volume.powi(3));
        self.pipeline.set_property("mute", false);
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
            std::thread::sleep(t.saturating_duration_since(Instant::now()))
        }
    }
    pub fn toggle(&mut self) -> Fallible {
        self.settle_track();
        if self.ended {
            self.seek(0., self.speed)?
        }
        self.pipeline.set_state(if self.paused {
            State::Playing
        } else {
            State::Paused
        })?;
        self.paused = !self.paused;
        if self.paused {
            self.pipeline.state(ClockTime::from_mseconds(350)).0?;
        }
        Ok(())
    }
    pub fn seek(&mut self, secs: f64, speed: f64) -> Fallible {
        self.settle_track();
        let pos = secs.clamp(0., self.duration);
        self.pipeline.seek(
            speed,
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            gst::SeekType::Set,
            ClockTime::from_mseconds((pos * 1000.) as u64),
            gst::SeekType::None,
            ClockTime::NONE,
        )?;
        self.pos = pos;
        self.seeked = Some((pos * 1e6) as i64);
        self.speed = speed;
        self.ended = false;
        self.resume = 0.;
        Ok(())
    }
    pub fn poll(&mut self, fds: &mut Vec<libc::pollfd>) -> Fallible<bool> {
        fds.push(libc::pollfd {
            fd: self.wake.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        let mut changed = false;
        while self.wake.recv(&mut [0]).is_ok() {
            changed = true
        }
        if let Some(s) = self.pending.lock().unwrap().take() {
            self.sample = Some(s);
            changed = true
        }
        while let Ok(e) = self.events.try_recv() {
            changed = true;
            match e {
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
        if changed
            && !self.ended
            && let Some(t) = self.pipeline.query_position::<ClockTime>()
        {
            self.pos = t.seconds_f64()
        }
        Ok(changed)
    }
    fn with_pixels(&self, render: impl FnOnce(&[u8], i32, i32, i32) -> Fallible) -> Fallible {
        let s = self.sample.as_ref().ok_or("Sin fotograma")?;
        let info = gst_video::VideoInfo::from_caps(s.caps().ok_or("Formato desconocido")?)?;
        let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(
            s.buffer().ok_or("Sin datos")?,
            &info,
        )?;
        let bytes = frame.plane_data(0)?;
        let (w, h, stride) = (
            frame.width() as i32,
            frame.height() as i32,
            frame.plane_stride()[0],
        );
        if !(1..=65535).contains(&w)
            || !(1..=65535).contains(&h)
            || stride < w * 4
            || bytes.len() < stride as usize * h as usize
        {
            return Err("Fotograma no válido".into());
        }
        render(bytes, w, h, stride)
    }
    pub fn paint(&self, c: &mut Canvas) -> Fallible {
        self.with_pixels(|src, w, h, stride| {
            let (cw, ch) = (c.stride(), c.h * c.k);
            let (ow, oh) = fit(w, h, cw, ch);
            let start = (((ch - oh) / 2) * cw + (cw - ow) / 2) as usize;
            // The validated BGRA plane remains mapped throughout the call. fit()
            // bounds both destination dimensions within this SHM canvas.
            let status = unsafe {
                ARGBScale(
                    src.as_ptr(),
                    stride,
                    w,
                    h,
                    c.p[start..].as_mut_ptr().cast(),
                    4 * cw,
                    ow,
                    oh,
                    2,
                )
            };
            if status != 0 {
                return Err("No se pudo escalar".into());
            }
            Ok(())
        })
    }
    pub fn screenshot(&self, p: &Path) -> Fallible {
        self.with_pixels(|src, w, h, stride| {
            let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
            for row in src.chunks_exact(stride as usize).take(h as usize) {
                for b in row[..w as usize * 4].chunks_exact(4) {
                    rgb.extend([b[2], b[1], b[0]])
                }
            }
            let mut enc = png::Encoder::new(File::create_new(p)?, w as u32, h as u32);
            enc.set_color(png::ColorType::Rgb);
            enc.write_header()?.write_image_data(&rgb)?;
            Ok(())
        })
    }
}
impl Drop for Player {
    fn drop(&mut self) {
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
        until(&mut p, |p| {
            p.with_pixels(|_, w, h, _| {
                if (w, h) == (180, 320) {
                    Ok(())
                } else {
                    Err("esperando giro".into())
                }
            })
            .is_ok()
        });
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
                    ff.args(["-pix_fmt", "yuv422p10le"]);
                }
                _ => {}
            }
            assert!(ff.arg(&file).status().unwrap().success(), "{video}");
            let mut p = Player::with_volume_file(None).unwrap();
            let audio_count = Arc::new(AtomicUsize::new(0));
            let count = audio_count.clone();
            let sink = gst_app::AppSink::builder()
                .sync(true)
                .callbacks(
                    gst_app::AppSinkCallbacks::builder()
                        .new_sample(move |sink| {
                            let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                            if sample.buffer().is_some_and(|b| b.size() > 0) {
                                count.fetch_add(1, Ordering::Relaxed);
                            }
                            Ok(gst::FlowSuccess::Ok)
                        })
                        .build(),
                )
                .build();
            p.pipeline.set_property("audio-sink", &sink);
            p.open(file, None).unwrap();
            let limit = Instant::now() + Duration::from_secs(4);
            let mut ok = false;
            while Instant::now() < limit && p.error.is_empty() && !p.ended {
                p.poll(&mut vec![]).unwrap();
                if p.pos > 0.12
                    && audio_count.load(Ordering::Relaxed) > 1
                    && p.with_pixels(|data, w, h, _| {
                        if w == 160
                            && h == 96
                            && data.chunks_exact(4).any(|c| c[2].abs_diff(c[0]) > 100)
                        {
                            Ok(())
                        } else {
                            Err("Sin color".into())
                        }
                    })
                    .is_ok()
                {
                    ok = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            if ok {
                println!("OK {ext} {video} {audio}")
            } else {
                failures.push(format!(
                    "{ext} {video} {audio}: {} {} {:?} frames={} audio={}",
                    p.error,
                    p.details,
                    p.missing,
                    p.sample.is_some(),
                    audio_count.load(Ordering::Relaxed)
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
