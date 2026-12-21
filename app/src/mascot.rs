//! Minimal geometric motion glyphs for Gyr, rendered with smooth signed-distance anti-aliasing
//! directly into `rune::Pixels` handles. A single lightweight ticker updates each handle in place
//! without triggering UI tree rebuilds, and Rune wakes only windows currently showing a glyph.

use std::f32::consts::TAU;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rune::{El, ImageFilter, Pixels, el};

use crate::hermes::{Chat, Item};

pub const SIZE: u32 = 64;
const W: usize = SIZE as usize;
const H: usize = SIZE as usize;
const FRAMES: usize = 36;
#[cfg(not(test))]
const FRAME_MS: u64 = 45;

/// Minimal motion states in chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pose {
    /// Smooth gyroscopic orbit of minimal dots (reasoning, planning, memory).
    Thinking,
    /// Four slim kinetic bars pulsing in sequence (shell, edits, active work).
    Working,
    /// Slow breathing halo beacon (waiting on approval or clarification).
    Waiting,
    /// Minimal radar arc sweep (web search, file search, browser).
    Searching,
    /// Smooth scan highlight gliding across three minimal text lines (reading files/images).
    Reading,
    /// Sleek hovering geometric chevron mark (expanded details / idle accent).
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

/// Returns a smooth, minimal animated glyph element for `pose` and theme `dark`.
pub fn sprite(pose: Pose, dark: bool, size: f32) -> El {
    let bank = Bank::get();
    let p = bank.pixels(pose, dark);
    el().size(size, size).pixels(p).image_filter(ImageFilter::Linear)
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
            .filter(|a| !a.starts_with("Waiting") && !matches!(*a, "Thinking…" | "Working…" | "Sending…" | "Uploading…"))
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

// ── Frame Bank + Background Ticker ──────────────────────────────────────────

struct Bank {
    light: Vec<Pixels>,
    dark: Vec<Pixels>,
}

static BANK: OnceLock<Bank> = OnceLock::new();

impl Bank {
    fn get() -> &'static Bank {
        BANK.get_or_init(|| {
            let mut light = Vec::with_capacity(Pose::ALL.len());
            let mut dark = Vec::with_capacity(Pose::ALL.len());
            let mut specs = Vec::with_capacity(Pose::ALL.len() * 2);

            for pose in Pose::ALL {
                let light_frames = render_pose_frames(pose, false);
                let dark_frames = render_pose_frames(pose, true);

                let lp = Pixels::new();
                lp.set_shared(SIZE, SIZE, light_frames[0].clone());
                let dp = Pixels::new();
                dp.set_shared(SIZE, SIZE, dark_frames[0].clone());

                specs.push((lp.clone(), light_frames));
                specs.push((dp.clone(), dark_frames));

                light.push(lp);
                dark.push(dp);
            }

            #[cfg(not(test))]
            std::thread::Builder::new()
                .name("gyr-motion".into())
                .spawn(move || {
                    let start = Instant::now();
                    let mut last_idx = 0usize;
                    loop {
                        std::thread::sleep(Duration::from_millis(FRAME_MS));
                        let idx = ((start.elapsed().as_millis() as u64 / FRAME_MS) as usize) % FRAMES;
                        if idx != last_idx {
                            last_idx = idx;
                            for (pixels, frames) in &specs {
                                pixels.set_shared(SIZE, SIZE, frames[idx].clone());
                            }
                        }
                    }
                })
                .ok();
            #[cfg(test)]
            let _ = (&specs, Instant::now(), Duration::from_millis(0));

            Bank { light, dark }
        })
    }

    fn pixels(&self, pose: Pose, dark: bool) -> &Pixels {
        let list = if dark { &self.dark } else { &self.light };
        &list[pose.idx()]
    }
}

// ── Minimal Anti-Aliased SDF Renderer ───────────────────────────────────────

const INK_LIGHT: [u8; 3] = [24, 24, 28];
const INK_DARK: [u8; 3] = [240, 240, 244];

fn render_pose_frames(pose: Pose, dark: bool) -> Vec<Arc<[u8]>> {
    let rgb = if dark { INK_DARK } else { INK_LIGHT };
    (0..FRAMES)
        .map(|f| {
            let phase = (f as f32) / (FRAMES as f32);
            render_frame(pose, phase, rgb)
        })
        .collect()
}

fn render_frame(pose: Pose, phase: f32, rgb: [u8; 3]) -> Arc<[u8]> {
    let mut buf = vec![0u8; W * H * 4];
    for py in 0..H {
        let y = (py as f32 + 0.5) / (H as f32) * 2.0 - 1.0;
        for px in 0..W {
            let x = (px as f32 + 0.5) / (W as f32) * 2.0 - 1.0;
            let alpha = sample_pose(pose, x, y, phase).clamp(0.0, 1.0);
            if alpha > 0.002 {
                let i = (py * W + px) * 4;
                buf[i] = rgb[0];
                buf[i + 1] = rgb[1];
                buf[i + 2] = rgb[2];
                buf[i + 3] = (alpha * 255.0).round() as u8;
            }
        }
    }
    Arc::from(buf)
}

#[inline]
fn aa(dist: f32) -> f32 {
    // Smooth 1.25px anti-aliased edge in normalized [-1, 1] coordinates.
    let fw = 2.5 / (SIZE as f32);
    ((fw * 0.5 - dist) / fw).clamp(0.0, 1.0)
}

#[inline]
fn sd_circle(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> f32 {
    ((x - cx).hypot(y - cy)) - r
}

#[inline]
fn sd_ring(x: f32, y: f32, r: f32, half_thick: f32) -> f32 {
    (x.hypot(y) - r).abs() - half_thick
}

#[inline]
fn sd_segment(x: f32, y: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
    let pax = x - ax;
    let pay = y - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = (bax * bax + bay * bay).max(1e-6);
    let h = ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0);
    (pax - bax * h).hypot(pay - bay * h) - r
}

#[inline]
fn blend_max(a: f32, b: f32) -> f32 {
    a.max(b)
}

fn sample_pose(pose: Pose, x: f32, y: f32, phase: f32) -> f32 {
    let t = phase * TAU;
    match pose {
        Pose::Thinking => {
            // Subtle hairline orbit ring + 3 staggered orbiting dots (a minimal gyre).
            let mut a = aa(sd_ring(x, y, 0.54, 0.025)) * 0.22;
            for k in 0..3 {
                let ang = t + (k as f32) * (TAU / 3.0);
                let cx = ang.cos() * 0.54;
                let cy = ang.sin() * 0.54;
                let pulse = 0.115 + 0.025 * (t + k as f32 * 2.1).sin();
                let intensity = 0.55 + 0.45 * (0.5 + 0.5 * (ang - t * 0.5).cos());
                a = blend_max(a, aa(sd_circle(x, y, cx, cy, pulse)) * intensity);
            }
            a
        }
        Pose::Working => {
            // 4 slim vertical kinetic bars undulating smoothly.
            let mut a = 0.0f32;
            let xs = [-0.46, -0.155, 0.155, 0.46];
            for (i, &bx) in xs.iter().enumerate() {
                let wave = 0.5 + 0.5 * (t - (i as f32) * 0.9).sin();
                let half_h = 0.18 + 0.36 * wave;
                let bar = aa(sd_segment(x, y, bx, -half_h, bx, half_h, 0.068));
                let opacity = 0.42 + 0.58 * wave;
                a = blend_max(a, bar * opacity);
            }
            a
        }
        Pose::Waiting => {
            // Calm center dot with a slow expanding breathing halo.
            let breathe = 0.5 - 0.5 * t.cos();
            let core = aa(sd_circle(x, y, 0.0, 0.0, 0.18 + 0.03 * breathe)) * 0.92;
            let halo_r = 0.26 + 0.48 * phase;
            let halo_fade = (1.0 - phase).powf(1.4) * 0.7;
            let halo = aa(sd_ring(x, y, halo_r, 0.032)) * halo_fade;
            let outer = aa(sd_ring(x, y, 0.68, 0.02)) * 0.16;
            blend_max(core, blend_max(halo, outer))
        }
        Pose::Searching => {
            // Minimal radar ring + rotating sweep arc + lock dot.
            let mut a = aa(sd_ring(x, y, 0.60, 0.032)) * 0.24;
            let r = x.hypot(y);
            let ang = y.atan2(x);
            let mut delta = (t - ang).rem_euclid(TAU);
            if delta > TAU {
                delta -= TAU;
            }
            // Bright arc head with smooth trailing fade along the ring.
            let arc_len = 1.65;
            if delta < arc_len {
                let trail = (1.0 - delta / arc_len).powf(1.6);
                let ring_hit = aa((r - 0.60).abs() - 0.05);
                a = blend_max(a, ring_hit * trail * 0.95);
            }
            // Subtle sweeping spoke + center pivot.
            let hx = t.cos() * 0.56;
            let hy = t.sin() * 0.56;
            a = blend_max(a, aa(sd_segment(x, y, 0.0, 0.0, hx, hy, 0.028)) * 0.55);
            a = blend_max(a, aa(sd_circle(x, y, 0.0, 0.0, 0.075)) * 0.85);
            a
        }
        Pose::Reading => {
            // Three minimal horizontal lines with a smooth scan wave gliding top-to-bottom.
            let ys = [-0.36, 0.0, 0.36];
            let lens = [0.56, 0.56, 0.36];
            let scan_y = -0.58 + 1.16 * (0.5 - 0.5 * t.cos());
            let mut a = 0.0f32;
            for i in 0..3 {
                let ly = ys[i];
                let d = (ly - scan_y).abs();
                let focus = (1.0 - d / 0.42).clamp(0.0, 1.0);
                let opacity = 0.28 + 0.72 * focus;
                let half_w = lens[i];
                let x0 = -0.56;
                let x1 = x0 + half_w * 2.0;
                a = blend_max(a, aa(sd_segment(x, y, x0, ly, x1, ly, 0.055)) * opacity);
            }
            a
        }
        Pose::Sitting => {
            // Sleek twin-angle falcon chevron mark with a gentle hover.
            let bob = 0.05 * t.sin();
            let left = aa(sd_segment(x, y, -0.46, 0.16 + bob, 0.0, -0.26 + bob, 0.065));
            let right = aa(sd_segment(x, y, 0.0, -0.26 + bob, 0.46, 0.16 + bob, 0.065));
            let lower_l = aa(sd_segment(x, y, -0.28, 0.34 + bob, 0.0, 0.08 + bob, 0.048)) * 0.42;
            let lower_r = aa(sd_segment(x, y, 0.0, 0.08 + bob, 0.28, 0.34 + bob, 0.048)) * 0.42;
            blend_max(blend_max(left, right), blend_max(lower_l, lower_r))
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
                let frames = render_pose_frames(pose, dark);
                assert_eq!(frames.len(), FRAMES);
                for frame in &frames {
                    assert_eq!(frame.len(), W * H * 4);
                    assert!(frame.iter().skip(3).step_by(4).any(|&a| a > 120));
                }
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
