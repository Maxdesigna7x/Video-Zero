//! Software rasterizer. Coordinates in logical pixels, pixels in premultiplied ARGB.
use ab_glyph::{Font, FontRef, VariableFont, point};
use std::{collections::HashMap, path::Path};

pub const BG: u32 = 0x181818;
pub const SIDE: u32 = 0x202020;
pub const WHITE: u32 = 0xf5f5f6;
pub const DIM: u32 = 0xa4a4ad;
pub const TEXT: u32 = 0xc9c9ce;
pub const ACCENT: u32 = 0x338ae8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect(pub i32, pub i32, pub i32, pub i32);
impl Rect {
    pub fn has(self, x: i32, y: i32) -> bool {
        x >= self.0 && x < self.0 + self.2 && y >= self.1 && y < self.1 + self.3
    }
    pub fn inset(self, n: i32) -> Self {
        Self(self.0 + n, self.1 + n, self.2 - 2 * n, self.3 - 2 * n)
    }
    pub fn scale(self, k: i32) -> Self {
        Self(self.0 * k, self.1 * k, self.2 * k, self.3 * k)
    }
    pub fn mid(self) -> (i32, i32) {
        (self.0 + self.2 / 2, self.1 + self.3 / 2)
    }
    pub fn intersect(self, other: Self) -> Self {
        let x0 = self.0.max(other.0);
        let y0 = self.1.max(other.1);
        let x1 = (self.0 + self.2).min(other.0 + other.2);
        let y1 = (self.1 + self.3).min(other.1 + other.3);
        Self(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
    }
}

#[inline(always)]
pub fn mix(a: u32, b: u32, n: u32) -> u32 {
    let i = 256 - n;
    let rb = ((a & 0xff00ff) * i + (b & 0xff00ff) * n) >> 8;
    let g = ((a & 0xff00) * i + (b & 0xff00) * n) >> 8;
    (((255 * n + (a >> 24) * i).min(65280) >> 8) << 24) | (rb & 0xff00ff) | (g & 0xff00)
}

struct Mask {
    ox: i32,
    oy: i32,
    w: i32,
    h: i32,
    advance: f32,
    alpha: Vec<u8>,
}

fn find_system_font(dir: &Path, mono: bool, depth: usize) -> Option<Vec<u8>> {
    if depth == 0 {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut fallback = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(bytes) = find_system_font(&path, mono, depth - 1) {
                return Some(bytes);
            }
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let ext_lo = ext.to_ascii_lowercase();
            if ext_lo == "ttf" || ext_lo == "otf" {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let is_mono = name.contains("mono") || name.contains("code");
                let preferred = if mono {
                    is_mono
                } else {
                    !is_mono && (name.contains("sans") || name.contains("regular"))
                };
                if preferred && let Ok(bytes) = std::fs::read(&path) {
                    if FontRef::try_from_slice(&bytes).is_ok() {
                        return Some(bytes);
                    }
                } else if fallback.is_none() {
                    fallback = Some(path);
                }
            }
        }
    }
    if let Some(p) = fallback
        && let Ok(bytes) = std::fs::read(&p)
        && FontRef::try_from_slice(&bytes).is_ok()
    {
        return Some(bytes);
    }
    None
}

pub struct Type {
    faces: [FontRef<'static>; 3],
    cache: HashMap<(char, u16, u8), Mask>,
    clip_px: Option<Rect>,
}

impl Type {
    pub fn new(mono: bool) -> Self {
        let path = std::env::var("ZERO_FONT").unwrap_or_default();
        let candidates: &[&str] = if mono {
            &[
                path.as_str(),
                "/usr/share/fonts/Adwaita/AdwaitaMono-Regular.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
                "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
                "/usr/share/fonts/liberation-mono/LiberationMono-Regular.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
                "/usr/share/fonts/noto/NotoSansMono-Regular.ttf",
                "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
                "/usr/share/fonts/TTF/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            ]
        } else {
            &[
                path.as_str(),
                "/usr/share/fonts/cantarell/Cantarell-VF.otf",
                "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
                "/usr/share/fonts/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
                "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                "/usr/share/fonts/TTF/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/freefont/FreeSans.ttf",
            ]
        };
        let bytes = candidates
            .iter()
            .filter(|p| !p.is_empty())
            .find_map(|p| {
                let b = std::fs::read(p).ok()?;
                FontRef::try_from_slice(&b).ok()?;
                Some(b)
            })
            .or_else(|| find_system_font(Path::new("/usr/share/fonts"), mono, 4))
            .or_else(|| find_system_font(Path::new("/run/current-system/sw/share/X11/fonts"), mono, 4))
            .expect("Define ZERO_FONT con la ruta de una fuente TrueType");
        // A single shared backing allocation for the three variable font weights.
        let base = FontRef::try_from_slice(bytes.leak()).expect("Fuente no compatible");
        let mut medium = base.clone();
        medium.set_variation(b"wght", 550.);
        let mut bold = base.clone();
        if let Some(face) = std::env::var_os("ZERO_FONT_BOLD")
            .and_then(|path| std::fs::read(path).ok())
            .filter(|bytes| FontRef::try_from_slice(bytes).is_ok())
        {
            bold = FontRef::try_from_slice(face.leak()).unwrap();
        } else {
            bold.set_variation(b"wght", 680.);
        }
        Self {
            faces: [base, medium, bold],
            cache: HashMap::new(),
            clip_px: None,
        }
    }

    pub fn clear_clip(&mut self) {
        self.clip_px = None;
    }

    fn get(&mut self, c: char, style: i32, k: i32) -> &Mask {
        let index = ((style / 100) as usize).min(2);
        let px = ((style % 100) * k).clamp(1, u16::MAX as i32);
        if self.cache.len() > 4096 {
            self.cache.clear();
        }
        self.cache
            .entry((c, px as u16, index as u8))
            .or_insert_with(|| {
                let f = &self.faces[index];
                let id = f.glyph_id(c);
                let factor = px as f32 / f.units_per_em().unwrap_or(1000.);
                let adv = f.h_advance_unscaled(id) * factor
                    - if px >= 26 * k { 0.55 * k as f32 } else { 0. };
                let mut mask = Mask {
                    ox: 0,
                    oy: 0,
                    w: 0,
                    h: 0,
                    advance: adv,
                    alpha: Vec::new(),
                };
                if let Some(out) = f.outline_glyph(
                    id.with_scale_and_position(f.height_unscaled() * factor, point(0., 0.)),
                ) {
                    let b = out.px_bounds();
                    let w = (b.width().ceil() as i32).max(0);
                    let h = (b.height().ceil() as i32).max(0);
                    mask.ox = b.min.x as i32;
                    mask.oy = b.min.y as i32;
                    mask.w = w;
                    mask.h = h;
                    if w > 0 && h > 0 {
                        mask.alpha = vec![0u8; (w * h) as usize];
                        let stride = w as usize;
                        out.draw(|x, y, a| {
                            if a > 0. {
                                let idx = y as usize * stride + x as usize;
                                if let Some(slot) = mask.alpha.get_mut(idx) {
                                    *slot = (a * 255.).round() as u8;
                                }
                            }
                        });
                    }
                }
                mask
            })
    }
}

pub struct Canvas<'a> {
    pub p: &'a mut [u32],
    pub w: i32,
    pub h: i32,
    pub k: i32,
    pub font: &'a mut Type,
}

impl Canvas<'_> {
    #[inline]
    pub fn stride(&self) -> i32 {
        self.w * self.k
    }

    pub fn set_clip(&mut self, r: Option<Rect>) {
        let full = Rect(0, 0, self.w * self.k, self.h * self.k);
        self.font.clip_px = r.map(|rect| rect.scale(self.k).intersect(full));
    }

    #[inline]
    pub fn clip_px(&self) -> Rect {
        let full = Rect(0, 0, self.w * self.k, self.h * self.k);
        self.font.clip_px.map_or(full, |c| c.intersect(full))
    }

    #[inline]
    pub fn dot(&mut self, x: i32, y: i32, ink: u32, alpha: u32) {
        let clip = self.clip_px();
        if clip.has(x, y) {
            let stride = self.stride();
            let d = &mut self.p[(y * stride + x) as usize];
            *d = mix(*d, ink, alpha);
        }
    }

    pub fn rect(&mut self, r: Rect, ink: u32) {
        let clip = self.clip_px();
        let draw = r.scale(self.k).intersect(clip);
        if draw.2 <= 0 || draw.3 <= 0 {
            return;
        }
        let stride = self.stride();
        let fill = ink | 0xff000000;
        let x1 = draw.0 as usize;
        let x2 = (draw.0 + draw.2) as usize;
        for j in draw.1..(draw.1 + draw.3) {
            let row = (j * stride) as usize;
            self.p[row + x1..row + x2].fill(fill);
        }
    }

    pub fn rounded(&mut self, r: Rect, rad: i32, col: u32) {
        let Rect(x, y, w, h) = r.scale(self.k);
        if w <= 0 || h <= 0 {
            return;
        }
        let clip = self.clip_px();
        let y_start = y.max(clip.1);
        let y_end = (y + h).min(clip.1 + clip.3);
        if y_start >= y_end {
            return;
        }
        let cx0 = clip.0;
        let cx1 = clip.0 + clip.2;
        let stride = self.stride();
        let radius = (rad * self.k).min(w / 2).min(h / 2).max(0);
        let fill = col | 0xff000000;
        for j in y_start..y_end {
            let dy = radius - (j - y).min(y + h - 1 - j);
            // Fill the fully covered span. A shallow arc crosses several
            // pixels on the same scanline, especially at the top of a switch.
            let v = dy as f32 - 0.5;
            let pad = if dy > 0 {
                let inner = radius as f32 - 0.5;
                radius - ((inner * inner - v * v).max(0.0).sqrt() + 0.5) as i32
            } else {
                0
            };
            let a = (x + pad).max(cx0);
            let b = (x + w - pad).min(cx1);
            if a < b {
                self.p[(j * stride + a) as usize..(j * stride + b) as usize].fill(fill);
            }
            for offset in (0..pad).rev() {
                let u = (radius - offset) as f32 - 0.5;
                let alpha = radius as f32 + 0.5 - (u * u + v * v).sqrt();
                if alpha <= 0. {
                    break;
                }
                let coverage = (alpha.min(1.) * 256.).round() as u32;
                let lx = x + offset;
                if lx >= cx0 && lx < cx1 {
                    let d = &mut self.p[(j * stride + lx) as usize];
                    *d = mix(*d, col, coverage);
                }
                let rx = x + w - 1 - offset;
                if rx >= cx0 && rx < cx1 {
                    let d = &mut self.p[(j * stride + rx) as usize];
                    *d = mix(*d, col, coverage);
                }
            }
        }
    }

    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, thick: f32, col: u32) {
        let clip = self.clip_px();
        if clip.2 <= 0 || clip.3 <= 0 {
            return;
        }
        let (x, y, u, v) = (x0 * self.k, y0 * self.k, x1 * self.k, y1 * self.k);
        let r = thick * self.k as f32 * 0.5 + 0.5;
        let pad = r.ceil() as i32;
        let stride = self.stride();
        let (cx0, cy0, cx1, cy1) = (clip.0, clip.1, clip.0 + clip.2, clip.1 + clip.3);

        // Fast path for axis-aligned horizontal/vertical lines (avoids sqrt entirely).
        if y == v || x == u {
            let rx0 = (x.min(u) - pad).max(cx0);
            let rx1 = (x.max(u) + pad + 1).min(cx1);
            let ry0 = (y.min(v) - pad).max(cy0);
            let ry1 = (y.max(v) + pad + 1).min(cy1);
            if rx0 >= rx1 || ry0 >= ry1 {
                return;
            }
            if y == v {
                let half = (thick * self.k as f32 * 0.5).max(0.5);
                let fill = col | 0xff000000;
                for j in ry0..ry1 {
                    let dist = (j - y).abs() as f32;
                    let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
                    if cov <= 0.0 {
                        continue;
                    }
                    let row = (j * stride) as usize;
                    let ax0 = x.min(u).max(cx0);
                    let ax1 = (x.max(u) + 1).min(cx1);
                    if cov >= 1.0 {
                        if ax0 < ax1 {
                            self.p[row + ax0 as usize..row + ax1 as usize].fill(fill);
                        }
                    } else {
                        let a = (cov * 256.0) as u32;
                        if ax0 < ax1 {
                            for p in &mut self.p[row + ax0 as usize..row + ax1 as usize] {
                                *p = mix(*p, col, a);
                            }
                        }
                    }
                }
                return;
            } else {
                let half = (thick * self.k as f32 * 0.5).max(0.5);
                let ay0 = y.min(v).max(cy0);
                let ay1 = (y.max(v) + 1).min(cy1);
                for j in ay0..ay1 {
                    let row = (j * stride) as usize;
                    for i in rx0..rx1 {
                        let dist = (i - x).abs() as f32;
                        let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
                        if cov > 0.0 {
                            let d = &mut self.p[row + i as usize];
                            *d = if cov >= 1.0 {
                                col | 0xff000000
                            } else {
                                mix(*d, col, (cov * 256.0) as u32)
                            };
                        }
                    }
                }
                return;
            }
        }

        let (dx, dy) = ((u - x) as f32, (v - y) as f32);
        let norm = (dx * dx + dy * dy).max(1.);
        let inv_norm = 1.0 / norm;
        let r_sq = r * r;
        let j_min = (y.min(v) - pad).max(cy0);
        let j_max = (y.max(v) + pad).min(cy1 - 1);
        let i_min = (x.min(u) - pad).max(cx0);
        let i_max = (x.max(u) + pad).min(cx1 - 1);
        for j in j_min..=j_max {
            let b = (j - y) as f32;
            let row = (j * stride) as usize;
            for i in i_min..=i_max {
                let a = (i - x) as f32;
                let t = ((a * dx + b * dy) * inv_norm).clamp(0., 1.);
                let ex = a - t * dx;
                let ey = b - t * dy;
                let d2 = ex * ex + ey * ey;
                if d2 < r_sq {
                    let q = r - d2.sqrt();
                    if q > 0. {
                        let d = &mut self.p[row + i as usize];
                        *d = mix(*d, col, (q.min(1.) * 256.) as u32);
                    }
                }
            }
        }
    }

    pub fn width(&mut self, s: &str, style: i32) -> i32 {
        (s.chars()
            .take(512)
            .map(|ch| self.font.get(ch, style, self.k).advance)
            .sum::<f32>()
            / self.k as f32)
            .ceil() as i32
    }

    // style = weight index * 100 + font size. align = -1 left, 0 center, 1 right.
    pub fn text(&mut self, r: Rect, s: &str, style: i32, color: u32, align: i32) {
        if s.is_empty() || r.2 < 4 {
            return;
        }
        let clip = self.clip_px();
        if clip.2 <= 0 || clip.3 <= 0 {
            return;
        }
        let stride = self.stride();
        let k = self.k;
        let width = self.width(s, style);
        let clipped = width > r.2;
        let reserve = if clipped {
            self.font.get('…', style, k).advance
        } else {
            0.0
        };
        let mut pen = (r.0 + (r.2 - width).max(0) * (align + 1) / 2) * k;
        let end = ((r.0 + r.2) * k).min(clip.0 + clip.2);
        let clip_x0 = clip.0;
        let clip_y0 = clip.1;
        let clip_y1 = clip.1 + clip.3;
        let baseline = (r.1 + r.3 / 2) * k + ((style % 100) * k * 37 + 50) / 100;
        let mut at = pen as f32;
        let limit = ((r.0 + r.2) * k) as f32 - reserve;
        for ch in s.chars().take(512) {
            let mut last = false;
            let m = {
                let candidate = self.font.get(ch, style, k);
                if clipped && at + candidate.advance > limit {
                    last = true;
                    self.font.get('…', style, k)
                } else {
                    candidate
                }
            };
            let adv = m.advance;
            if m.w > 0 && m.h > 0 {
                let gx0 = pen + m.ox;
                let gy0 = baseline + m.oy;
                let x0 = gx0.max(clip_x0);
                let x1 = (gx0 + m.w).min(end);
                let y0 = gy0.max(clip_y0);
                let y1 = (gy0 + m.h).min(clip_y1);
                if x0 < x1 && y0 < y1 {
                    let mw = m.w as usize;
                    let sx_off = (x0 - gx0) as usize;
                    let count = (x1 - x0) as usize;
                    for y in y0..y1 {
                        let sy = (y - gy0) as usize;
                        let src = &m.alpha[sy * mw + sx_off..sy * mw + sx_off + count];
                        let dst_start = (y * stride + x0) as usize;
                        let dst = &mut self.p[dst_start..dst_start + count];
                        for (d, &a) in dst.iter_mut().zip(src) {
                            if a != 0 {
                                *d = mix(*d, color, a as u32);
                            }
                        }
                    }
                }
            }
            if last {
                break;
            }
            at += adv;
            pen = at.round() as i32;
        }
    }

    pub fn left(&mut self, r: Rect, s: &str, style: i32, color: u32) {
        self.text(r, s, style, color, -1)
    }
    pub fn center(&mut self, r: Rect, s: &str, style: i32, color: u32) {
        self.text(r, s, style, color, 0)
    }
    pub fn right(&mut self, r: Rect, s: &str, style: i32, color: u32) {
        self.text(r, s, style, color, 1)
    }

    pub fn glyph(
        &mut self,
        x: i32,
        baseline: i32,
        ch: char,
        px: i32,
        ink: u32,
        bold: bool,
        italic: bool,
    ) {
        let clip = self.clip_px();
        let (cx0, cy0, cx1, cy1) = (clip.0, clip.1, clip.0 + clip.2, clip.1 + clip.3);
        let k = self.k;
        let step = self.stride();
        let mask = self.font.get(ch, px, k);
        if mask.w <= 0 || mask.h <= 0 {
            return;
        }
        let mw = mask.w as usize;
        for by in 0..mask.h {
            let y = mask.oy + by;
            let yy = baseline * k + y;
            if yy < cy0 || yy >= cy1 {
                continue;
            }
            let slant = if italic { y / 5 } else { 0 };
            let row = &mask.alpha[by as usize * mw..(by as usize + 1) * mw];
            let base = (yy * step) as usize;
            for (bx, &t) in row.iter().enumerate() {
                if t == 0 {
                    continue;
                }
                let xx = x * k + mask.ox + bx as i32 - slant;
                if xx >= cx0 && xx < cx1 {
                    let i = base + xx as usize;
                    self.p[i] = mix(self.p[i], ink, t as u32);
                    if bold && xx + 1 < cx1 {
                        self.p[i + 1] = mix(self.p[i + 1], ink, t as u32 * 2 / 3);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_rect_constrains_drawing() {
        let mut font = Type::new(false);
        let mut buf = vec![0xff000000u32; 100 * 100];
        let mut c = Canvas {
            p: &mut buf,
            w: 100,
            h: 100,
            k: 1,
            font: &mut font,
        };
        c.set_clip(Some(Rect(20, 20, 30, 30)));
        c.rect(Rect(0, 0, 100, 100), 0xffffff);
        c.set_clip(None);
        assert_eq!(buf[10 * 100 + 10], 0xff000000);
        assert_eq!(buf[25 * 100 + 25], 0xffffffff);
        assert_eq!(buf[55 * 100 + 55], 0xff000000);
    }

    #[test]
    fn high_dpi_glyph_cache_no_collision() {
        let mut font = Type::new(false);
        let a = font.get('A', 64, 4).advance; // px = 256, index = 0
        let b = font.get('A', 100 + 0, 4).advance; // px = 1, index = 1 (previously collided at 256!)
        assert!(a > b * 10.0, "expected distinct glyph metrics: {a} vs {b}");
    }
}
