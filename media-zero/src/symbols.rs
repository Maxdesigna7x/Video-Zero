use super::*;

pub fn symbol(c: &mut Canvas, rect: Rect, id: &str) {
    macro_rules! mask {
        ($name:literal) => {
            include_bytes!(concat!("../icons/", $name, ".mask")).as_slice()
        };
    }
    let bytes = match id {
        "restart" | "retry" => mask!("view-refresh"),
        "resume" => mask!("document-open-recent"),
        "details" => mask!("edit-copy"),
        "install" => mask!("system-software-install"),
        "anyway" => mask!("media-playback-start"),
        "full" => mask!("view-fullscreen"),
        "exit-full" => mask!("view-restore"),
        "menu" => mask!("view-more"),
        "close" => mask!("window-close"),
        "max" => mask!("window-maximize"),
        "restore-window" => mask!("window-restore"),
        "min" => mask!("window-minimize"),
        "prev" => mask!("go-previous"),
        "next" => mask!("go-next"),
        "crop" => mask!("crop"),
        "info" => mask!("help-about"),
        "zoom-in" => mask!("zoom-toggle"),
        "zoom" => mask!("pan-down"),
        "settings" => mask!("settings"),
        "back" => mask!("skip-backwards-10"),
        "forward" => mask!("skip-forward-10"),
        "play" => mask!("media-playback-start"),
        "pause" => mask!("media-playback-pause"),
        "left" => mask!("object-rotate-left"),
        "right" => mask!("object-rotate-right"),
        "muted" => mask!("audio-volume-muted"),
        "low" => mask!("audio-volume-low"),
        "medium" => mask!("audio-volume-medium"),
        "high" => mask!("audio-volume-high"),
        _ => return,
    };
    let k = c.k as usize;
    let n = if matches!(id, "play" | "pause" | "anyway") {
        32
    } else {
        16
    };
    let offset = [0, 0, 1, 5, 14][k] * n * n;
    let side = n * k;
    let (cx, cy) = rect.scale(c.k).mid();
    let (x, y) = (cx - side as i32 / 2, cy - side as i32 / 2);
    for (iy, row) in bytes[offset..offset + side * side]
        .chunks_exact(side)
        .enumerate()
    {
        for (ix, &a) in row.iter().enumerate() {
            if a != 0 {
                c.dot(x + ix as i32, y + iy as i32, 0xffffff, a as u32 * 238 / 255)
            }
        }
    }
}

/// Blend over the media, keeping opaque video and photo pixels opaque.
pub fn overlay(c: &mut Canvas, r: Rect, radius: i32, ink: u32, alpha: u32) {
    let Rect(x, y, w, h) = r.scale(c.k);
    let radius = (radius * c.k).min(w / 2).min(h / 2).max(0);
    let stride = c.stride();
    for j in y.max(0)..(y + h).min(c.h * c.k) {
        let d = radius - (j - y).min(y + h - 1 - j);
        let edge = if d > 0 {
            radius as f32 - ((radius * radius) as f32 - (d as f32 - 0.5).powi(2)).sqrt()
        } else {
            0.
        };
        let pad = edge.ceil() as i32;
        let a = (x + pad).max(0);
        let b = (x + w - pad).min(stride);
        if a < b {
            for p in &mut c.p[(j * stride + a) as usize..(j * stride + b) as usize] {
                *p = mix(*p, ink, alpha)
            }
        }
        if pad > 0 {
            let a = ((pad as f32 - edge) * alpha as f32) as u32;
            c.dot(x + pad - 1, j, ink, a);
            c.dot(x + w - pad, j, ink, a);
        }
    }
}

/// Clip only the four corners of the premultiplied ARGB surface.
pub fn window_corners(c: &mut Canvas) {
    let (w, h) = (c.stride() as usize, (c.h * c.k) as usize);
    let radius = (15 * c.k as usize).min(w / 2).min(h / 2);
    for y in 0..radius {
        let dy = (radius - y) as f32 - 0.5;
        let end = radius as f32 - ((radius * radius) as f32 - dy * dy).sqrt();
        for x in 0..end.ceil() as usize {
            let a = (((x + 1) as f32 - end).max(0.) * 256.) as u32;
            for i in [
                y * w + x,
                (y + 1) * w - 1 - x,
                (h - 1 - y) * w + x,
                (h - y) * w - 1 - x,
            ] {
                let p = c.p[i];
                c.p[i] = (((p & 0xff00ff) * a >> 8) & 0xff00ff)
                    | ((((p >> 8) & 0xff00ff) * a) & 0xff00ff00);
            }
        }
    }
}
