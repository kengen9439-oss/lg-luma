//! B1. Preserve the renderer's measured lines, fallback faces and kerning.
//! Work in physical coordinates until the last step, when we cut the HD OSD.
use super::{Draw, Rect, Renderer, physical_font_size};
use crate::freetype::RasterGlyph;
use std::time::{Duration, Instant};

pub(crate) struct Glyph {
    pub x: usize,
    pub y: usize,
    pub bitmap: RasterGlyph,
    pub inverted: bool,
}
#[derive(Clone)]
pub(crate) struct Cut {
    pub index: usize,
    pub rect: [i32; 4],
    pub inverted: bool,
    pub strength: f32,
    openings: std::sync::Arc<[[i32; 4]]>,
}
pub(crate) struct Plan {
    pub letters: Vec<Glyph>,
    pub cuts: Vec<Cut>,
}

impl Renderer {
    pub(crate) fn text_plan(&mut self, commands: &[Draw]) -> Option<Plan> {
        if self.stats.viewport.width != 1920 || self.stats.viewport.height != 1080 {
            return None;
        }
        let mut bits = 0;
        // SAFETY: invoked on the render thread while the window is current.
        unsafe { gl::GetIntegerv(0x0D55, &mut bits) }; // GL_ALPHA_BITS
        if bits < 8 {
            return None;
        }
        let mut plan = Plan {
            letters: Vec::new(),
            cuts: Vec::new(),
        };
        let (mut clip, mut fade) = (None, false);
        let started = Instant::now();
        for (i, item) in commands.iter().enumerate() {
            match item {
                Draw::Clip(r) => clip = *r,
                Draw::EdgeFade(f) => fade = f.is_some(),
                Draw::Text(text, rect, style, color, centered) if !fade => {
                    if started.elapsed() >= Duration::from_millis(12) || plan.letters.len() >= 320 {
                        break;
                    }
                    // Use near-neutral ink only. Leave dimmed, colored,
                    // clipped and transient labels with the normal renderer.
                    let low = color[0].min(color[1]).min(color[2]);
                    let high = color[0].max(color[1]).max(color[2]);
                    let inverted = high <= 0.30;
                    if (!inverted && low < 0.54) || high - low > 0.20 || color[3] < 0.50 {
                        continue;
                    }
                    let size = physical_font_size(style.size, 1., self.stats.font_size_snapping);
                    if !(13.0..=96.0).contains(&size) {
                        continue;
                    }
                    let key = self.text_key(text, *rect, *style, *centered, size);
                    let Some(run) = self.text_runs.get(&key) else {
                        continue;
                    };
                    if run.missing_glyphs != 0 || run.failures != 0 || run.placed.len() > 120 {
                        continue;
                    }
                    let strength = if inverted {
                        ((0.84 - high) * color[3] / 0.70).clamp(0., 1.)
                    } else {
                        (low * color[3] - 0.10).clamp(0.15, 0.90) / 0.90
                    };
                    let mut next = Vec::new();
                    let mut bounds = [3840, 2160, 0, 0];
                    for &(ch, x, base, font) in &run.placed {
                        if ch.is_whitespace() {
                            continue;
                        }
                        let Some(bitmap) = self
                            .fonts
                            .get_mut(&font)
                            .and_then(|f| f.rasterize_bitmap(ch, (2. * size).round() as u32))
                        else {
                            next.clear();
                            break;
                        };
                        if bitmap.width == 0 || bitmap.height == 0 {
                            continue;
                        }
                        let x = ((rect.x.round() + x) * 2.).round() as i32 + bitmap.left;
                        let y = ((rect.y.round() + base) * 2.).round() as i32 - bitmap.top;
                        let r = x + bitmap.width as i32;
                        let b = y + bitmap.height as i32;
                        if x < 4
                            || y < 4
                            || r > 3836
                            || b > 2156
                            || clip.is_some_and(|c: Rect| {
                                x < (c.x * 2.) as i32
                                    || y < (c.y * 2.) as i32
                                    || r > ((c.x + c.w) * 2.) as i32
                                    || b > ((c.y + c.h) * 2.) as i32
                            })
                        {
                            next.clear();
                            break;
                        }
                        bounds = [
                            bounds[0].min(x),
                            bounds[1].min(y),
                            bounds[2].max(r),
                            bounds[3].max(b),
                        ];
                        next.push(Glyph {
                            x: x as usize,
                            y: y as usize,
                            bitmap,
                            inverted,
                        });
                    }
                    if next.is_empty() {
                        continue;
                    }
                    let [l, t, r, b] = bounds;
                    let (left, top) = ((l / 2 - 8).max(0), (t / 2 - 6).max(0));
                    let (right, bottom) =
                        (((r + 1) / 2 + 8).min(1920), ((b + 1) / 2 + 6).min(1080));
                    // Only invert inside Luma's opaque pale focus glass. A
                    // custom/composited background must keep its own text.
                    if inverted
                        && !commands[..i].iter().rev().any(|draw| {
                            matches!(draw, Draw::Glass(bg,_,c)
                            if c[3]==1. && (c[0]*255.).round()==229. && (c[1]*255.).round()==235.
                            && (c[2]*255.).round()==240. && bg.x+3. <= left as f32
                            && bg.y+2. <= top as f32 && bg.x+bg.w-3. >= right as f32
                            && bg.y+bg.h-2. >= bottom as f32)
                        })
                    {
                        continue;
                    }
                    let rect = [left, 1080 - bottom, right - left, bottom - top];
                    // Allow for panel pixel shift without leaking white into
                    // the holes for a neighbouring dark-backed label.
                    if plan.cuts.iter().any(|c| {
                        let [x, y, w, h] = c.rect;
                        c.inverted != inverted
                            && x < right + 8
                            && x + w > left - 8
                            && y < 1080 - top + 6
                            && y + h > 1080 - bottom - 6
                    }) {
                        continue;
                    }
                    plan.cuts.push(Cut {
                        index: i,
                        rect,
                        inverted,
                        strength,
                        openings: if inverted {
                            std::sync::Arc::from([rect])
                        } else {
                            crate::text_rendering::ink_openings(
                                next.iter().map(|g| {
                                    (
                                        g.x,
                                        g.y,
                                        g.bitmap.width as usize,
                                        g.bitmap.coverage.as_slice(),
                                    )
                                }),
                                rect,
                            )
                        },
                    });
                    plan.letters.append(&mut next);
                }
                _ => {}
            }
        }
        if plan.cuts.is_empty() {
            None
        } else {
            Some(plan)
        }
    }

    pub(crate) fn render_text_surface(&mut self, commands: &[Draw], cuts: &[Cut]) {
        let mut next = cuts.iter().peekable();
        let base: Vec<_> = commands
            .iter()
            .enumerate()
            .filter_map(|(index, cmd)| {
                if next.peek().is_some_and(|c| c.index == index) {
                    next.next();
                    None
                } else {
                    Some(cmd.clone())
                }
            })
            .collect();
        self.render(&base, 1920, 1080, None);
        // Premultiplied OSD. Keep all RGB background detail, lowering only
        // the coverage where the photo plane will supply the missing ink.
        // SAFETY: a complete redraw on the SDL GL thread, restoring masks.
        unsafe {
            gl::Enable(gl::SCISSOR_TEST);
            for cut in cuts {
                let strength = cut.strength;
                if cut.inverted {
                    // B1 composited white measures (255,255,249); the
                    // stationary focus pill is (214..215,219,223..224).
                    gl::ColorMask(gl::TRUE, gl::TRUE, gl::TRUE, gl::TRUE);
                    let span = 0.70 * strength;
                    gl::ClearColor(
                        214. / 255. - span,
                        219. / 255. - span,
                        (224. - 249. * span) / 255.,
                        1. - span,
                    );
                } else {
                    gl::ColorMask(gl::FALSE, gl::FALSE, gl::FALSE, gl::TRUE);
                    // Keep label opacity in the compositor. The scaled
                    // glyph mask can then have truly solid stroke interiors.
                    gl::ClearColor(0., 0., 0., 1. - 0.90 * strength);
                }
                for &[x, y, w, h] in cut.openings.iter() {
                    gl::Scissor(x, y, w, h);
                    gl::Clear(gl::COLOR_BUFFER_BIT);
                }
            }
            gl::ColorMask(gl::TRUE, gl::TRUE, gl::TRUE, gl::TRUE);
            gl::Disable(gl::SCISSOR_TEST);
        }
    }
}
