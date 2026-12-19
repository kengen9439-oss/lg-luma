//! Persisted text rendering and startup-only GL configuration. MSAA needs a new SDL window.
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TextRendering {
    #[default]
    Msaa,
    Analytic,
}

impl TextRendering {
    pub const ALL: [Self; 2] = [Self::Msaa, Self::Analytic];

    pub fn index(self) -> usize {
        match self {
            Self::Msaa => 0,
            Self::Analytic => 1,
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Msaa => "textRenderingMsaa",
            Self::Analytic => "textRenderingAnalytic",
        }
    }
}

pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<TextRendering, D::Error> {
    Ok(
        match serde_json::Value::deserialize(deserializer)?.as_str() {
            Some("analytic") => TextRendering::Analytic,
            _ => TextRendering::Msaa,
        },
    )
}

#[derive(Debug, Serialize)]
pub struct Configuration {
    pub mode: TextRendering,
    #[serde(skip)]
    pub sample_counts: &'static [u8],
    pub embolden: f32,
}

impl Configuration {
    /// Environment overrides retain their diagnostic role, ahead of the saved preference.
    pub fn new(preference: TextRendering, msaa: Option<&str>, embolden: Option<&str>) -> Self {
        let mode = match msaa {
            Some("4") => TextRendering::Msaa,
            Some("0") => TextRendering::Analytic,
            _ => preference,
        };
        let (sample_counts, default_embolden): (&'static [u8], f32) = match mode {
            TextRendering::Msaa => (&[4, 2, 0], 0.25),
            TextRendering::Analytic => (&[0], 0.25),
        };
        Self {
            mode,
            sample_counts,
            embolden: embolden
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|strength| strength.is_finite())
                .unwrap_or(default_embolden),
        }
    }
}

/// Render a glyph at physical pixel density, retaining the logical layout.
/// Fractional viewports use the existing outline fallback.
#[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
pub fn bitmap_size(size: f32, scale: f32) -> Option<u32> {
    let pixels = size * scale;
    ((scale == 1. || scale == 2.) && pixels >= 1. && pixels.fract() == 0.).then_some(pixels as u32)
}

/// Gentle, symmetric contrast for small grayscale masks. Preserve the
/// stroke midpoint and leave full coverage and transparent pixels exact.
#[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
pub fn edge_contrast(alpha: u8) -> u8 {
    let x = i32::from(alpha);
    (x + x * (255 - x) * (2 * x - 255) / (2 * 255 * 255)) as u8
}

#[cfg(any(test, all(feature = "webos", target_os = "linux", target_arch = "arm")))]
// The B1's photo path ignores PNG alpha. Open the foreground only near
// actual ink. A one-cell margin covers the independent OLED pixel shift.
// Coalesce vertical runs as well as horizontal ones to bound GL calls.
pub fn ink_openings<'a>(
    glyphs: impl Iterator<Item = (usize, usize, usize, &'a [u8])>,
    bounds: [i32; 4],
) -> std::sync::Arc<[[i32; 4]]> {
    const CELL: usize = 3;
    let [left, bottom, w, h] = bounds;
    let top = 1080 - bottom - h;
    let cols = (w as usize).div_ceil(CELL);
    let rows = (h as usize).div_ceil(CELL);
    let mut grid = vec![false; rows * cols];
    for (gx, gy, width, coverage) in glyphs {
        for (y, scan) in coverage.chunks_exact(width).enumerate() {
            let row = ((gy + y) / 2 - top as usize) / CELL;
            let mut last = usize::MAX;
            for (x, value) in scan.iter().enumerate() {
                if *value == 0 {
                    continue;
                }
                let col = ((gx + x) / 2 - left as usize) / CELL;
                if col == last {
                    continue;
                }
                last = col;
                let start = col.saturating_sub(1);
                let end = (col + 2).min(cols);
                for line in row.saturating_sub(1)..(row + 2).min(rows) {
                    grid[line * cols + start..line * cols + end].fill(true);
                }
            }
        }
    }
    let mut openings: Vec<[i32; 4]> = Vec::new();
    let mut previous: Vec<usize> = Vec::new();
    for (row, scan) in grid.chunks_exact(cols).enumerate() {
        let mut next = Vec::new();
        let y = (row * CELL) as i32;
        let height = (CELL as i32).min(h - y);
        let mut col = 0;
        while col < cols {
            if !scan[col] {
                col += 1;
                continue;
            }
            let start = col;
            while col < cols && scan[col] {
                col += 1;
            }
            let x = left + (start * CELL) as i32;
            let width = left + w.min((col * CELL) as i32) - x;
            let index = if let Some(&i) = previous
                .iter()
                .find(|&&i| openings[i][0] == x && openings[i][2] == width)
            {
                openings[i][1] -= height;
                openings[i][3] += height;
                i
            } else {
                openings.push([x, 1080 - top - y - height, width, height]);
                openings.len() - 1
            };
            next.push(index);
        }
        previous = next;
    }
    openings.into()
}

#[cfg(test)]
mod tests {
    #[test]
    fn uhd_apertures_leave_wallpaper_between_glyphs_and_cover_panel_shift() {
        let pixels = [0u8, 255, 0, 0];
        let glyphs = [
            (50, 40, 2, pixels.as_slice()),
            (130, 40, 2, pixels.as_slice()),
        ];
        let cuts = super::ink_openings(glyphs.into_iter(), [10, 1040, 72, 30]);
        let count = |x: i32, y: i32| {
            cuts.iter()
                .filter(|&&[l, b, w, h]| x >= l && x < l + w && 1079 - y >= b && 1079 - y < b + h)
                .count()
        };
        for x in [25, 65] {
            for dx in -3..=3 {
                for dy in -3..=3 {
                    assert_eq!(count(x + dx, 20 + dy), 1);
                }
            }
        }
        for point in [(45, 20), (10, 10), (81, 39), (65, 36)] {
            assert_eq!(count(point.0, point.1), 0);
        }
        assert!(
            cuts.iter()
                .all(|&[x, y, w, h]| x >= 10 && y >= 1040 && x + w <= 82 && y + h <= 1070)
        );
    }

    #[test]
    fn mask_contrast_keeps_fine_strokes_and_monotonic_edges() {
        assert_eq!(super::edge_contrast(0), 0);
        assert_eq!(super::edge_contrast(128), 128);
        assert!(super::edge_contrast(200) > 200);
        for n in 0..255u8 {
            let v = super::edge_contrast(n);
            assert!(v <= super::edge_contrast(n + 1));
            assert_eq!(v, 255 - super::edge_contrast(255 - n));
            assert!(v.abs_diff(n) <= 13);
        }
    }

    #[test]
    fn native_bitmap_density_preserves_half_steps() {
        assert_eq!(super::bitmap_size(21., 1.), Some(21));
        assert_eq!(super::bitmap_size(21.5, 2.), Some(43));
        assert_eq!(super::bitmap_size(21.5, 1.), None);
        assert_eq!(super::bitmap_size(20., 1.5), None);
    }

    use super::*;

    #[test]
    fn default_modes_embolden_small_text_for_tv_scale_up() {
        let config = Configuration::new(TextRendering::default(), None, None);
        assert_eq!(config.sample_counts, &[4, 2, 0]);
        assert_eq!(config.embolden, 0.25);
        let analytic = Configuration::new(TextRendering::Analytic, None, None);
        assert_eq!(analytic.sample_counts, &[0]);
        assert_eq!(analytic.embolden, 0.25);
    }

    #[test]
    fn environment_overrides_take_precedence_over_both_saved_modes() {
        for preference in TextRendering::ALL {
            let msaa = Configuration::new(preference, Some("4"), None);
            assert_eq!(msaa.sample_counts, &[4, 2, 0]);
            assert_eq!(msaa.embolden, 0.25);
            let analytic = Configuration::new(preference, Some("0"), Some("0.4"));
            assert_eq!(analytic.sample_counts, &[0]);
            assert_eq!(analytic.embolden, 0.4);
        }
        let invalid = Configuration::new(TextRendering::Analytic, Some("invalid"), Some("NaN"));
        assert_eq!(invalid.sample_counts, &[0]);
        assert_eq!(invalid.embolden, 0.25);
    }
}
