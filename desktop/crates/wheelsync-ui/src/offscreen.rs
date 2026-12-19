//! Offscreen rendering without a window or GPU: runs egui frames against a plain
//! [`egui::Context`] and rasterises the tessellated meshes on the CPU.
//!
//! Used by the tests (the whole UI is laid out and painted headless, so CI catches panics
//! in drawing code) and by `examples/screenshots.rs`, which writes the PNG previews in
//! `reports/ui/`. Blending is done in sRGB space with premultiplied alpha, like egui's
//! own renderers; text is sampled bilinearly from the font atlas.

use eframe::egui::{self, Color32, Pos2, Rect, TextureId, ViewportId, epaint};
use std::collections::HashMap;

/// RGBA8 image, row-major, straight (non-premultiplied) alpha = 255 everywhere after a
/// render onto an opaque background.
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

struct Texture {
    w: usize,
    h: usize,
    px: Vec<Color32>,
}

/// A headless egui "window".
pub struct Offscreen {
    pub ctx: egui::Context,
    pub size: egui::Vec2,
    pub pixels_per_point: f32,
    textures: HashMap<TextureId, Texture>,
    time: f64,
}

impl Offscreen {
    pub fn new(width: f32, height: f32, pixels_per_point: f32) -> Self {
        Offscreen {
            ctx: egui::Context::default(),
            size: egui::vec2(width, height),
            pixels_per_point,
            textures: HashMap::new(),
            time: 0.0,
        }
    }

    fn input(&mut self, events: Vec<egui::Event>) -> egui::RawInput {
        self.time += 1.0 / 30.0;
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        raw.viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(self.pixels_per_point);
        raw
    }

    /// Run one frame. Returns the frame's output (textures are tracked internally).
    pub fn frame(
        &mut self,
        events: Vec<egui::Event>,
        mut ui_fn: impl FnMut(&mut egui::Ui),
    ) -> egui::FullOutput {
        let raw = self.input(events);
        let mut out = self.ctx.run_ui(raw, |ui| ui_fn(ui));
        self.apply_textures(&out.textures_delta);
        out.textures_delta.clear(); // applied above
        out
    }

    fn apply_textures(&mut self, delta: &epaint::textures::TexturesDelta) {
        for (id, ds) in &delta.set {
            for d in ds {
                let epaint::ImageData::Color(img) = &d.image;
                let [w, h] = img.resolution();
                let pixels = img.pixels();
                match d.pos {
                    None => {
                        self.textures.insert(
                            *id,
                            Texture {
                                w,
                                h,
                                px: pixels.to_vec(),
                            },
                        );
                    }
                    Some([x0, y0]) => {
                        if let Some(t) = self.textures.get_mut(id) {
                            for y in 0..h {
                                for x in 0..w {
                                    if x0 + x < t.w && y0 + y < t.h {
                                        t.px[(y0 + y) * t.w + x0 + x] = pixels[y * w + x];
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        for id in &delta.free {
            self.textures.remove(id);
        }
    }

    /// Rasterise `out` onto a background colour.
    pub fn rasterize(&self, out: egui::FullOutput, background: Color32) -> Image {
        let ppp = out.pixels_per_point;
        let w = (self.size.x * ppp).round() as usize;
        let h = (self.size.y * ppp).round() as usize;
        let bg = rgba_f(background);
        let mut buf = vec![bg; w * h];
        let prims = self.ctx.tessellate(out.shapes, ppp);
        for p in prims {
            let epaint::Primitive::Mesh(mesh) = p.primitive else {
                continue;
            };
            let clip = p.clip_rect;
            let clip = [
                (clip.min.x * ppp).floor().max(0.0) as i64,
                (clip.min.y * ppp).floor().max(0.0) as i64,
                ((clip.max.x * ppp).ceil() as i64).min(w as i64),
                ((clip.max.y * ppp).ceil() as i64).min(h as i64),
            ];
            let tex = self.textures.get(&mesh.texture_id);
            for tri in mesh.indices.as_chunks::<3>().0 {
                let v = [
                    &mesh.vertices[tri[0] as usize],
                    &mesh.vertices[tri[1] as usize],
                    &mesh.vertices[tri[2] as usize],
                ];
                draw_triangle(&mut buf, w, clip, ppp, v, tex);
            }
        }
        let mut rgba = Vec::with_capacity(w * h * 4);
        for px in buf {
            for c in px {
                rgba.push((c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
            }
        }
        Image {
            width: w,
            height: h,
            rgba,
        }
    }
}

fn rgba_f(c: Color32) -> [f32; 4] {
    [
        c.r() as f32 / 255.0,
        c.g() as f32 / 255.0,
        c.b() as f32 / 255.0,
        c.a() as f32 / 255.0,
    ]
}

fn sample(t: &Texture, u: f32, v: f32) -> [f32; 4] {
    // Bilinear, clamped.
    let x = (u * t.w as f32 - 0.5).clamp(0.0, (t.w - 1) as f32);
    let y = (v * t.h as f32 - 0.5).clamp(0.0, (t.h - 1) as f32);
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(t.w - 1), (y0 + 1).min(t.h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let p = |x: usize, y: usize| rgba_f(t.px[y * t.w + x]);
    let (a, b, c, d) = (p(x0, y0), p(x1, y0), p(x0, y1), p(x1, y1));
    std::array::from_fn(|i| {
        let top = a[i] + (b[i] - a[i]) * fx;
        let bot = c[i] + (d[i] - c[i]) * fx;
        top + (bot - top) * fy
    })
}

fn draw_triangle(
    buf: &mut [[f32; 4]],
    w: usize,
    clip: [i64; 4],
    ppp: f32,
    v: [&epaint::Vertex; 3],
    tex: Option<&Texture>,
) {
    let p: [(f32, f32); 3] = std::array::from_fn(|i| (v[i].pos.x * ppp, v[i].pos.y * ppp));
    let area = (p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[2].0 - p[0].0) * (p[1].1 - p[0].1);
    if area.abs() < 1e-6 {
        return;
    }
    let min_x = (p.iter().map(|q| q.0).fold(f32::MAX, f32::min).floor() as i64).max(clip[0]);
    let max_x = (p.iter().map(|q| q.0).fold(f32::MIN, f32::max).ceil() as i64).min(clip[2]);
    let min_y = (p.iter().map(|q| q.1).fold(f32::MAX, f32::min).floor() as i64).max(clip[1]);
    let max_y = (p.iter().map(|q| q.1).fold(f32::MIN, f32::max).ceil() as i64).min(clip[3]);
    let col: [[f32; 4]; 3] = std::array::from_fn(|i| rgba_f(v[i].color));
    for y in min_y..max_y {
        for x in min_x..max_x {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let w0 = ((p[1].0 - px) * (p[2].1 - py) - (p[2].0 - px) * (p[1].1 - py)) / area;
            let w1 = ((p[2].0 - px) * (p[0].1 - py) - (p[0].0 - px) * (p[2].1 - py)) / area;
            let w2 = 1.0 - w0 - w1;
            const EPS: f32 = -1e-4;
            if w0 < EPS || w1 < EPS || w2 < EPS {
                continue;
            }
            let mut c: [f32; 4] =
                std::array::from_fn(|i| col[0][i] * w0 + col[1][i] * w1 + col[2][i] * w2);
            if let Some(t) = tex {
                let u = v[0].uv.x * w0 + v[1].uv.x * w1 + v[2].uv.x * w2;
                let vv = v[0].uv.y * w0 + v[1].uv.y * w1 + v[2].uv.y * w2;
                let s = sample(t, u, vv);
                for i in 0..4 {
                    c[i] *= s[i];
                }
            }
            // Premultiplied "over".
            let d = &mut buf[y as usize * w + x as usize];
            let inv = 1.0 - c[3];
            for i in 0..4 {
                d[i] = c[i] + d[i] * inv;
            }
        }
    }
}
