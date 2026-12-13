//! Run with cargo run --release -p beacon-render --example glyph_cache.
//! Measures CPU work for already cached glyphs, without GPU submission.
use beacon_render::{Fonts, Glyphs};
use std::{hint::black_box, time::Instant};

fn main() {
    let mut glyphs = Glyphs::new(16.0, Fonts::platform_default());
    let mut out = Vec::with_capacity(8192);
    for sample in ["Beacon build 123 - ok!", "Powershell ── ✓ 日本語"] {
        let cells: Vec<_> = sample.char_indices().map(|(i, c)| &sample[i..i + c.len_utf8()]).collect();
        let mut times = Vec::new();
        for pass in 0..8 {
            let start = Instant::now();
            for row in 0..20000 {
                out.clear();
                for (col, text) in cells.iter().enumerate() {
                    glyphs.push(black_box(text), row % 8 == 0, false, col as f32 * 9.0, 0.0, [1.0; 4], &mut out);
                }
                black_box(&out);
            }
            if pass > 0 {
                times.push(start.elapsed().as_nanos() as f64 / (20000 * cells.len()) as f64);
            }
        }
        times.sort_by(f64::total_cmp);
        println!("{sample}  {:.1} ns per cell (median of 7)", times[3]);
    }
}
