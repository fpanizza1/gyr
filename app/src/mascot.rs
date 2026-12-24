//! Minimal geometric motion glyphs for Gyr ("Geometric Precision" set), rendered with exact
//! analytical signed-distance anti-aliasing directly into `rune::Pixels` handles. A single
//! lightweight ticker updates each active handle in place without triggering UI tree rebuilds,
//! and Rune wakes only windows currently showing a glyph.

use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(not(test))]
use std::time::{Duration, Instant};

use rune::{El, ImageFilter, Pixels, el};

use crate::hermes::{Chat, Item};

pub const SIZE: u32 = 96;
const W: usize = SIZE as usize;
const H: usize = SIZE as usize;
const FRAMES: usize = 48;
#[cfg(not(test))]
const FRAME_MS: u64 = 45;

/// Minimal motion states in chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pose {
    /// Four rounded nodes morphing smoothly between a tight diamond and an expanded square.
    Thinking,
    /// 2×2 sliding-tile matrix with three rounded squares cycling clockwise into the open slot.
    Working,
    /// Twin curved brackets breathing calmly around a pulsing center orb.
    Waiting,
    /// Minimal focus aperture tracing a figure-8 over a reactive 3×2 dot matrix.
    Searching,
    /// Upward-scrolling stream of rounded text bars with a gliding focal accent dot.
    Reading,
}

impl Pose {
    const ALL: [Pose; 5] = [
        Pose::Thinking,
        Pose::Working,
        Pose::Waiting,
        Pose::Searching,
        Pose::Reading,
    ];

    fn idx(self) -> usize {
        match self {
            Pose::Thinking => 0,
            Pose::Working => 1,
            Pose::Waiting => 2,
            Pose::Searching => 3,
            Pose::Reading => 4,
        }
    }
}

/// Accent colorways matching `ACCENTS` in `lib.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Accent {
    Mint,
    Amber,
    Ice,
    Crimson,
    Titanium,
}

impl Accent {
    #[cfg(test)]
    const ALL: [Accent; 5] = [
        Accent::Mint,
        Accent::Amber,
        Accent::Ice,
        Accent::Crimson,
        Accent::Titanium,
    ];

    fn from_name(name: &str) -> Accent {
        match name.trim().to_ascii_lowercase().as_str() {
            "amber" => Accent::Amber,
            "ice" => Accent::Ice,
            "crimson" => Accent::Crimson,
            "titanium" => Accent::Titanium,
            _ => Accent::Mint,
        }
    }
}

#[derive(Clone, Copy)]
struct Palette {
    base: [f32; 3],
    bright: [f32; 3],
}

const fn rgb(r: u8, g: u8, b: u8) -> [f32; 3] {
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]
}

fn palette(accent: Accent, dark: bool) -> Palette {
    match (accent, dark) {
        (Accent::Mint, true) => Palette {
            base: rgb(86, 222, 179),
            bright: rgb(226, 255, 245),
        },
        (Accent::Mint, false) => Palette {
            base: rgb(0, 119, 93),
            bright: rgb(28, 176, 138),
        },
        (Accent::Amber, true) => Palette {
            base: rgb(244, 178, 83),
            bright: rgb(255, 240, 204),
        },
        (Accent::Amber, false) => Palette {
            base: rgb(168, 81, 11),
            bright: rgb(222, 128, 30),
        },
        (Accent::Ice, true) => Palette {
            base: rgb(131, 188, 255),
            bright: rgb(232, 243, 255),
        },
        (Accent::Ice, false) => Palette {
            base: rgb(34, 94, 202),
            bright: rgb(78, 138, 238),
        },
        (Accent::Crimson, true) => Palette {
            base: rgb(251, 130, 153),
            bright: rgb(255, 228, 234),
        },
        (Accent::Crimson, false) => Palette {
            base: rgb(179, 41, 81),
            bright: rgb(224, 78, 118),
        },
        (Accent::Titanium, true) => Palette {
            base: rgb(203, 213, 225),
            bright: rgb(255, 255, 255),
        },
        (Accent::Titanium, false) => Palette {
            base: rgb(82, 97, 118),
            bright: rgb(128, 146, 170),
        },
    }
}

/// Returns a smooth, minimal animated glyph element for `pose`, theme `dark`, and `accent`.
pub fn sprite(pose: Pose, dark: bool, accent: &str, size: f32) -> El {
    let p = Bank::get().pixels(pose, dark, Accent::from_name(accent));
    el().size(size, size).pixels(&p).image_filter(ImageFilter::Linear)
}

/// Maps a backend tool name to `(pose, active_verb, past_verb)`.
pub fn classify_tool(name: &str) -> (Pose, &'static str, &'static str) {
    let n = name.to_ascii_lowercase();
    if n.contains("search")
        || n.contains("browser")
        || n.contains("web_")
        || n.contains("web")
        || n.contains("grep")
        || n.contains("glob")
        || n.contains("find")
        || n.contains("fetch")
        || n.contains("crawl")
        || n.contains("lookup")
        || n.contains("arxiv")
    {
        (Pose::Searching, "Searching…", "Searched")
    } else if n.contains("read")
        || n.contains("view")
        || n.contains("vision")
        || n.contains("inspect")
        || n.contains("list_dir")
        || n.contains("pdf")
        || n.contains("cat")
    {
        (Pose::Reading, "Reading…", "Read")
    } else if n.contains("memory")
        || n.contains("todo")
        || n.contains("plan")
        || n.contains("think")
        || n.contains("reason")
        || n.contains("clarify")
        || n.contains("recall")
    {
        (Pose::Thinking, "Thinking…", "Thought")
    } else {
        (Pose::Working, "Working…", "Worked")
    }
}

/// Friendly label and pose for a run of one or more tool calls (active or finished).
pub fn tool_run_summary(tools: &[&Item]) -> (Pose, String) {
    let active = tools.iter().rev().find_map(|t| match t {
        Item::Tool { name, done: false, .. } => Some(name.as_str()),
        _ => None,
    });
    if let Some(name) = active {
        let (pose, verb, _) = classify_tool(name);
        return (pose, verb.to_owned());
    }
    let last_name = tools
        .iter()
        .rev()
        .find_map(|t| match t {
            Item::Tool { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .unwrap_or("");
    let (pose, _, past) = classify_tool(last_name);
    let label = if tools.len() == 1 {
        past.to_owned()
    } else {
        format!("{past} · {} steps", tools.len())
    };
    (pose, label)
}

/// Resolves the friendly pose, short display word, and optional technical status detail
/// for a running chat turn.
pub fn active_status(chat: &Chat) -> (Pose, String, Option<String>) {
    let act = chat.activity.as_deref().map(str::trim).filter(|s| !s.is_empty());

    if chat.needs_attention() || act.is_some_and(|a| a.starts_with("Waiting")) {
        let waiting_label = act.filter(|a| a.starts_with("Waiting"));
        let label = waiting_label.unwrap_or("Waiting…").to_owned();
        let tech = act
            .filter(|a| {
                !a.starts_with("Waiting")
                    && !matches!(*a, "Thinking…" | "Working…" | "Sending…" | "Uploading…")
            })
            .map(str::to_owned);
        return (Pose::Waiting, label, tech);
    }

    if let Some(name) = active_tool_name(chat) {
        let (pose, verb, _) = classify_tool(name);
        let tech = act
            .filter(|a| !matches!(*a, "Thinking…" | "Working…" | "Sending…" | "Uploading…"))
            .map(str::to_owned);
        return (pose, verb.to_owned(), tech);
    }

    match act {
        None | Some("Thinking…") => (Pose::Thinking, "Thinking…".into(), None),
        Some("Working…") => (Pose::Working, "Working…".into(), None),
        Some("Sending…") => (Pose::Working, "Sending…".into(), None),
        Some("Uploading…") => (Pose::Working, "Uploading…".into(), None),
        Some(other) => {
            let low = other.to_ascii_lowercase();
            let (pose, label) = if low.contains("wait") {
                (Pose::Waiting, "Waiting…")
            } else if low.contains("search") || low.contains("brows") || low.contains("fetch") {
                (Pose::Searching, "Searching…")
            } else if low.contains("read") || low.contains("inspect") {
                (Pose::Reading, "Reading…")
            } else if low.contains("think") || low.contains("summar") || low.contains("plan") {
                (Pose::Thinking, "Thinking…")
            } else {
                (Pose::Working, "Working…")
            };
            (pose, label.into(), Some(other.to_owned()))
        }
    }
}

fn active_tool_name(chat: &Chat) -> Option<&str> {
    let start = chat
        .items
        .iter()
        .rposition(|i| i.is_turn())
        .map_or(0, |u| u + 1);
    chat.items[start..].iter().rev().find_map(|i| match i {
        Item::Tool { name, done: false, .. } => Some(name.as_str()),
        _ => None,
    })
}

// ── Lazy Frame Bank + Background Ticker ─────────────────────────────────────

type Slot = (Pixels, Vec<Arc<[u8]>>);

struct Bank {
    cache: Mutex<HashMap<(Accent, bool), [Pixels; 5]>>,
    slots: Arc<Mutex<Vec<Slot>>>,
    current_idx: Arc<AtomicUsize>,
}

static BANK: OnceLock<Bank> = OnceLock::new();

impl Bank {
    fn get() -> &'static Bank {
        BANK.get_or_init(|| {
            let slots: Arc<Mutex<Vec<Slot>>> = Arc::new(Mutex::new(Vec::new()));
            let current_idx = Arc::new(AtomicUsize::new(0));

            #[cfg(not(test))]
            {
                let slots_bg = Arc::clone(&slots);
                let idx_bg = Arc::clone(&current_idx);
                std::thread::Builder::new()
                    .name("gyr-motion".into())
                    .spawn(move || {
                        let start = Instant::now();
                        let mut last_idx = 0usize;
                        loop {
                            std::thread::sleep(Duration::from_millis(FRAME_MS));
                            let idx =
                                ((start.elapsed().as_millis() as u64 / FRAME_MS) as usize) % FRAMES;
                            if idx != last_idx {
                                last_idx = idx;
                                idx_bg.store(idx, Ordering::Relaxed);
                                if let Ok(list) = slots_bg.lock() {
                                    for (pixels, frames) in list.iter() {
                                        pixels.set_shared(SIZE, SIZE, frames[idx].clone());
                                    }
                                }
                            }
                        }
                    })
                    .ok();
            }

            Bank {
                cache: Mutex::new(HashMap::new()),
                slots,
                current_idx,
            }
        })
    }

    fn pixels(&self, pose: Pose, dark: bool, accent: Accent) -> Pixels {
        let key = (accent, dark);
        if let Ok(cache) = self.cache.lock()
            && let Some(set) = cache.get(&key)
        {
            return set[pose.idx()].clone();
        }

        let rendered: Vec<Vec<Arc<[u8]>>> = Pose::ALL
            .iter()
            .map(|&p| render_pose_frames(p, accent, dark))
            .collect();
        let idx = self.current_idx.load(Ordering::Relaxed) % FRAMES;

        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(set) = cache.get(&key) {
            return set[pose.idx()].clone();
        }

        let handles: [Pixels; 5] = std::array::from_fn(|i| {
            let px = Pixels::new();
            px.set_shared(SIZE, SIZE, rendered[i][idx].clone());
            px
        });

        if let Ok(mut slots) = self.slots.lock() {
            for (i, frames) in rendered.into_iter().enumerate() {
                slots.push((handles[i].clone(), frames));
            }
        }

        let out = handles[pose.idx()].clone();
        cache.insert(key, handles);
        out
    }
}

// ── Analytical SDF Rasterizer (0..100 Coordinate Space) ─────────────────────

struct Canvas {
    /// Premultiplied RGBA floats (`[r*a, g*a, b*a, a]`).
    buf: Vec<[f32; 4]>,
}

impl Canvas {
    fn new() -> Self {
        Self {
            buf: vec![[0.0; 4]; W * H],
        }
    }

    #[inline]
    fn blend_pixel(&mut self, idx: usize, rgb: [f32; 3], a: f32) {
        let a = clamp01(a);
        if a <= 0.001 {
            return;
        }
        let inv = 1.0 - a;
        let dst = self.buf[idx];
        self.buf[idx] = [
            rgb[0] * a + dst[0] * inv,
            rgb[1] * a + dst[1] * inv,
            rgb[2] * a + dst[2] * inv,
            a + dst[3] * inv,
        ];
    }

    #[inline]
    fn raster_bounds(min_x: f32, max_x: f32, min_y: f32, max_y: f32) -> Option<(usize, usize, usize, usize)> {
        let x0 = (min_x * (W as f32) / 100.0).floor().max(0.0) as usize;
        let x1 = (max_x * (W as f32) / 100.0).ceil().min((W - 1) as f32) as usize;
        let y0 = (min_y * (H as f32) / 100.0).floor().max(0.0) as usize;
        let y1 = (max_y * (H as f32) / 100.0).ceil().min((H - 1) as f32) as usize;
        (x0 <= x1 && y0 <= y1).then_some((x0, x1, y0, y1))
    }

    fn dot(&mut self, cx: f32, cy: f32, r: f32, rgb: [f32; 3], alpha: f32) {
        if r <= 0.01 || alpha <= 0.001 {
            return;
        }
        let pad = r + 2.0;
        let Some((x0, x1, y0, y1)) = Self::raster_bounds(cx - pad, cx + pad, cy - pad, cy + pad) else {
            return;
        };
        let px_u = 100.0 / (SIZE as f32);
        let half_px = 0.5 * px_u;
        let alpha = clamp01(alpha);
        for py in y0..=y1 {
            let y = (py as f32 + 0.5) * 100.0 / (H as f32);
            let row = py * W;
            for px in x0..=x1 {
                let x = (px as f32 + 0.5) * 100.0 / (W as f32);
                let d = (x - cx).hypot(y - cy) - r;
                let cov = clamp01((half_px - d) / px_u);
                if cov > 0.001 {
                    self.blend_pixel(row + px, rgb, cov * alpha);
                }
            }
        }
    }

    fn ring(&mut self, cx: f32, cy: f32, r: f32, width: f32, rgb: [f32; 3], alpha: f32) {
        if r <= 0.01 || width <= 0.0 || alpha <= 0.001 {
            return;
        }
        let hw = width * 0.5;
        let pad = r + hw + 2.0;
        let Some((x0, x1, y0, y1)) = Self::raster_bounds(cx - pad, cx + pad, cy - pad, cy + pad) else {
            return;
        };
        let px_u = 100.0 / (SIZE as f32);
        let half_px = 0.5 * px_u;
        let alpha = clamp01(alpha);
        for py in y0..=y1 {
            let y = (py as f32 + 0.5) * 100.0 / (H as f32);
            let row = py * W;
            for px in x0..=x1 {
                let x = (px as f32 + 0.5) * 100.0 / (W as f32);
                let d = ((x - cx).hypot(y - cy) - r).abs() - hw;
                let cov = clamp01((half_px - d) / px_u);
                if cov > 0.001 {
                    self.blend_pixel(row + px, rgb, cov * alpha);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn arc(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        start_ang: f32,
        end_ang: f32,
        width: f32,
        rgb: [f32; 3],
        alpha: f32,
    ) {
        if r <= 0.01 || width <= 0.0 || alpha <= 0.001 {
            return;
        }
        let mid_ang = 0.5 * (start_ang + end_ang);
        let half_span = 0.5 * (end_ang - start_ang).abs();
        let hw = width * 0.5;
        let pad = r + hw + 2.0;
        let Some((x0, x1, y0, y1)) = Self::raster_bounds(cx - pad, cx + pad, cy - pad, cy + pad) else {
            return;
        };
        let (p0x, p0y) = (r * (mid_ang - half_span).cos(), r * (mid_ang - half_span).sin());
        let (p1x, p1y) = (r * (mid_ang + half_span).cos(), r * (mid_ang + half_span).sin());
        let px_u = 100.0 / (SIZE as f32);
        let half_px = 0.5 * px_u;
        let alpha = clamp01(alpha);
        for py in y0..=y1 {
            let y = (py as f32 + 0.5) * 100.0 / (H as f32);
            let dy = y - cy;
            let row = py * W;
            for px in x0..=x1 {
                let x = (px as f32 + 0.5) * 100.0 / (W as f32);
                let dx = x - cx;
                let mut delta = (dy.atan2(dx) - mid_ang).rem_euclid(TAU);
                if delta > PI {
                    delta -= TAU;
                }
                let dist = if delta.abs() <= half_span {
                    (dx.hypot(dy) - r).abs()
                } else {
                    (dx - p0x).hypot(dy - p0y).min((dx - p1x).hypot(dy - p1y))
                } - hw;
                let cov = clamp01((half_px - dist) / px_u);
                if cov > 0.001 {
                    self.blend_pixel(row + px, rgb, cov * alpha);
                }
            }
        }
    }

    fn capsule(&mut self, ax: f32, ay: f32, bx: f32, by: f32, width: f32, rgb: [f32; 3], alpha: f32) {
        if width <= 0.0 || alpha <= 0.001 {
            return;
        }
        let hw = width * 0.5;
        let pad = hw + 2.0;
        let Some((x0, x1, y0, y1)) = Self::raster_bounds(
            ax.min(bx) - pad,
            ax.max(bx) + pad,
            ay.min(by) - pad,
            ay.max(by) + pad,
        ) else {
            return;
        };
        let px_u = 100.0 / (SIZE as f32);
        let half_px = 0.5 * px_u;
        let alpha = clamp01(alpha);
        for py in y0..=y1 {
            let y = (py as f32 + 0.5) * 100.0 / (H as f32);
            let row = py * W;
            for px in x0..=x1 {
                let x = (px as f32 + 0.5) * 100.0 / (W as f32);
                let d = sd_segment(x, y, ax, ay, bx, by, hw);
                let cov = clamp01((half_px - d) / px_u);
                if cov > 0.001 {
                    self.blend_pixel(row + px, rgb, cov * alpha);
                }
            }
        }
    }

    fn stroke_polyline(&mut self, pts: &[[f32; 2]], width: f32, closed: bool, rgb: [f32; 3], alpha: f32) {
        if pts.len() < 2 || width <= 0.0 || alpha <= 0.001 {
            return;
        }
        let hw = width * 0.5;
        let pad = hw + 2.0;
        let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
        for p in pts {
            min_x = min_x.min(p[0]);
            max_x = max_x.max(p[0]);
            min_y = min_y.min(p[1]);
            max_y = max_y.max(p[1]);
        }
        let Some((x0, x1, y0, y1)) = Self::raster_bounds(min_x - pad, max_x + pad, min_y - pad, max_y + pad) else {
            return;
        };
        let segs = if closed { pts.len() } else { pts.len() - 1 };
        let px_u = 100.0 / (SIZE as f32);
        let half_px = 0.5 * px_u;
        let alpha = clamp01(alpha);
        for py in y0..=y1 {
            let y = (py as f32 + 0.5) * 100.0 / (H as f32);
            let row = py * W;
            for px in x0..=x1 {
                let x = (px as f32 + 0.5) * 100.0 / (W as f32);
                let mut best = f32::INFINITY;
                for i in 0..segs {
                    let a = pts[i];
                    let b = pts[(i + 1) % pts.len()];
                    best = best.min(sd_segment(x, y, a[0], a[1], b[0], b[1], hw));
                }
                let cov = clamp01((half_px - best) / px_u);
                if cov > 0.001 {
                    self.blend_pixel(row + px, rgb, cov * alpha);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, rgb: [f32; 3], alpha: f32) {
        if w <= 0.0 || h <= 0.0 || alpha <= 0.001 {
            return;
        }
        let pad = 2.0;
        let Some((x0, x1, y0, y1)) = Self::raster_bounds(x - pad, x + w + pad, y - pad, y + h + pad) else {
            return;
        };
        let (cx, cy, hw, hh) = (x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5);
        let px_u = 100.0 / (SIZE as f32);
        let half_px = 0.5 * px_u;
        let alpha = clamp01(alpha);
        for py in y0..=y1 {
            let sy = (py as f32 + 0.5) * 100.0 / (H as f32);
            let row = py * W;
            for px in x0..=x1 {
                let sx = (px as f32 + 0.5) * 100.0 / (W as f32);
                let d = sd_round_rect(sx, sy, cx, cy, hw, hh, r);
                let cov = clamp01((half_px - d) / px_u);
                if cov > 0.001 {
                    self.blend_pixel(row + px, rgb, cov * alpha);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_round_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        stroke_w: f32,
        rgb: [f32; 3],
        alpha: f32,
    ) {
        if w <= 0.0 || h <= 0.0 || stroke_w <= 0.0 || alpha <= 0.001 {
            return;
        }
        let sw_half = stroke_w * 0.5;
        let pad = sw_half + 2.0;
        let Some((x0, x1, y0, y1)) = Self::raster_bounds(x - pad, x + w + pad, y - pad, y + h + pad) else {
            return;
        };
        let (cx, cy, hw, hh) = (x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5);
        let px_u = 100.0 / (SIZE as f32);
        let half_px = 0.5 * px_u;
        let alpha = clamp01(alpha);
        for py in y0..=y1 {
            let sy = (py as f32 + 0.5) * 100.0 / (H as f32);
            let row = py * W;
            for px in x0..=x1 {
                let sx = (px as f32 + 0.5) * 100.0 / (W as f32);
                let d = sd_round_rect(sx, sy, cx, cy, hw, hh, r).abs() - sw_half;
                let cov = clamp01((half_px - d) / px_u);
                if cov > 0.001 {
                    self.blend_pixel(row + px, rgb, cov * alpha);
                }
            }
        }
    }

    fn into_rgba(self) -> Arc<[u8]> {
        let mut out = vec![0u8; W * H * 4];
        for (i, px) in self.buf.into_iter().enumerate() {
            let a = px[3];
            if a > 0.001 {
                let k = i * 4;
                out[k] = (clamp01(px[0] / a) * 255.0).round() as u8;
                out[k + 1] = (clamp01(px[1] / a) * 255.0).round() as u8;
                out[k + 2] = (clamp01(px[2] / a) * 255.0).round() as u8;
                out[k + 3] = (clamp01(a) * 255.0).round() as u8;
            }
        }
        Arc::from(out)
    }
}

#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = (bax * bax + bay * bay).max(1e-8);
    let h = ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0);
    (pax - bax * h).hypot(pay - bay * h) - r
}

#[inline]
fn sd_round_rect(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let r = r.clamp(0.0, hw.min(hh));
    let qx = (px - cx).abs() - (hw - r);
    let qy = (py - cy).abs() - (hh - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

fn render_pose_frames(pose: Pose, accent: Accent, dark: bool) -> Vec<Arc<[u8]>> {
    let pal = palette(accent, dark);
    (0..FRAMES)
        .map(|f| {
            let phase = (f as f32) / (FRAMES as f32);
            let mut canvas = Canvas::new();
            draw_pose(&mut canvas, pose, phase, pal);
            canvas.into_rgba()
        })
        .collect()
}

// ── Math & Easing Helpers ───────────────────────────────────────────────────

#[inline]
fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn lerp_rgb(c1: [f32; 3], c2: [f32; 3], t: f32) -> [f32; 3] {
    let t = clamp01(t);
    [
        lerp(c1[0], c2[0], t),
        lerp(c1[1], c2[1], t),
        lerp(c1[2], c2[2], t),
    ]
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let denom = edge1 - edge0;
    let t = clamp01((x - edge0) / if denom.abs() > 1e-6 { denom } else { 1e-6 });
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn ease_in_out_cubic(t: f32) -> f32 {
    let t = clamp01(t);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

#[inline]
fn ease_in_out_quint(t: f32) -> f32 {
    let t = clamp01(t);
    if t < 0.5 {
        16.0 * t.powi(5)
    } else {
        1.0 - (-2.0 * t + 2.0).powi(5) / 2.0
    }
}

// ── 5 Set B ("Geometric Precision") Pose Renderers ──────────────────────────

fn draw_pose(c: &mut Canvas, pose: Pose, phase: f32, pal: Palette) {
    let p = phase.rem_euclid(1.0);
    match pose {
        Pose::Thinking => draw_thinking(c, p, pal),
        Pose::Working => draw_working(c, p, pal),
        Pose::Waiting => draw_waiting(c, p, pal),
        Pose::Searching => draw_searching(c, p, pal),
        Pose::Reading => draw_reading(c, p, pal),
    }
}

/// Morphing 4-node constellation: tight diamond → 90° orbit & expand into square → return.
fn draw_thinking(c: &mut Canvas, phase: f32, pal: Palette) {
    let beat = (phase * 2.0).rem_euclid(1.0);
    let m = if beat < 0.5 {
        ease_in_out_quint(beat * 2.0)
    } else {
        1.0 - ease_in_out_quint((beat - 0.5) * 2.0)
    };

    let rad = lerp(14.5, 25.0, m);
    let base_ang = m * (PI * 0.5) + m * (PI * 0.25);
    let node_r = lerp(5.4, 4.4, m);

    let pts: [[f32; 2]; 4] = std::array::from_fn(|i| {
        let a = base_ang + (i as f32) * (PI * 0.5);
        [50.0 + a.cos() * rad, 50.0 + a.sin() * rad]
    });

    if m > 0.05 {
        c.stroke_polyline(&pts, 1.6, true, pal.base, m * 0.34);
        if m > 0.35 {
            let ca = (m - 0.35) / 0.65 * 0.16;
            c.capsule(pts[0][0], pts[0][1], pts[2][0], pts[2][1], 1.1, pal.base, ca);
            c.capsule(pts[1][0], pts[1][1], pts[3][0], pts[3][1], 1.1, pal.base, ca);
        }
    }

    c.dot(50.0, 50.0, lerp(2.6, 1.8, m), pal.base, lerp(0.55, 0.28, m));

    for (i, p) in pts.into_iter().enumerate() {
        let (col, alpha) = if i % 2 == 0 {
            (pal.bright, 0.96)
        } else {
            (pal.base, 0.88)
        };
        c.dot(p[0], p[1], node_r, col, alpha);
    }
}

/// 2×2 tactile sliding-tile matrix: three rounded squares slide clockwise into the open slot.
fn draw_working(c: &mut Canvas, phase: f32, pal: Palette) {
    let size = 19.0f32;
    let gap = 5.5f32;
    let step = size + gap;
    let ox = 50.0 - (size * 2.0 + gap) * 0.5;
    let oy = 50.0 - (size * 2.0 + gap) * 0.5;
    let rad = 4.8f32;
    let slots = [
        [ox, oy],
        [ox + step, oy],
        [ox + step, oy + step],
        [ox, oy + step],
    ];

    let total_steps = phase * 4.0;
    let step_idx = (total_steps.floor() as usize) % 4;
    let local_t = total_steps - total_steps.floor();
    let e = ease_in_out_cubic(smoothstep(0.08, 0.84, local_t));

    for s in slots {
        c.stroke_round_rect(s[0] + 1.0, s[1] + 1.0, size - 2.0, size - 2.0, rad - 0.6, 1.4, pal.base, 0.22);
    }

    let mut tile_slots = [0usize, 1, 2];
    let mut empty = 3usize;
    let mut moving_tile = 0usize;
    let mut move_from = 0usize;
    let mut move_to = 0usize;
    for k in 0..=step_idx {
        let src = (empty + 3) % 4;
        let ti = tile_slots.iter().position(|&s| s == src).unwrap_or(0);
        if k < step_idx {
            tile_slots[ti] = empty;
            empty = src;
        } else {
            moving_tile = ti;
            move_from = src;
            move_to = empty;
        }
    }

    for (ti, &slot) in tile_slots.iter().enumerate() {
        // Uniform stationary opacity makes the 4-step clockwise loop mathematically seamless.
        let (x, y, sc, col, alpha) = if ti == moving_tile {
            let pop = (e * PI).sin();
            (
                lerp(slots[move_from][0], slots[move_to][0], e),
                lerp(slots[move_from][1], slots[move_to][1], e),
                1.0 + pop * 0.09,
                lerp_rgb(pal.base, pal.bright, pop * 0.55),
                lerp(0.78, 0.98, pop),
            )
        } else {
            (slots[slot][0], slots[slot][1], 1.0, pal.base, 0.78)
        };
        let w = size * sc;
        let dx = x - (w - size) * 0.5;
        let dy = y - (w - size) * 0.5;
        c.fill_round_rect(dx, dy, w, w, rad, col, alpha);
    }
}

/// Twin curved vertical brackets inhaling/exhaling smoothly around a pulsing center orb.
fn draw_waiting(c: &mut Canvas, phase: f32, pal: Palette) {
    let t = phase * TAU;
    let breathe = 0.5 - 0.5 * t.cos();
    let dx = 21.0 + breathe * 5.8;
    let arc_r = 23.0 + breathe * 2.5;
    let half_span = 0.72 + breathe * 0.08;
    let stroke_w = lerp(3.4, 4.2, breathe);
    let alpha = lerp(0.58, 0.94, breathe);

    // Left bracket "(" and right bracket ")"
    c.arc(50.0 - dx + arc_r, 50.0, arc_r, PI - half_span, PI + half_span, stroke_w, pal.base, alpha);
    c.arc(50.0 + dx - arc_r, 50.0, arc_r, -half_span, half_span, stroke_w, pal.base, alpha);

    let orb_r = 7.4 + breathe * 2.6;
    c.dot(50.0, 50.0, orb_r, pal.bright, lerp(0.74, 0.98, breathe));
}

/// Clean optical focus aperture gliding along a figure-8 path over a reactive 3×2 dot matrix.
fn draw_searching(c: &mut Canvas, phase: f32, pal: Palette) {
    let t = phase * TAU;
    let ax = 50.0 + t.sin() * 23.0;
    let ay = 50.0 + (t * 2.0).sin() * 12.5;

    for y in [37.0f32, 63.0] {
        for x in [29.0f32, 50.0, 71.0] {
            let dist = (x - ax).hypot(y - ay);
            let focus = clamp01(1.0 - dist / 22.0);
            let dot_r = lerp(2.2, 4.4, focus * focus);
            let col = lerp_rgb(pal.base, pal.bright, focus * 0.85);
            c.dot(x, y, dot_r, col, lerp(0.26, 0.98, focus));
        }
    }

    let guide: [[f32; 2]; 48] = std::array::from_fn(|i| {
        let a = (i as f32 / 48.0) * TAU;
        [50.0 + a.sin() * 23.0, 50.0 + (a * 2.0).sin() * 12.5]
    });
    c.stroke_polyline(&guide, 1.3, true, pal.base, 0.14);

    c.ring(ax, ay, 12.2, 2.4, pal.bright, 0.94);
    c.dot(ax, ay, 2.0, pal.bright, 0.9);
}

/// Upward-scrolling stream of rounded text bars fading cleanly at top/bottom with a focal dot.
fn draw_reading(c: &mut Canvas, phase: f32, pal: Palette) {
    let widths = [52.0f32, 38.0, 56.0, 44.0, 48.0];
    let pitch = 14.5f32;
    let count = widths.len();
    let span = (count as f32) * pitch;
    let scroll = phase * span;
    let x0 = 22.0f32;

    c.capsule(16.0, 28.0, 16.0, 72.0, 1.4, pal.base, 0.18);

    let line_phase = (phase * (count as f32)).rem_euclid(1.0);
    let dot_t = ease_in_out_cubic(line_phase);

    for (i, &w) in widths.iter().enumerate() {
        let mut y = 50.0 + ((i as f32) * pitch - scroll).rem_euclid(span);
        if y > 50.0 + span * 0.5 {
            y -= span;
        }
        let dist = (y - 50.0).abs();
        if dist > 30.0 {
            continue;
        }

        let vis = clamp01(1.0 - (dist - 10.0) / 18.0);
        let focus = clamp01(1.0 - dist / 13.5);
        let h = lerp(4.2, 5.8, focus);

        c.capsule(x0, y, x0 + w, y, h, pal.base, vis * lerp(0.30, 0.50, focus));
        if focus > 0.12 {
            let seg_end = dot_t.max(0.08);
            c.capsule(x0, y, x0 + w * seg_end, y, h, pal.bright, vis * focus * 0.92);
            c.dot(x0 + w * seg_end, y, 2.8 * focus + 0.6, pal.bright, vis * focus);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pose_renders_non_empty_antialiased_frames() {
        for pose in Pose::ALL {
            for dark in [false, true] {
                let frames = render_pose_frames(pose, Accent::Mint, dark);
                assert_eq!(frames.len(), FRAMES);
                for (f, frame) in frames.iter().enumerate() {
                    assert_eq!(frame.len(), W * H * 4);
                    let max_a = frame.iter().skip(3).step_by(4).copied().max().unwrap_or(0);
                    assert!(max_a > 180, "{pose:?} dark={dark} frame={f} had max_alpha={max_a}");
                }
            }
        }
        let samples: Vec<Arc<[u8]>> = Accent::ALL
            .into_iter()
            .map(|accent| {
                let mut c = Canvas::new();
                draw_pose(&mut c, Pose::Searching, 0.0, palette(accent, true));
                c.into_rgba()
            })
            .collect();
        for i in 0..samples.len() {
            for j in (i + 1)..samples.len() {
                assert_ne!(&*samples[i], &*samples[j], "accent frames must differ");
            }
        }
    }

    #[test]
    fn tool_classification_maps_technical_names_to_friendly_words() {
        assert_eq!(classify_tool("web_search"), (Pose::Searching, "Searching…", "Searched"));
        assert_eq!(classify_tool("browser"), (Pose::Searching, "Searching…", "Searched"));
        assert_eq!(classify_tool("read"), (Pose::Reading, "Reading…", "Read"));
        assert_eq!(classify_tool("memory_recall"), (Pose::Thinking, "Thinking…", "Thought"));
        assert_eq!(classify_tool("bash"), (Pose::Working, "Working…", "Worked"));
        assert_eq!(classify_tool("write"), (Pose::Working, "Working…", "Worked"));
    }

    #[test]
    fn active_status_hides_technical_status_in_detail() {
        let mut chat = Chat::default();
        chat.running = true;
        chat.activity = Some("Summarizing long context before next turn".into());
        let (pose, label, detail) = active_status(&chat);
        assert_eq!(pose, Pose::Thinking);
        assert_eq!(label, "Thinking…");
        assert!(detail.is_some());
    }
}
