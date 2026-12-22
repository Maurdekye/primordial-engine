//! A debug graph's frame (the 12-21 two-player test, points 17, 18 and 20): the graph's own caption directly above
//! it, wrapped onto as many lines as it needs instead of cut, and its scales: numbers down the left side at the heights
//! the caller names, with faint rules across the plot, and labels along the bottom with tick marks. pe-app's re-sim
//! display (`resimview`) draws the graph's pixels; this draws the text around them, which raw pixels can't carry.
//!
//! - **One image per frame spec**, made by [`frame`] and kept by the caller while the spec is equal: the numbers change
//!   only when a graph's top does, so the text isn't redrawn every graph redraw.
//! - **The plot** is the rectangle the caller draws the graph's own overlay into ([`Framed::plot`], in 0-1 of the
//!   frame's width and height from its top left). The graph's background is translucent, so the rules show through.

use std::sync::Arc;

use crate::labels::text_width;
use crate::menu::{CHALK, Canvas, GOLD, VEIL};
use crate::scene::OverlayImage;

/// The frame's width in pixels, a menu panel's, so its text is as large as the panel's beside it; and its margins.
pub const WIDTH_PX: u32 = 480;
const MARGIN_PX: u32 = 12;
/// A caption line's height and text size (the menu's lines').
const LINE_PX: u32 = 32;
const TEXT_PX: f32 = 24.0;
/// The left gutter (the side's numbers), the bottom one (the labels along) and the space over the plot.
const SIDE_PX: u32 = 68;
const ALONG_PX: u32 = 30;
const OVER_PX: u32 = 12;
const SCALE_TEXT_PX: f32 = 20.0;
/// The room the canvas leaves at each side of a text in its box.
const PAD_PX: u32 = 11;

/// What a frame shows ([`frame`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphFrame {
    /// The caption, one entry per sentence or item; each is wrapped to the frame's width.
    pub caption: Vec<String>,
    /// The side's numbers: each at a height from 0 (the plot's bottom) to 1 (its top), with a faint rule across.
    pub side: Vec<(f64, String)>,
    /// The labels along the bottom: each at a place from 0 (the plot's left) to 1 (its right), with a tick mark.
    pub along: Vec<(f64, String)>,
    /// The plot's height over its width (the graph image's).
    pub aspect: f64,
}

/// A drawn frame: its image, and where the graph goes in it.
#[derive(Clone, Debug)]
pub struct Framed {
    pub image: Arc<OverlayImage>,
    /// The plot, `[left, top, right, bottom]` in 0-1 of the image's width and height.
    pub plot: [f64; 4],
}

/// `text` broken at spaces into lines no wider than `max` pixels at `px`; a single word wider than that stays whole
/// on its line (the canvas shrinks it to fit).
pub fn wrap(text: &str, px: f32, max: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let tried = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if line.is_empty() || text_width(&tried, px) <= max {
            line = tried;
        } else {
            lines.push(std::mem::replace(&mut line, word.to_string()));
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// The frame for `spec`.
pub fn frame(spec: &GraphFrame) -> Framed {
    let w = WIDTH_PX;
    let text_max = (w - 2 * MARGIN_PX) as f32 - 2.0 * 10.0;
    let lines: Vec<String> = spec.caption.iter().flat_map(|c| wrap(c, TEXT_PX, text_max)).collect();
    let caption_h = lines.len() as u32 * LINE_PX;
    let plot_w = w - MARGIN_PX - SIDE_PX - MARGIN_PX;
    let plot_h = ((f64::from(plot_w) * spec.aspect.max(0.05)).round() as u32).max(8);
    let top = MARGIN_PX + caption_h + OVER_PX;
    let left = MARGIN_PX + SIDE_PX;
    let bottom = top + plot_h;
    let h = bottom + ALONG_PX + MARGIN_PX;
    let mut c = Canvas::new([w, h]);
    c.fill([0, 0, w, h], VEIL.0, VEIL.1);
    for (i, l) in lines.iter().enumerate() {
        let y = MARGIN_PX + i as u32 * LINE_PX;
        c.text_left([MARGIN_PX, y, w - MARGIN_PX, y + LINE_PX], l, TEXT_PX, CHALK);
    }
    // The side: a number right of the gutter's edge at each height, a short tick, and a faint rule across the plot.
    for (at, label) in &spec.side {
        let y = bottom - ((at.clamp(0.0, 1.0) * f64::from(plot_h)).round() as u32).min(plot_h);
        let y = y.min(bottom - 1);
        c.fill([left - 6, y, left, y + 1], GOLD, 0.9);
        c.fill([left, y, left + plot_w, y + 1], CHALK, 0.22);
        let half = ALONG_PX / 2;
        let tw = text_width(label, SCALE_TEXT_PX).ceil() as u32 + 2 * PAD_PX;
        let edge = left - 8;
        c.text_left([edge.saturating_sub(tw), y.saturating_sub(half), edge, y + half], label, SCALE_TEXT_PX, CHALK);
    }
    // Along the bottom: a tick under the plot at each place, its label centred under it.
    c.fill([left, bottom, left + plot_w, bottom + 1], GOLD, 0.6);
    for ((at, label), [x0, x1]) in spec.along.iter().zip(along_spans(spec)) {
        let x = left + ((at.clamp(0.0, 1.0) * f64::from(plot_w)).round() as u32).min(plot_w - 1);
        c.fill([x, bottom, x + 1, bottom + 6], GOLD, 0.9);
        c.text_centred([x0 - PAD_PX, bottom + 6, x1 + PAD_PX, bottom + ALONG_PX], label, SCALE_TEXT_PX, CHALK);
    }
    let (fw, fh) = (f64::from(w), f64::from(h));
    Framed {
        image: Arc::new(c.image()),
        plot: [f64::from(left) / fw, f64::from(top) / fh, f64::from(left + plot_w) / fw, f64::from(bottom) / fh],
    }
}

/// Each label along the bottom as `[left, right]` in the frame's pixels: centred on its place, moved in where that would
/// leave the plot. The caller picks labels that don't run into each other.
pub fn along_spans(spec: &GraphFrame) -> Vec<[u32; 2]> {
    let (left, right) = (MARGIN_PX + SIDE_PX, WIDTH_PX - MARGIN_PX);
    let span = |(at, label): &(f64, String)| {
        let tw = (text_width(label, SCALE_TEXT_PX).ceil() as u32).min(right - left);
        let x = left + (at.clamp(0.0, 1.0) * f64::from(right - left)).round() as u32;
        let x0 = x.saturating_sub(tw / 2).clamp(left, right - tw);
        [x0, x0 + tw]
    };
    spec.along.iter().map(span).collect()
}

/// The least round number at or over `v` (1, 2, 4, 6 or 8 times a power of ten; at least 1): a graph's top, so its scale
/// reads easily and changes only when the graph outgrows it, not with every new highest value.
pub fn round_top(v: f64) -> f64 {
    let mut ten = 1.0;
    while ten < 1e12 {
        if let Some(k) = [1.0, 2.0, 4.0, 6.0, 8.0].into_iter().find(|k| k * ten >= v) {
            return k * ten;
        }
        ten *= 10.0;
    }
    ten
}

/// The side's numbers for a graph from 0 to `top`: 0, half and the top. The caption names the unit.
pub fn side_scale(top: f64) -> Vec<(f64, String)> {
    vec![(0.0, "0".into()), (0.5, format!("{}", top / 2.0)), (1.0, format!("{top}"))]
}

// `audit_rendered_text` exists only in debug builds.
#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use crate::menu::audit_rendered_text;

    fn spec() -> GraphFrame {
        GraphFrame {
            caption: vec![
                "Rollback state, frames behind the present (top 11)".into(),
                "Dark pink main thread, dark violet second thread, brighter with more bodies; cyan: a late stamp"
                    .into(),
            ],
            side: side_scale(1000.0),
            along: vec![
                (0.0, "-240 (12.3 s)".into()),
                (0.5, "-120 ticks".into()),
                (0.75, "-60".into()),
                (1.0, "now".into()),
            ],
            aspect: 60.0 / 240.0,
        }
    }

    /// (Point 18) A caption longer than a line is wrapped, never cut: every word is drawn whole, nothing ends in "…".
    #[test]
    fn a_long_caption_is_wrapped_onto_lines_and_never_cut() {
        let (_, text) = audit_rendered_text(|| frame(&spec()));
        assert!(text.iter().all(|t| !t.shown.contains('…')), "{text:?}");
        let shown: Vec<&str> = text.iter().map(|t| t.shown.as_str()).collect();
        let caption = spec().caption;
        let words: Vec<&str> = caption.iter().flat_map(|c| c.split_whitespace()).collect::<Vec<_>>();
        let drawn: Vec<&str> = shown.iter().flat_map(|l| l.split_whitespace()).collect();
        for w in &words {
            assert!(drawn.contains(w), "{w} drawn: {shown:?}");
        }
        assert!(
            shown.len() > spec().caption.len() + spec().side.len() + spec().along.len(),
            "the second caption took more than one line: {shown:?}"
        );
        assert!(text.iter().all(|t| !t.outside_box), "{text:?}");
    }

    /// (Point 20) The side carries 0, half and the top with the unit; the bottom its labels; and the plot sits under the
    /// caption, right of the side's numbers, with the graph's shape.
    #[test]
    fn the_frame_shows_its_scales_and_leaves_the_plot_for_the_graph() {
        let (f, text) = audit_rendered_text(|| frame(&spec()));
        let shown: Vec<&str> = text.iter().map(|t| t.shown.as_str()).collect();
        for s in ["0", "500", "1000", "-240 (12.3 s)", "-120 ticks", "-60", "now"] {
            assert!(shown.contains(&s), "{s}: {shown:?}");
        }
        for pair in along_spans(&spec()).windows(2) {
            assert!(pair[0][1] + 6 <= pair[1][0], "labels along the bottom run into each other: {pair:?}");
        }
        let [l, t, r, b] = f.plot;
        assert!(l > 0.05 && r < 1.0 && t > 0.2 && b < 1.0, "{:?}", f.plot);
        let (w, h) = (f64::from(f.image.width), f64::from(f.image.height));
        let aspect = (b - t) * h / ((r - l) * w);
        assert!((aspect - 0.25).abs() < 0.01, "{aspect}");
    }

    #[test]
    fn a_top_is_the_next_round_number() {
        for (v, top) in
            [(0.0, 1.0), (1.0, 1.0), (7.9, 8.0), (8.0, 8.0), (8.1, 10.0), (12.5, 20.0), (25.0, 40.0), (101.0, 200.0)]
        {
            assert_eq!(round_top(v), top, "{v}");
        }
        assert_eq!(side_scale(1.0)[1].1, "0.5");
    }

    #[test]
    fn wrap_breaks_at_spaces_within_the_width() {
        let lines = wrap("one two three four five six seven", 20.0, 120.0);
        assert!(lines.len() > 1, "{lines:?}");
        assert!(lines.iter().all(|l| text_width(l, 20.0) <= 120.0 || !l.contains(' ')), "{lines:?}");
        assert_eq!(lines.join(" "), "one two three four five six seven");
        assert!(wrap("", 20.0, 100.0).is_empty());
    }
}
