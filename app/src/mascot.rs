//! Faceted Gyrfalcon mascot animations for Gyr, rendered with smooth signed-distance anti-aliasing
//! directly into `rune::Pixels` handles. A single lightweight ticker updates each active handle in
//! place without triggering UI tree rebuilds, and Rune wakes only windows currently showing a sprite.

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
/// Expanded details card rim in normalized 0..100 sprite coordinates: 38px open header / 48px sprite.
const PERCH_Y: f32 = (38.0 / 48.0) * 100.0;

/// Gyrfalcon animation states in chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pose {
    /// Front-3/4 bust cocking its head with floating faceted thought-motes.
    Thinking,
    /// Symmetrical head-up ascending flight with twin-blade wingbeats and downwash sparks.
    Working,
    /// Poised front-facing perch with an expanding octagonal beacon halo.
    Waiting,
    /// Spread twin-blade hover (homage to the app icon) scanning over radar chevron arcs.
    Searching,
    /// Perched falcon leaning over an angled 3-line slate with a gliding read cursor.
    Reading,
    /// Upright 3/4 falcon perched on top of an expanded details card rim (`y = 38/48`).
    Sitting,
}

impl Pose {
    const ALL: [Pose; 6] = [
        Pose::Thinking,
        Pose::Working,
        Pose::Waiting,
        Pose::Searching,
        Pose::Reading,
        Pose::Sitting,
    ];

    fn idx(self) -> usize {
        match self {
            Pose::Thinking => 0,
            Pose::Working => 1,
            Pose::Waiting => 2,
            Pose::Searching => 3,
            Pose::Reading => 4,
            Pose::Sitting => 5,
        }
    }
}

/// Faceted accent colorways matching `ACCENTS` in `lib.rs`.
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
    hi: [f32; 3],
    lt: [f32; 3],
    md: [f32; 3],
    dk: [f32; 3],
    cut: [f32; 3],
    glow: [f32; 3],
}

const fn rgb(r: u8, g: u8, b: u8) -> [f32; 3] {
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]
}

fn palette(accent: Accent, dark: bool) -> Palette {
    match (accent, dark) {
        (Accent::Mint, true) => Palette {
            hi: rgb(0xe8, 0xff, 0xf7),
            lt: rgb(0x88, 0xf2, 0xd1),
            md: rgb(0x3f, 0xd4, 0xa8),
            dk: rgb(0x12, 0x85, 0x68),
            cut: rgb(0x0d, 0x12, 0x12),
            glow: rgb(86, 222, 179),
        },
        (Accent::Mint, false) => Palette {
            hi: rgb(0x9c, 0xf0, 0xd4),
            lt: rgb(0x2a, 0xb5, 0x89),
            md: rgb(0x00, 0x77, 0x5d),
            dk: rgb(0x00, 0x48, 0x38),
            cut: rgb(0x0d, 0x1f, 0x1b),
            glow: rgb(0, 119, 93),
        },
        (Accent::Amber, true) => Palette {
            hi: rgb(0xff, 0xf2, 0xcc),
            lt: rgb(0xff, 0xd0, 0x74),
            md: rgb(0xf0, 0xa2, 0x36),
            dk: rgb(0xa8, 0x5a, 0x0e),
            cut: rgb(0x14, 0x11, 0x0e),
            glow: rgb(244, 178, 83),
        },
        (Accent::Amber, false) => Palette {
            hi: rgb(0xff, 0xd9, 0x8a),
            lt: rgb(0xd9, 0x82, 0x18),
            md: rgb(0xa8, 0x51, 0x0b),
            dk: rgb(0x69, 0x2f, 0x03),
            cut: rgb(0x22, 0x13, 0x08),
            glow: rgb(168, 81, 11),
        },
        (Accent::Ice, true) => Palette {
            hi: rgb(0xed, 0xf6, 0xff),
            lt: rgb(0xa8, 0xd3, 0xff),
            md: rgb(0x62, 0xa8, 0xfa),
            dk: rgb(0x24, 0x5e, 0xb8),
            cut: rgb(0x0d, 0x11, 0x18),
            glow: rgb(131, 188, 255),
        },
        (Accent::Ice, false) => Palette {
            hi: rgb(0xbd, 0xdb, 0xff),
            lt: rgb(0x4b, 0x88, 0xe8),
            md: rgb(0x22, 0x5e, 0xca),
            dk: rgb(0x14, 0x38, 0x80),
            cut: rgb(0x0d, 0x18, 0x2e),
            glow: rgb(34, 94, 202),
        },
        (Accent::Crimson, true) => Palette {
            hi: rgb(0xff, 0xe6, 0xec),
            lt: rgb(0xff, 0x9c, 0xb0),
            md: rgb(0xe8, 0x4c, 0x6f),
            dk: rgb(0x94, 0x1c, 0x3b),
            cut: rgb(0x16, 0x0d, 0x10),
            glow: rgb(251, 130, 153),
        },
        (Accent::Crimson, false) => Palette {
            hi: rgb(0xff, 0xb8, 0xc8),
            lt: rgb(0xd9, 0x4c, 0x70),
            md: rgb(0xb3, 0x29, 0x51),
            dk: rgb(0x6e, 0x13, 0x2d),
            cut: rgb(0x26, 0x0a, 0x13),
            glow: rgb(179, 41, 81),
        },
        (Accent::Titanium, true) => Palette {
            hi: rgb(0xff, 0xff, 0xff),
            lt: rgb(0xdd, 0xe5, 0xef),
            md: rgb(0x9f, 0xb0, 0xc4),
            dk: rgb(0x52, 0x62, 0x75),
            cut: rgb(0x10, 0x13, 0x16),
            glow: rgb(203, 213, 225),
        },
        (Accent::Titanium, false) => Palette {
            hi: rgb(0xcf, 0xd8, 0xe3),
            lt: rgb(0x7e, 0x90, 0xa6),
            md: rgb(0x52, 0x61, 0x76),
            dk: rgb(0x2b, 0x35, 0x45),
            cut: rgb(0x14, 0x1a, 0x22),
            glow: rgb(82, 97, 118),
        },
    }
}

/// Returns a smooth, animated faceted Gyrfalcon element for `pose`, theme `dark`, and `accent`.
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
    cache: Mutex<HashMap<(Accent, bool), [Pixels; 6]>>,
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

        let handles: [Pixels; 6] = std::array::from_fn(|i| {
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

// ── Anti-Aliased Faceted Polygon Rasterizer (0..100 Coordinate Space) ───────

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

    fn poly(&mut self, pts: &[[f32; 2]], color: [f32; 3], is_cut: bool, alpha: f32) {
        if pts.len() < 3 || alpha <= 0.001 {
            return;
        }
        let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
        for p in pts {
            min_x = min_x.min(p[0]);
            max_x = max_x.max(p[0]);
            min_y = min_y.min(p[1]);
            max_y = max_y.max(p[1]);
        }
        let x0 = ((min_x - 2.0) * (W as f32) / 100.0).floor().max(0.0) as usize;
        let x1 = ((max_x + 2.0) * (W as f32) / 100.0).ceil().min((W - 1) as f32) as usize;
        let y0 = ((min_y - 2.0) * (H as f32) / 100.0).floor().max(0.0) as usize;
        let y1 = ((max_y + 2.0) * (H as f32) / 100.0).ceil().min((H - 1) as f32) as usize;
        if x0 > x1 || y0 > y1 {
            return;
        }

        let px_u = 100.0 / (SIZE as f32);
        let half_px = 0.5 * px_u;
        let dilate = if is_cut { 0.0 } else { 0.175 };
        let alpha = clamp01(alpha);

        for py in y0..=y1 {
            let y = (py as f32 + 0.5) * 100.0 / (H as f32);
            let row = py * W;
            for px in x0..=x1 {
                let x = (px as f32 + 0.5) * 100.0 / (W as f32);
                let d = sd_polygon(x, y, pts) - dilate;
                let cov = clamp01((half_px - d) / px_u);
                if cov > 0.001 {
                    self.blend_pixel(row + px, color, cov * alpha);
                }
            }
        }
    }

    fn stroke_poly(
        &mut self,
        pts: &[[f32; 2]],
        color: [f32; 3],
        width: f32,
        closed: bool,
        alpha: f32,
    ) {
        if pts.len() < 2 || alpha <= 0.001 || width <= 0.0 {
            return;
        }
        let half_w = width * 0.5;
        let pad = half_w + 2.0;
        let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
        for p in pts {
            min_x = min_x.min(p[0]);
            max_x = max_x.max(p[0]);
            min_y = min_y.min(p[1]);
            max_y = max_y.max(p[1]);
        }
        let x0 = ((min_x - pad) * (W as f32) / 100.0).floor().max(0.0) as usize;
        let x1 = ((max_x + pad) * (W as f32) / 100.0).ceil().min((W - 1) as f32) as usize;
        let y0 = ((min_y - pad) * (H as f32) / 100.0).floor().max(0.0) as usize;
        let y1 = ((max_y + pad) * (H as f32) / 100.0).ceil().min((H - 1) as f32) as usize;
        if x0 > x1 || y0 > y1 {
            return;
        }

        let px_u = 100.0 / (SIZE as f32);
        let half_px = 0.5 * px_u;
        let seg_count = if closed { pts.len() } else { pts.len() - 1 };
        let alpha = clamp01(alpha);

        for py in y0..=y1 {
            let y = (py as f32 + 0.5) * 100.0 / (H as f32);
            let row = py * W;
            for px in x0..=x1 {
                let x = (px as f32 + 0.5) * 100.0 / (W as f32);
                let mut best = f32::INFINITY;
                for i in 0..seg_count {
                    let a = pts[i];
                    let b = pts[(i + 1) % pts.len()];
                    best = best.min(sd_segment(x, y, a[0], a[1], b[0], b[1], half_w));
                }
                let cov = clamp01((half_px - best) / px_u);
                if cov > 0.001 {
                    self.blend_pixel(row + px, color, cov * alpha);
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

/// Exact signed distance to a simple polygon (CW or CCW, convex or concave).
#[inline]
fn sd_polygon(px: f32, py: f32, pts: &[[f32; 2]]) -> f32 {
    let n = pts.len();
    let mut d = (px - pts[0][0]).powi(2) + (py - pts[0][1]).powi(2);
    let mut s = 1.0f32;
    let mut j = n - 1;
    for i in 0..n {
        let ex = pts[j][0] - pts[i][0];
        let ey = pts[j][1] - pts[i][1];
        let wx = px - pts[i][0];
        let wy = py - pts[i][1];
        let denom = ex * ex + ey * ey;
        let t = if denom > 1e-12 {
            ((wx * ex + wy * ey) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bx = wx - ex * t;
        let by = wy - ey * t;
        d = d.min(bx * bx + by * by);
        let c1 = py >= pts[i][1];
        let c2 = py < pts[j][1];
        let c3 = ex * wy > ey * wx;
        if (c1 && c2 && c3) || (!c1 && !c2 && !c3) {
            s = -s;
        }
        j = i;
    }
    s * d.sqrt()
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

// ── Math & Geometry Helpers (Ported from gyr-mascot-preview-v2.html) ────────

#[inline]
fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let denom = edge1 - edge0;
    let t = clamp01((x - edge0) / if denom.abs() > 1e-6 { denom } else { 1e-6 });
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn ease_in_out(t: f32) -> f32 {
    let t = clamp01(t);
    if t < 0.5 {
        2.0 * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(2) / 2.0
    }
}

fn eval_keys(phase: f32, keys: &[(f32, f32)]) -> f32 {
    let p = phase.rem_euclid(1.0);
    for w in keys.windows(2) {
        let (p0, v0) = w[0];
        let (p1, v1) = w[1];
        if p >= p0 && p <= p1 {
            let t = (p - p0) / (p1 - p0).max(1e-6);
            return lerp(v0, v1, ease_in_out(t));
        }
    }
    keys[0].1
}

fn blink_amount(phase: f32, center: f32, half_width: f32) -> f32 {
    let mut d = (phase - center).abs();
    if d > 0.5 {
        d = 1.0 - d;
    }
    if d >= half_width {
        return 0.0;
    }
    let t = 1.0 - d / half_width;
    (t * PI * 0.5).sin()
}

#[inline]
fn rot_pt(x: f32, y: f32, cx: f32, cy: f32, rad: f32) -> [f32; 2] {
    let (s, c) = rad.sin_cos();
    let dx = x - cx;
    let dy = y - cy;
    [cx + dx * c - dy * s, cy + dx * s + dy * c]
}

fn rot_pts<const N: usize>(pts: [[f32; 2]; N], cx: f32, cy: f32, rad: f32) -> [[f32; 2]; N] {
    if rad == 0.0 {
        return pts;
    }
    let (s, c) = rad.sin_cos();
    pts.map(|p| {
        let dx = p[0] - cx;
        let dy = p[1] - cy;
        [cx + dx * c - dy * s, cy + dx * s + dy * c]
    })
}

#[inline]
fn diamond(cx: f32, cy: f32, rx: f32, ry: f32) -> [[f32; 2]; 4] {
    [[cx, cy - ry], [cx + rx, cy], [cx, cy + ry], [cx - rx, cy]]
}

fn draw_faceted_mote(c: &mut Canvas, cx: f32, cy: f32, rx: f32, ry: f32, pal: Palette, alpha: f32) {
    if alpha <= 0.02 {
        return;
    }
    c.poly(&[[cx, cy - ry], [cx, cy + ry], [cx - rx, cy]], pal.hi, false, alpha);
    c.poly(&[[cx, cy - ry], [cx + rx, cy], [cx, cy + ry]], pal.md, false, alpha);
}

/// Shared 3-feather tail fan (pointing downward-left from pivot).
fn draw_tail_fan(
    c: &mut Canvas,
    pivot_x: f32,
    pivot_y: f32,
    angle_rad: f32,
    len: f32,
    spread: f32,
    pal: Palette,
) {
    let f1 = rot_pts(
        [
            [pivot_x - 2.2, pivot_y],
            [pivot_x + 2.8, pivot_y + 1.0],
            [pivot_x - spread * 0.25 + 1.8, pivot_y + len],
            [pivot_x - spread * 0.35 - 1.8, pivot_y + len - 3.6],
        ],
        pivot_x,
        pivot_y,
        angle_rad,
    );
    let f2 = rot_pts(
        [
            [pivot_x - 4.8, pivot_y + 0.5],
            [pivot_x - 0.6, pivot_y + 0.5],
            [pivot_x - spread * 0.92, pivot_y + len - 4.5],
            [pivot_x - spread * 1.12, pivot_y + len - 7.8],
        ],
        pivot_x,
        pivot_y,
        angle_rad,
    );
    let f3 = rot_pts(
        [
            [pivot_x + 0.4, pivot_y + 0.8],
            [pivot_x + 4.4, pivot_y + 1.8],
            [pivot_x + spread * 0.35, pivot_y + len - 5.2],
            [pivot_x + spread * 0.1, pivot_y + len - 2.8],
        ],
        pivot_x,
        pivot_y,
        angle_rad,
    );

    c.poly(&f2, pal.dk, false, 1.0);
    c.poly(&f3, pal.md, false, 1.0);
    let mid_tip = rot_pt(pivot_x - spread * 0.30, pivot_y + len, pivot_x, pivot_y, angle_rad);
    let mid_l = rot_pt(pivot_x - 2.6, pivot_y + 1.5, pivot_x, pivot_y, angle_rad);
    let mid_r = rot_pt(pivot_x + 2.4, pivot_y + 1.5, pivot_x, pivot_y, angle_rad);
    let mid_edge_l = rot_pt(
        pivot_x - spread * 0.35 - 2.0,
        pivot_y + len - 4.0,
        pivot_x,
        pivot_y,
        angle_rad,
    );
    let mid_edge_r = rot_pt(
        pivot_x - spread * 0.20 + 2.1,
        pivot_y + len - 4.2,
        pivot_x,
        pivot_y,
        angle_rad,
    );
    c.poly(&[mid_l, mid_tip, mid_edge_l], pal.dk, false, 1.0);
    c.poly(&[mid_r, mid_tip, mid_edge_r], pal.lt, false, 1.0);
    c.poly(&f1[..3], pal.md, false, 1.0);
    c.poly(&[mid_l, mid_r, mid_tip], pal.md, false, 0.25);
}

/// Shared 3/4 side-facing falcon head (crown, fierce eye cutout, separate hooked diamond beak).
#[allow(clippy::too_many_arguments)]
fn draw_profile_head(
    c: &mut Canvas,
    hx: f32,
    hy: f32,
    angle_rad: f32,
    scale: f32,
    blink: f32,
    pal: Palette,
    lx: f32,
) {
    let xform = |pts: &[[f32; 2]]| -> Vec<[f32; 2]> {
        let (s, cs) = angle_rad.sin_cos();
        pts.iter()
            .map(|p| {
                let dx = p[0] * scale;
                let dy = p[1] * scale;
                [hx + dx * cs - dy * s, hy + dx * s + dy * cs]
            })
            .collect()
    };

    c.poly(&xform(&[[-10.0, -2.0], [-2.0, 11.0], [10.0, 7.0], [11.0, -3.0]]), pal.dk, false, 1.0);
    c.poly(&xform(&[[-11.0, 2.0], [-3.0, 13.0], [4.0, 10.0], [-2.0, 2.0]]), pal.md, false, 1.0);
    c.poly(&xform(&[[-13.0, 1.0], [-10.0, -9.0], [-1.0, -14.0], [1.0, -3.0]]), pal.md, false, 1.0);
    c.poly(&xform(&[[-1.0, -14.0], [10.0, -9.0], [13.0, -1.0], [1.0, -3.0]]), pal.hi, false, 1.0);
    c.poly(&xform(&[[1.0, -3.0], [13.0, -1.0], [10.0, 7.0], [1.0, 8.0]]), pal.lt, false, 1.0);
    c.poly(&xform(&[[-1.0, -7.2], [11.6, -4.6], [12.4, -1.6], [0.5, -2.5]]), pal.hi, false, 1.0);

    let eye_h = (3.8 * (1.0 - blink * 0.88)).max(0.55);
    let eye_cy = 1.0;
    c.poly(
        &xform(&[
            [1.2 + lx, eye_cy - eye_h * 0.55],
            [9.8 + lx, eye_cy - eye_h * 0.72],
            [8.8 + lx, eye_cy + eye_h * 0.65],
            [1.9 + lx, eye_cy + eye_h * 0.55],
        ]),
        pal.cut,
        true,
        1.0,
    );

    if blink < 0.45 {
        c.poly(
            &xform(&[
                [6.8 + lx, eye_cy - 1.3],
                [8.4 + lx, eye_cy - 0.6],
                [7.2 + lx, eye_cy + 0.5],
                [6.0 + lx, eye_cy - 0.3],
            ]),
            pal.hi,
            false,
            1.0 - blink * 1.8,
        );
    }

    c.poly(&xform(&[[10.4, 0.2], [12.8, 1.4], [10.8, 8.2], [8.8, 7.2]]), pal.cut, true, 1.0);
    c.poly(&xform(&[[11.8, 1.0], [21.6, 5.2], [14.2, 6.2]]), pal.hi, false, 1.0);
    c.poly(&xform(&[[11.8, 1.0], [14.2, 6.2], [11.4, 7.8]]), pal.lt, false, 1.0);
    c.poly(&xform(&[[21.6, 5.2], [19.4, 11.4], [14.2, 6.2]]), pal.md, false, 1.0);
    c.poly(&xform(&[[14.2, 6.2], [19.4, 11.4], [12.2, 8.2]]), pal.dk, false, 1.0);
}

/// Shared 3D front-symmetrical faceted head (for Thinking, Searching, Working, Waiting).
#[allow(clippy::too_many_arguments)]
fn draw_front_head(
    c: &mut Canvas,
    hx: f32,
    hy: f32,
    tilt_rad: f32,
    yaw: f32,
    scale: f32,
    blink: f32,
    pal: Palette,
    sq: f32,
) {
    let xform = |pts: &[[f32; 2]]| -> Vec<[f32; 2]> {
        let (s, cs) = tilt_rad.sin_cos();
        pts.iter()
            .map(|p| {
                let dx = p[0] * scale;
                let dy = p[1] * scale;
                [hx + dx * cs - dy * s, hy + dx * s + dy * cs]
            })
            .collect()
    };

    let ridge_x = yaw * 4.4;
    let w_l = 13.5 - yaw * 2.2;
    let w_r = 13.5 + yaw * 2.2;
    let beak_tip_x = yaw * 7.2;
    let beak_base_x = yaw * 4.6;

    c.poly(&xform(&[[ridge_x, -15.0], [-w_l, -4.5], [-w_l * 0.68, 9.5], [beak_base_x, 13.2]]), pal.md, false, 1.0);
    c.poly(&xform(&[[ridge_x, -15.0], [w_r, -4.5], [w_r * 0.68, 9.5], [beak_base_x, 13.2]]), pal.dk, false, 1.0);

    c.poly(&xform(&[[ridge_x, -15.0], [-w_l, -4.5], [ridge_x, 1.5]]), pal.hi, false, 1.0);
    c.poly(&xform(&[[ridge_x, -15.0], [w_r, -4.5], [ridge_x, 1.5]]), pal.lt, false, 1.0);

    c.poly(&xform(&[[-w_l, -4.5], [-w_l * 0.25 + ridge_x * 0.4, 2.0 + sq], [ridge_x, 1.5]]), pal.lt, false, 1.0);
    c.poly(&xform(&[[w_r, -4.5], [w_r * 0.25 + ridge_x * 0.4, 2.0 + sq], [ridge_x, 1.5]]), pal.md, false, 1.0);

    let eye_h = (4.4 * (1.0 - blink * 0.9)).max(0.5);
    let le_in_x = ridge_x - 2.3;
    let le_out_x = -w_l * 0.78 + yaw * 1.4;
    c.poly(
        &xform(&[
            [le_out_x, -2.0 + sq],
            [le_in_x, 2.4 + sq * 0.6],
            [le_in_x - 1.2, 2.4 + eye_h + sq * 0.3],
            [le_out_x + 1.2, -2.0 + eye_h * 0.92 + sq * 0.4],
        ]),
        pal.cut,
        true,
        1.0,
    );

    let re_in_x = ridge_x + 2.3;
    let re_out_x = w_r * 0.78 + yaw * 1.4;
    c.poly(
        &xform(&[
            [re_out_x, -2.0 + sq],
            [re_in_x, 2.4 + sq * 0.6],
            [re_in_x + 1.2, 2.4 + eye_h + sq * 0.3],
            [re_out_x - 1.2, -2.0 + eye_h * 0.92 + sq * 0.4],
        ]),
        pal.cut,
        true,
        1.0,
    );

    if blink < 0.4 {
        let a = 1.0 - blink * 2.2;
        c.poly(
            &xform(&[
                [le_in_x - 2.8, 1.4 + sq * 0.5],
                [le_in_x - 1.6, 2.2 + sq * 0.5],
                [le_in_x - 2.3, 3.4 + sq * 0.5],
                [le_in_x - 3.6, 2.4 + sq * 0.5],
            ]),
            pal.hi,
            false,
            a,
        );
        c.poly(
            &xform(&[
                [re_in_x + 2.8, 1.4 + sq * 0.5],
                [re_in_x + 1.6, 2.2 + sq * 0.5],
                [re_in_x + 2.3, 3.4 + sq * 0.5],
                [re_in_x + 3.6, 2.4 + sq * 0.5],
            ]),
            pal.hi,
            false,
            a,
        );
    }

    c.poly(
        &xform(&[
            [beak_base_x, 2.0],
            [beak_base_x - 5.2, 6.2],
            [beak_base_x, 13.6],
            [beak_base_x + 5.2, 6.2],
        ]),
        pal.cut,
        true,
        1.0,
    );
    c.poly(&xform(&[[beak_base_x, 3.0], [beak_base_x - 4.4, 7.2], [beak_tip_x, 15.8]]), pal.hi, false, 1.0);
    c.poly(&xform(&[[beak_base_x, 3.0], [beak_base_x + 4.4, 7.2], [beak_tip_x, 15.8]]), pal.md, false, 1.0);
}

/// Sharp faceted talon claw gripping a horizontal rim at `y = rim_y`.
fn draw_talon(c: &mut Canvas, leg_x: f32, hip_y: f32, rim_y: f32, pal: Palette, is_back: bool) {
    let leg_col = if is_back { pal.dk } else { pal.md };
    let claw_hi = if is_back { pal.md } else { pal.hi };
    let claw_dk = if is_back { pal.cut } else { pal.dk };
    c.poly(
        &[[leg_x - 3.2, hip_y], [leg_x + 3.0, hip_y], [leg_x + 1.6, rim_y - 4.5], [leg_x - 2.0, rim_y - 4.5]],
        leg_col,
        false,
        1.0,
    );
    c.poly(
        &[[leg_x - 1.5, rim_y - 4.8], [leg_x + 1.5, rim_y - 4.8], [leg_x + 1.8, rim_y], [leg_x - 1.8, rim_y]],
        if is_back { pal.dk } else { pal.lt },
        false,
        1.0,
    );
    c.poly(
        &[[leg_x + 0.2, rim_y - 1.4], [leg_x + 5.0, rim_y - 0.6], [leg_x + 6.4, rim_y + 2.8], [leg_x + 2.6, rim_y + 1.0]],
        claw_hi,
        false,
        1.0,
    );
    c.poly(
        &[[leg_x + 2.6, rim_y + 1.0], [leg_x + 6.4, rim_y + 2.8], [leg_x + 4.8, rim_y + 4.4], [leg_x + 1.5, rim_y + 1.4]],
        claw_dk,
        false,
        1.0,
    );
    c.poly(
        &[[leg_x - 1.2, rim_y - 1.0], [leg_x + 2.2, rim_y - 0.2], [leg_x + 2.8, rim_y + 3.8], [leg_x - 0.4, rim_y + 1.6]],
        claw_hi,
        false,
        1.0,
    );
    c.poly(
        &[[leg_x - 1.4, rim_y - 1.2], [leg_x - 4.8, rim_y - 0.2], [leg_x - 5.4, rim_y + 2.6], [leg_x - 2.2, rim_y + 0.8]],
        claw_dk,
        false,
        1.0,
    );
}

// ── 6 Pose Renderers ────────────────────────────────────────────────────────

fn draw_pose(c: &mut Canvas, pose: Pose, phase: f32, pal: Palette) {
    let p = phase.rem_euclid(1.0);
    match pose {
        Pose::Sitting => draw_sitting(c, p, pal),
        Pose::Thinking => draw_thinking(c, p, pal),
        Pose::Searching => draw_searching(c, p, pal),
        Pose::Reading => draw_reading(c, p, pal),
        Pose::Working => draw_working(c, p, pal),
        Pose::Waiting => draw_waiting(c, p, pal),
    }
}

/// 1. Perching on top of the expanded details card (`y = 38/48`).
fn draw_sitting(c: &mut Canvas, phase: f32, pal: Palette) {
    let t = phase * TAU;
    let breath = t.sin() * 0.95;
    let tail_wag = (t - 0.5).sin() * 0.04;
    let wing_settle = eval_keys(
        phase,
        &[
            (0.0, 0.0),
            (0.58, 0.0),
            (0.66, 0.055),
            (0.74, -0.015),
            (0.82, 0.0),
            (1.0, 0.0),
        ],
    );
    let head_pitch = eval_keys(
        phase,
        &[
            (0.0, 0.0),
            (0.16, 0.175),
            (0.40, 0.175),
            (0.56, -0.05),
            (0.72, -0.05),
            (0.86, 0.02),
            (1.0, 0.0),
        ],
    );
    let blink = blink_amount(phase, 0.62, 0.045).max(blink_amount(phase, 0.92, 0.035));

    draw_tail_fan(c, 37.5, 69.5 + breath * 0.4, tail_wag + 0.16, 26.5, 11.5, pal);
    draw_talon(c, 43.5, 68.5 + breath * 0.5, PERCH_Y, pal, true);

    let by = breath;
    c.poly(&[[34.0, 42.0 + by], [44.0, 30.0 + by], [56.0, 36.0 + by], [44.0, 70.0 + by * 0.5], [31.0, 66.0 + by * 0.5]], pal.dk, false, 1.0);
    c.poly(&[[44.0, 30.0 + by], [58.0, 35.0 + by], [63.0, 52.0 + by * 0.8], [52.0, 70.0 + by * 0.5], [39.0, 68.0 + by * 0.5]], pal.md, false, 1.0);
    c.poly(&[[54.0, 33.0 + by], [66.0, 46.0 + by * 0.9], [61.0, 61.0 + by * 0.7], [51.0, 56.0 + by * 0.8]], pal.hi, false, 1.0);
    c.poly(&[[51.0, 56.0 + by * 0.8], [61.0, 61.0 + by * 0.7], [53.0, 71.0 + by * 0.5], [45.0, 67.0 + by * 0.5]], pal.lt, false, 1.0);
    c.poly(&[[53.0, 71.0 + by * 0.5], [61.0, 61.0 + by * 0.7], [58.0, 70.0 + by * 0.4]], pal.md, false, 1.0);

    draw_talon(c, 56.0, 67.8 + breath * 0.4, PERCH_Y, pal, false);

    let w_shift = wing_settle;
    let wx = 43.0;
    let wy = 39.0 + by;
    c.poly(&rot_pts([[29.0, 55.0 + by], [43.0, 39.0 + by], [54.0, 47.0 + by], [42.0, 68.0 + by * 0.6]], wx, wy, w_shift), pal.cut, true, 1.0);
    c.poly(&rot_pts([[42.0, 37.0 + by], [54.0, 46.0 + by], [36.0, 73.0 + by * 0.5], [27.0, 62.0 + by * 0.6]], wx, wy, w_shift), pal.hi, false, 1.0);
    c.poly(&rot_pts([[42.0, 37.0 + by], [27.0, 62.0 + by * 0.6], [26.0, 51.0 + by * 0.7]], wx, wy, w_shift), pal.lt, false, 1.0);
    c.poly(&rot_pts([[40.5, 43.5 + by], [45.0, 46.8 + by], [33.5, 66.0 + by * 0.5], [30.8, 62.6 + by * 0.55]], wx, wy, w_shift), pal.cut, true, 1.0);
    c.poly(&rot_pts([[45.8, 47.4 + by], [53.2, 48.0 + by], [38.2, 70.6 + by * 0.5], [34.4, 66.8 + by * 0.5]], wx, wy, w_shift), pal.lt, false, 1.0);
    c.poly(&rot_pts([[45.8, 47.4 + by], [38.2, 70.6 + by * 0.5], [41.5, 58.2 + by * 0.6]], wx, wy, w_shift), pal.md, false, 1.0);

    draw_profile_head(c, 56.0, 27.0 + by * 1.15, head_pitch, 1.02, blink, pal, if head_pitch > 0.08 { 0.6 } else { 0.0 });
}

/// 2. Thinking (front-3/4 bust + contemplative head-cock + 3 diamond thought-motes).
fn draw_thinking(c: &mut Canvas, phase: f32, pal: Palette) {
    let t = phase * TAU;
    let breath = t.sin() * 1.1;
    let tilt = eval_keys(
        phase,
        &[
            (0.0, 0.0),
            (0.14, -0.225),
            (0.36, -0.225),
            (0.52, 0.19),
            (0.74, 0.19),
            (0.88, 0.0),
            (1.0, 0.0),
        ],
    );
    let yaw = eval_keys(
        phase,
        &[
            (0.0, 0.0),
            (0.14, -0.24),
            (0.36, -0.24),
            (0.52, 0.22),
            (0.74, 0.22),
            (0.88, 0.0),
            (1.0, 0.0),
        ],
    );
    let blink = blink_amount(phase, 0.44, 0.045);

    let motes = [
        (33.0f32, 23.0f32, 3.1f32, 4.1f32, 0.0f32),
        (50.0, 14.0, 4.1, 5.5, 0.33),
        (67.0, 23.0, 3.1, 4.1, 0.66),
    ];
    for (bx, by, rx, ry, off) in motes {
        let mp = (phase + off).rem_euclid(1.0);
        let lift = (mp * TAU).sin() * 3.2;
        let pulse = 0.78 + 0.32 * (0.5 + 0.5 * (mp * TAU).cos());
        let alpha = 0.38 + 0.62 * (0.5 + 0.5 * (mp * TAU).cos());
        c.poly(&diamond(bx, by + lift, rx * pulse * 1.65, ry * pulse * 1.55), pal.glow, true, alpha * 0.2);
        draw_faceted_mote(c, bx, by + lift, rx * pulse, ry * pulse, pal, alpha);
    }

    let y0 = breath;
    c.poly(&[[50.0, 56.0 + y0], [22.0, 69.0 + y0], [26.0, 90.0 + y0 * 0.3], [50.0, 93.0]], pal.md, false, 1.0);
    c.poly(&[[50.0, 56.0 + y0], [78.0, 69.0 + y0], [74.0, 90.0 + y0 * 0.3], [50.0, 93.0]], pal.dk, false, 1.0);
    c.poly(&[[27.0, 68.0 + y0], [34.0, 64.0 + y0], [36.0, 86.0 + y0 * 0.3], [30.0, 88.0 + y0 * 0.3]], pal.cut, true, 1.0);
    c.poly(&[[73.0, 68.0 + y0], [66.0, 64.0 + y0], [64.0, 86.0 + y0 * 0.3], [70.0, 88.0 + y0 * 0.3]], pal.cut, true, 1.0);
    c.poly(&[[22.0, 69.0 + y0], [29.0, 66.0 + y0], [30.0, 88.0 + y0 * 0.3], [26.0, 90.0 + y0 * 0.3]], pal.hi, false, 1.0);
    c.poly(&[[78.0, 69.0 + y0], [71.0, 66.0 + y0], [70.0, 88.0 + y0 * 0.3], [74.0, 90.0 + y0 * 0.3]], pal.lt, false, 1.0);
    c.poly(&[[50.0, 56.0 + y0], [36.0, 67.0 + y0], [41.0, 90.0 + y0 * 0.3], [50.0, 94.0]], pal.hi, false, 1.0);
    c.poly(&[[50.0, 56.0 + y0], [64.0, 67.0 + y0], [59.0, 90.0 + y0 * 0.3], [50.0, 94.0]], pal.lt, false, 1.0);
    c.poly(&[[50.0, 62.0 + y0], [43.0, 75.0 + y0 * 0.6], [50.0, 94.0]], pal.lt, false, 1.0);
    c.poly(&[[50.0, 62.0 + y0], [57.0, 75.0 + y0 * 0.6], [50.0, 94.0]], pal.md, false, 1.0);
    c.poly(&[[40.0, 58.0 + y0], [60.0, 58.0 + y0], [50.0, 69.0 + y0]], pal.cut, true, 0.35);

    draw_front_head(c, 50.0, 46.0 + y0 * 1.1, tilt, yaw, 1.18, blink, pal, 0.7);
}

/// 3. Searching (icon.png twin-blade hover + hawk scan + radar chevron arcs).
fn draw_searching(c: &mut Canvas, phase: f32, pal: Palette) {
    let t = phase * TAU;
    let hover_y = (t * 2.0).sin() * 2.1;
    let yaw = eval_keys(
        phase,
        &[
            (0.0, 0.0),
            (0.09, -0.45),
            (0.36, -0.45),
            (0.47, 0.45),
            (0.76, 0.45),
            (0.88, 0.0),
            (1.0, 0.0),
        ],
    );
    let head_tilt = yaw * 0.24;
    let bank = yaw * 0.085;
    let flap = (t * 2.0).sin() * 3.4;
    let blink = blink_amount(phase, 0.41, 0.03);

    let sweep_base_y = 85.0;
    let scan_x = 50.0 + yaw * 26.0;
    for r in 0..2 {
        let wave = (phase * 2.0 + (r as f32) * 0.5).rem_euclid(1.0);
        let rad = 11.0 + wave * 24.0;
        let alpha = (1.0 - wave) * (0.42 - (r as f32) * 0.08);
        let y_off = sweep_base_y - 4.0 + wave * 9.0;
        c.stroke_poly(
            &[
                [scan_x - rad * 0.78, y_off - rad * 0.22],
                [scan_x, y_off + rad * 0.2],
                [scan_x + rad * 0.78, y_off - rad * 0.22],
            ],
            pal.glow,
            1.65 - (r as f32) * 0.35,
            false,
            alpha,
        );
    }
    draw_faceted_mote(c, scan_x, 86.0, 2.2, 2.2, pal, 0.72);

    let ty = hover_y;
    c.poly(&[[50.0, 9.0 + ty], [44.5, 16.0 + ty], [50.0, 38.0 + ty]], pal.hi, false, 1.0);
    c.poly(&[[50.0, 9.0 + ty], [55.5, 16.0 + ty], [50.0, 38.0 + ty]], pal.lt, false, 1.0);
    c.poly(&[[40.0, 16.5 + ty], [44.5, 15.5 + ty], [45.5, 36.0 + ty], [42.0, 32.0 + ty]], pal.lt, false, 1.0);
    c.poly(&[[60.0, 16.5 + ty], [55.5, 15.5 + ty], [54.5, 36.0 + ty], [58.0, 32.0 + ty]], pal.dk, false, 1.0);

    for (s, k) in [-1.0f32, 1.0].into_iter().enumerate() {
        let tip_dy = flap + k * yaw * 4.5;
        let wing_rad = bank + k * (t * 2.0).sin() * 0.05;
        let piv_x = 50.0 + k * 10.0;
        let piv_y = 44.0 + ty;
        let pt = |dx: f32, y: f32, extra_tip: bool| -> [f32; 2] {
            rot_pt(50.0 + k * dx, y + ty + if extra_tip { tip_dy } else { 0.0 }, piv_x, piv_y, wing_rad)
        };
        c.poly(&[pt(10.5, 9.0, true), pt(10.5, 20.0, false), pt(30.0, 37.0, true), pt(43.0, 37.0, true)], if s == 0 { pal.hi } else { pal.lt }, false, 1.0);
        c.poly(&[pt(30.0, 37.0, true), pt(43.0, 37.0, true), pt(13.0, 62.0, false), pt(9.0, 53.0, false)], if s == 0 { pal.md } else { pal.dk }, false, 1.0);
        c.poly(&[pt(10.5, 24.5, false), pt(10.5, 33.0, false), pt(23.0, 39.5, true), pt(28.5, 39.5, true)], pal.lt, false, 1.0);
        c.poly(&[pt(23.0, 39.5, true), pt(28.5, 39.5, true), pt(12.5, 53.0, false), pt(9.2, 46.0, false)], if s == 0 { pal.dk } else { pal.md }, false, 1.0);
    }

    c.poly(&[[50.0, 32.0 + ty], [40.5, 42.0 + ty], [44.0, 58.0 + ty], [50.0, 60.0 + ty]], pal.hi, false, 1.0);
    c.poly(&[[50.0, 32.0 + ty], [59.5, 42.0 + ty], [56.0, 58.0 + ty], [50.0, 60.0 + ty]], pal.md, false, 1.0);
    c.poly(&[[40.5, 42.0 + ty], [44.0, 58.0 + ty], [38.5, 54.0 + ty]], pal.lt, false, 1.0);
    c.poly(&[[59.5, 42.0 + ty], [56.0, 58.0 + ty], [61.5, 54.0 + ty]], pal.dk, false, 1.0);

    draw_front_head(c, 50.0, 64.0 + hover_y * 0.3, head_tilt, yaw, 0.94, blink, pal, 0.8);
}

/// 4. Reading (perched falcon tracking an angled 3-line slate).
fn draw_reading(c: &mut Canvas, phase: f32, pal: Palette) {
    let (line_idx, scan_t, nod) = if phase < 0.28 {
        (0usize, smoothstep(0.0, 0.25, phase), 0.0f32)
    } else if phase < 0.56 {
        (1, smoothstep(0.30, 0.53, phase), 0.0)
    } else if phase < 0.84 {
        (2, smoothstep(0.58, 0.81, phase), 0.0)
    } else {
        (2, 1.0, (((phase - 0.84) / 0.16) * PI).sin() * 0.11)
    };
    let blink = blink_amount(phase, 0.90, 0.042);

    let line_pitch_base = 0.22 + (line_idx as f32) * 0.12;
    let sweep_pitch = lerp(-0.04, 0.08, scan_t);
    let head_pitch = line_pitch_base + sweep_pitch + nod;
    let head_shift_x = lerp(-1.2, 2.6, scan_t);
    let head_shift_y = (line_idx as f32) * 1.1 + nod * 3.0;

    let page_outer = [[38.0, 66.0], [85.0, 58.0], [93.0, 86.0], [44.0, 94.0]];
    let page_rim = [[44.0, 94.0], [93.0, 86.0], [93.0, 89.2], [44.0, 97.2]];
    c.poly(&page_rim, pal.dk, false, 1.0);
    c.poly(&page_outer, pal.cut, true, 1.0);
    c.stroke_poly(&page_outer, pal.md, 1.35, true, 1.0);
    if phase >= 0.84 {
        let sa = (((phase - 0.84) / 0.16) * PI).sin() * 0.35;
        c.poly(&[[39.0, 67.0], [84.0, 59.0], [89.0, 76.0], [42.0, 83.0]], pal.glow, true, sa);
    }

    let lines = [
        (46.5f32, 72.0f32, 79.5f32, 66.2f32),
        (48.2, 79.2, 82.0, 73.2),
        (50.0, 86.2, 71.0, 82.5),
    ];
    for (i, (ax, ay, bx, by)) in lines.into_iter().enumerate() {
        let active = i == line_idx && phase < 0.86;
        let done = i < line_idx;
        let base_alpha = if active { 0.32 } else if done { 0.30 } else { 0.24 };
        c.stroke_poly(&[[ax, ay], [bx, by]], pal.md, 3.0, false, base_alpha);
        if active {
            let seg_start = (scan_t - 0.30).max(0.0);
            let seg_end = (scan_t + 0.08).min(1.0);
            let sx0 = lerp(ax, bx, seg_start);
            let sy0 = lerp(ay, by, seg_start);
            let sx1 = lerp(ax, bx, seg_end);
            let sy1 = lerp(ay, by, seg_end);
            c.stroke_poly(&[[sx0, sy0], [sx1, sy1]], pal.hi, 3.2, false, 0.96);
            let cx = lerp(ax, bx, scan_t);
            let cy = lerp(ay, by, scan_t);
            draw_faceted_mote(c, cx, cy, 2.2, 2.8, pal, 0.9);
        }
    }

    let breath = (phase * TAU).sin() * 0.65;
    draw_tail_fan(c, 21.5, 67.0 + breath * 0.4, 0.48, 22.0, 9.5, pal);
    c.poly(&[[18.0, 41.0 + breath], [29.0, 30.0 + breath], [44.0, 38.0 + breath], [34.0, 68.0], [18.0, 63.0]], pal.dk, false, 1.0);
    c.poly(&[[29.0, 30.0 + breath], [45.0, 36.0 + breath], [50.0, 52.0 + breath * 0.6], [38.0, 67.0], [24.0, 64.0]], pal.md, false, 1.0);
    c.poly(&[[40.0, 34.0 + breath], [52.0, 46.0 + breath * 0.7], [46.0, 58.0 + breath * 0.5], [37.0, 52.0 + breath * 0.6]], pal.hi, false, 1.0);
    c.poly(&[[37.0, 52.0 + breath * 0.6], [46.0, 58.0 + breath * 0.5], [39.0, 67.0], [30.0, 64.0]], pal.lt, false, 1.0);
    c.poly(&[[26.0, 39.0 + breath], [38.0, 45.0 + breath], [22.0, 68.0], [13.0, 59.0]], pal.hi, false, 1.0);
    c.poly(&[[25.0, 44.0 + breath], [30.0, 46.5 + breath], [19.5, 63.0], [16.5, 60.0]], pal.cut, true, 1.0);
    c.poly(&[[30.8, 47.0 + breath], [37.2, 47.5 + breath], [24.2, 67.0], [20.5, 64.0]], pal.lt, false, 1.0);
    draw_talon(c, 39.5, 61.5, 66.2, pal, false);

    draw_profile_head(c, 45.0 + head_shift_x, 27.5 + head_shift_y + breath * 0.8, head_pitch, 0.98, blink, pal, 0.8);
}

/// 5. Working (v2 symmetrical head-up ascending flight with twin-blade wingbeats).
fn draw_working(c: &mut Canvas, phase: f32, pal: Palette) {
    let beat = (phase * 2.0).rem_euclid(1.0);
    let w = beat * TAU;
    let wing_t = -(w + 0.35 * w.sin()).cos();
    let tip_t = -((w - 0.55) + 0.35 * (w - 0.55).sin()).cos();
    let by = -(w - 0.6).sin() * 2.8;
    let flare = 0.5 + 0.5 * wing_t;
    let blink = blink_amount(phase, 0.52, 0.03);

    let sp1 = beat;
    let a1 = (sp1 * PI).sin() * 0.62;
    let sp2 = (beat + 0.5).rem_euclid(1.0);
    let a2 = (sp2 * PI).sin() * 0.72;
    for k in [-1.0f32, 1.0] {
        let cx1 = 50.0 + k * lerp(22.0, 33.0, sp1);
        let cy1 = lerp(74.0, 92.0, sp1);
        c.stroke_poly(
            &[
                [cx1 - k * 4.5, cy1 - 2.6],
                [cx1, cy1 + 1.8],
                [cx1 + k * 4.2, cy1 - 2.0],
            ],
            pal.glow,
            1.65,
            false,
            a1,
        );

        let mx = 50.0 + k * lerp(15.0, 24.0, sp2);
        let my = lerp(76.0, 94.0, sp2);
        let ms = 1.0 - sp2 * 0.35;
        draw_faceted_mote(c, mx, my, 2.1 * ms, 2.7 * ms, pal, a2);
    }

    let ty0 = 65.0 + by * 0.8;
    let ty_end = 91.5 + by * 0.6;
    let tf = flare * 2.4;
    c.poly(&[[50.0, ty0], [45.6, 84.5 + by * 0.6], [50.0, ty_end]], pal.hi, false, 1.0);
    c.poly(&[[50.0, ty0], [54.4, 84.5 + by * 0.6], [50.0, ty_end]], pal.lt, false, 1.0);
    c.poly(&[[46.0, ty0 + 1.0], [45.6, 84.5 + by * 0.6], [39.8 - tf, 86.8 + by * 0.6], [42.0 - tf * 0.6, 71.5 + by * 0.7]], pal.lt, false, 1.0);
    c.poly(&[[54.0, ty0 + 1.0], [54.4, 84.5 + by * 0.6], [60.2 + tf, 86.8 + by * 0.6], [58.0 + tf * 0.6, 71.5 + by * 0.7]], pal.dk, false, 1.0);

    for (s, k) in [-1.0f32, 1.0].into_iter().enumerate() {
        let sh = [50.0 + k * 9.0, 44.0 + by];
        let wr = [50.0 + k * (24.0 + 5.0 * (1.0 - wing_t * wing_t)), 42.0 + by + wing_t * 17.0];
        let tp = [50.0 + k * (34.0 + 10.0 * (1.0 - tip_t * tip_t)), 40.0 + by + tip_t * 31.0];
        let fl = [50.0 + k * 8.5, 57.0 + by];

        let g_out_sh = [lerp(sh[0], fl[0], 0.42), lerp(sh[1], fl[1], 0.42)];
        let g_out_wr = [wr[0] - k * 4.2, wr[1] + 7.2];
        let g_out_tp = [tp[0] - k * 8.2, tp[1] + 6.0];

        c.poly(&[sh, wr, g_out_wr, g_out_sh], if s == 0 { pal.hi } else { pal.lt }, false, 1.0);
        c.poly(&[wr, tp, g_out_tp, g_out_wr], if s == 0 { pal.lt } else { pal.md }, false, 1.0);

        let i_sh = [50.0 + k * 8.8, 52.2 + by];
        let i_wr = [wr[0] - k * 6.2, wr[1] + 10.6];
        let i_tp = [tp[0] - k * 13.5, tp[1] + 9.4];
        let i_mid = [wr[0] - k * 9.8, wr[1] + 16.0];
        let i_tip_in = [tp[0] - k * 17.5, tp[1] + 13.0];

        c.poly(&[i_sh, i_wr, i_mid, fl], if s == 0 { pal.lt } else { pal.md }, false, 1.0);
        c.poly(&[i_wr, i_tp, i_tip_in, i_mid], if s == 0 { pal.md } else { pal.dk }, false, 1.0);
    }

    c.poly(&[[50.0, 35.0 + by], [40.2, 44.5 + by], [50.0, 56.0 + by]], pal.hi, false, 1.0);
    c.poly(&[[50.0, 35.0 + by], [59.8, 44.5 + by], [50.0, 56.0 + by]], pal.lt, false, 1.0);
    c.poly(&[[40.2, 44.5 + by], [44.2, 64.0 + by * 0.85], [50.0, 69.0 + by * 0.85], [50.0, 56.0 + by]], pal.lt, false, 1.0);
    c.poly(&[[59.8, 44.5 + by], [55.8, 64.0 + by * 0.85], [50.0, 69.0 + by * 0.85], [50.0, 56.0 + by]], pal.md, false, 1.0);
    c.poly(&[[40.2, 44.5 + by], [44.2, 64.0 + by * 0.85], [39.5, 59.0 + by * 0.9]], pal.md, false, 1.0);
    c.poly(&[[59.8, 44.5 + by], [55.8, 64.0 + by * 0.85], [60.5, 59.0 + by * 0.9]], pal.dk, false, 1.0);

    draw_front_head(c, 50.0, 27.0 + by * 0.9, 0.0, 0.0, 0.92, blink, pal, 0.9);
}

/// 6. Waiting (poised front-facing perch with expanding octagonal beacon halo).
fn draw_waiting(c: &mut Canvas, phase: f32, pal: Palette) {
    let t = phase * TAU;
    let breath = t.sin() * 0.9;
    let head_tilt = eval_keys(
        phase,
        &[(0.0, 0.0), (0.20, 0.125), (0.55, 0.125), (0.76, 0.0), (1.0, 0.0)],
    );
    let head_lift = eval_keys(
        phase,
        &[(0.0, 0.0), (0.20, -1.6), (0.55, -1.6), (0.76, 0.0), (1.0, 0.0)],
    );
    let blink = blink_amount(phase, 0.42, 0.048);

    for r in 0..2 {
        let wp = (phase + (r as f32) * 0.5).rem_euclid(1.0);
        let rad = 18.0 + wp * 30.0;
        let alpha = (1.0 - wp) * (1.0 - wp) * 0.58;
        let oct: [[f32; 2]; 8] = std::array::from_fn(|i| {
            let a = (i as f32 / 8.0) * TAU + PI / 8.0;
            [50.0 + a.cos() * rad, 54.0 + a.sin() * rad * 0.94]
        });
        c.stroke_poly(&oct, pal.glow, 1.65, true, alpha);
    }

    c.stroke_poly(&[[34.0, 88.0], [66.0, 88.0]], pal.md, 1.5, false, 0.36);

    c.poly(&[[50.0, 72.0], [44.0, 88.0], [50.0, 93.0]], pal.dk, false, 1.0);
    c.poly(&[[50.0, 72.0], [56.0, 88.0], [50.0, 93.0]], pal.md, false, 1.0);

    draw_talon(c, 43.5, 76.0, 87.5, pal, false);
    draw_talon(c, 56.5, 76.0, 87.5, pal, false);

    let y0 = breath;
    for (s, k) in [-1.0f32, 1.0].into_iter().enumerate() {
        let x = |dx: f32| 50.0 + k * dx;
        c.poly(&[[x(10.0), 46.0 + y0], [x(23.0), 56.0 + y0], [x(19.0), 81.0], [x(9.0), 75.0]], if s == 0 { pal.hi } else { pal.lt }, false, 1.0);
        c.poly(&[[x(11.5), 52.0 + y0], [x(14.5), 54.0 + y0], [x(13.5), 76.0], [x(10.8), 74.0]], pal.cut, true, 1.0);
        c.poly(&[[x(15.0), 54.0 + y0], [x(19.0), 58.0 + y0], [x(16.5), 79.0], [x(14.0), 76.5]], if s == 0 { pal.lt } else { pal.md }, false, 1.0);
    }

    c.poly(&[[50.0, 44.0 + y0], [36.0, 56.0 + y0], [41.0, 78.0], [50.0, 82.0]], pal.hi, false, 1.0);
    c.poly(&[[50.0, 44.0 + y0], [64.0, 56.0 + y0], [59.0, 78.0], [50.0, 82.0]], pal.lt, false, 1.0);
    c.poly(&[[50.0, 50.0 + y0], [43.0, 66.0 + y0 * 0.5], [50.0, 82.0]], pal.lt, false, 1.0);
    c.poly(&[[50.0, 50.0 + y0], [57.0, 66.0 + y0 * 0.5], [50.0, 82.0]], pal.md, false, 1.0);
    c.poly(&[[41.0, 45.0 + y0], [59.0, 45.0 + y0], [50.0, 54.0 + y0]], pal.cut, true, 0.30);

    draw_front_head(c, 50.0, 32.0 + y0 * 1.15 + head_lift, head_tilt, 0.0, 1.08, blink, pal, -0.3);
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
                for frame in &frames {
                    assert_eq!(frame.len(), W * H * 4);
                    assert!(frame.iter().skip(3).step_by(4).any(|&a| a > 200));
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
    fn sitting_pose_grips_and_overhangs_card_rim() {
        let mut c = Canvas::new();
        draw_pose(&mut c, Pose::Sitting, 0.0, palette(Accent::Mint, true));
        let frame = c.into_rgba();
        let rim_row = ((38.0 / 48.0) * (H as f32)).round() as usize;
        let overhang_start = ((40.0 / 48.0) * (H as f32)).ceil() as usize;
        let row_has_opaque = |y: usize| {
            (0..W).any(|x| frame[(y * W + x) * 4 + 3] > 200)
        };
        assert!(row_has_opaque(rim_row), "talons should anchor on the card rim row {rim_row}");
        assert!(
            (overhang_start..H).any(row_has_opaque),
            "tail should overhang below row {overhang_start}"
        );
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
