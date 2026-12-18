//! B1. Preserve the renderer's measured lines, fallback faces and kerning.
//! Work in physical coordinates until the last step, when we cut the HD OSD.
use super::{Draw, Renderer, Rect, physical_font_size};
use crate::freetype::RasterGlyph;
use std::time::{Instant, Duration};

pub(crate) struct Glyph {
    pub x: usize,
    pub y: usize,
    pub bitmap: RasterGlyph,
    pub level: u8,
}
pub(crate) struct Plan {
    pub letters: Vec<Glyph>,
    pub cuts: Vec<(usize, [i32; 4])>,
}

impl Renderer {
    pub(crate) fn text_plan(&mut self, commands: &[Draw]) -> Option<Plan> {
        if self.stats.viewport.width != 1920 || self.stats.viewport.height != 1080 {
            return None;
        }
        let mut bits = 0;
        // SAFETY: invoked on the render thread while the window is current.
        unsafe { gl::GetIntegerv(0x0D55, &mut bits) }; // GL_ALPHA_BITS
        if bits < 8 { return None; }
        let mut plan = Plan { letters: Vec::new(), cuts: Vec::new() };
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
                    // Only positive, near-neutral ink. Leave dimmed, colored,
                    // clipped and transient labels with the normal renderer.
                    let low = color[0].min(color[1]).min(color[2]);
                    let high = color[0].max(color[1]).max(color[2]);
                    if low < 0.54 || high-low > 0.20 || color[3] < 0.50 { continue; }
                    let size = physical_font_size(style.size, 1., self.stats.font_size_snapping);
                    if !(13.0..=90.0).contains(&size) { continue; }
                    let key = self.text_key(text, *rect, *style, *centered, size);
                    let Some(run) = self.text_runs.get(&key) else { continue };
                    if run.missing_glyphs != 0 || run.failures != 0 || run.placed.len() > 120 { continue; }
                    let level = ((low * color[3] - 0.10).clamp(0.15,0.90) * (255. / 0.90)) as u8;
                    let mut next = Vec::new();
                    let mut bounds = [3840, 2160, 0, 0];
                    for &(ch, x, base, font) in &run.placed {
                        if ch.is_whitespace() { continue; }
                        let Some(bitmap) = self.fonts.get_mut(&font)
                            .and_then(|f| f.rasterize_bitmap(ch, (2.*size).round() as u32)) else {
                            next.clear();
                            break;
                        };
                        if bitmap.width == 0 || bitmap.height == 0 { continue; }
                        let x = ((rect.x.round() + x)*2.).round() as i32 + bitmap.left;
                        let y = ((rect.y.round() + base)*2.).round() as i32 - bitmap.top;
                        let r = x + bitmap.width as i32;
                        let b = y + bitmap.height as i32;
                        if x < 4 || y < 4 || r > 3836 || b > 2156 ||
                            clip.is_some_and(|c: Rect| x < (c.x*2.) as i32 || y < (c.y*2.) as i32
                                || r > ((c.x+c.w)*2.) as i32 || b > ((c.y+c.h)*2.) as i32)
                        {
                            next.clear();
                            break;
                        }
                        bounds = [bounds[0].min(x), bounds[1].min(y), bounds[2].max(r), bounds[3].max(b)];
                        next.push(Glyph { x:x as usize, y:y as usize, bitmap, level });
                    }
                    if next.is_empty() { continue; }
                    let [l,t,r,b] = bounds;
                    let (left, top) = ((l/2-8).max(0), (t/2-6).max(0));
                    let (right, bottom) = (((r+1)/2+8).min(1920), ((b+1)/2+6).min(1080));
                    plan.cuts.push((i, [left, 1080-bottom, right-left, bottom-top]));
                    plan.letters.append(&mut next);
                }
                _ => {}
            }
        }
        if plan.cuts.is_empty() { None } else { Some(plan) }
    }

    pub(crate) fn render_text_surface(&mut self, commands: &[Draw], cuts: &[(usize, [i32;4])]) {
        let mut next = cuts.iter().peekable();
        let base: Vec<_> = commands.iter().enumerate().filter_map(|(index, cmd)| {
            if next.peek().is_some_and(|c| c.0 == index) { next.next(); None }
            else { Some(cmd.clone()) }
        }).collect();
        self.render(&base, 1920, 1080, None);
        // Premultiplied OSD. Keep all RGB background detail, lowering only
        // the coverage where the photo plane will supply the missing ink.
        // SAFETY: a complete redraw on the SDL GL thread, restoring masks.
        unsafe {
            gl::Enable(gl::SCISSOR_TEST);
            gl::ColorMask(gl::FALSE, gl::FALSE, gl::FALSE, gl::TRUE);
            gl::ClearColor(0.,0.,0.,0.10);
            for &(_, [x,y,w,h]) in cuts {
                gl::Scissor(x,y,w,h);
                gl::Clear(gl::COLOR_BUFFER_BIT);
            }
            gl::ColorMask(gl::TRUE,gl::TRUE,gl::TRUE,gl::TRUE);
            gl::Disable(gl::SCISSOR_TEST);
        }
    }
}
