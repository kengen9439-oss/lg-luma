//! Private, idle text surface for a foreground Home. Never disconnect a
//! source that we did not open or switch over an existing TV input.
#[path = "luna-window.rs"]
mod native;
use super::{Connection, Error, LSCall, Reply, g_main_context_iteration, receive};
use native::Export;
use serde_json::{Value, json};
use std::{
    ffi::CString,
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    thread,
    time::{Duration, Instant},
};

// Enable only for a verified B1 with its own native Home integration.
const ENABLED: &str = "/var/lib/luma-home/b1-uhd-text";
const WAIT: Duration = Duration::from_millis(1250);
const PHOTO: &str = "luna://com.webos.service.photorenderer/";

fn call(uri: &str, params: &Value) -> Result<Value, String> {
    let v = super::call_with_timeout(uri, params, WAIT).map_err(|_| "no reply")?;
    if v["returnValue"] == true {
        Ok(v)
    } else {
        Err(format!("refused {}", v["errorCode"].as_i64().unwrap_or(-1)))
    }
}

fn idle(id: &str) -> Result<Value, String> {
    let active = call(
        "luna://com.webos.applicationManager/getForegroundAppInfo",
        &json!({}),
    )
    .map_err(|e| format!("foreground {e}"))?;
    if active["appId"] != id {
        return Err("not foreground".into());
    }
    let power = call(
        "luna://com.webos.service.tvpower/power/getPowerState",
        &json!({}),
    )
    .map_err(|e| format!("power {e}"))?;
    if power["state"] != "Active" {
        return Err("asleep".into());
    }
    call("luna://com.webos.service.videooutput/getStatus", &json!({}))
        .map_err(|e| format!("output {e}"))
}

fn available(status: &Value) -> bool {
    status["video"].as_array().is_some_and(|sinks| {
        sinks.iter().any(|o| o["sink"] == "MAIN") && sinks.iter().all(|o| o["connected"] == false)
    })
}

fn registered(conn: &mut Connection, session: &Value) -> Result<(), String> {
    let uri = CString::new(format!("{PHOTO}subscribe")).unwrap();
    let payload =
        CString::new(json!({"pipelineID": session, "subscribe": true}).to_string()).unwrap();
    let mut reply = Box::<Reply>::default();
    let data = std::ptr::from_mut(reply.as_mut()).cast();
    // The open call has completed. This subscription is the last call made
    // on this connection. Connection::drop unregisters before freeing reply.
    conn.reply = Some(reply);
    let mut token = 0;
    let mut error = Error::new();
    // SAFETY: handle and stable heap slot outlive all local GLib iterations.
    if !unsafe {
        LSCall(
            conn.handle,
            uri.as_ptr(),
            payload.as_ptr(),
            receive,
            data,
            &mut token,
            &mut error,
        )
    } {
        return Err("subscribe refused".into());
    }
    let end = Instant::now() + WAIT;
    while Instant::now() < end {
        // SAFETY: only this thread dispatches the connection.
        unsafe { g_main_context_iteration(conn.context, 0) };
        if let Some(result) = conn.reply.as_mut().and_then(|r| r.result.take()) {
            let v = result.map_err(|_| "status unavailable")?;
            match v["status"].as_str() {
                Some("registered") | Some("playing") => return Ok(()),
                Some("about to destroy") => return Err("window rejected".into()),
                _ if v["returnValue"] == false => return Err("subscribe unavailable".into()),
                _ => {}
            }
        }
        thread::sleep(Duration::from_millis(4));
    }
    Err("registration timed out".into())
}

use crate::renderer::{
    Draw, Renderer,
    uhd::{Cut, Glyph},
};
use image::{
    ExtendedColorType, ImageEncoder,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

const W: usize = 3840;
const H: usize = 2160;

struct Temporary(String);
impl Drop for Temporary {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.0) {
            eprintln!("Luma text: temporary file: {error}");
        }
    }
}

// Coverage at the edges of character strokes is boosted by the B1 photo
// scaler. This matches the measured B1 menu response in textPlaneInk.js.
// The glyph is on a transparent background, including beyond its bounds.
fn edge_ink(mask: &[u8], width: usize, index: usize, inverted: bool, tone: &[u8; 256]) -> u8 {
    let a = mask[index];
    let flat = tone[if inverted { 255 - a } else { a } as usize];
    if a == 0 || a == 255 {
        return flat;
    }
    let x = index % width;
    let horizontal = |dx: usize| {
        let left = if x >= dx { mask[index - dx] } else { 0 };
        let right = if x + dx < width { mask[index + dx] } else { 0 };
        (left, right)
    };
    let solid = |v: u8| {
        if v == 0 || v == 255 {
            v as f32 - 127.5
        } else {
            0.
        }
    };
    let vertical = |v: u8| 0.08 * solid(v) + 0.0325 * (v as f32 - 127.5);
    let top = if index >= width {
        mask[index - width]
    } else {
        0
    };
    let bottom = mask.get(index + width).copied().unwrap_or(0);
    let (l2, r2) = horizontal(2);
    let (l3, r3) = horizontal(3);
    let delta = (a as f32 - 127.5) * 0.115 + vertical(top) + vertical(bottom)
        - 0.0225 * (l2 as f32 + r2 as f32 - 255.)
        + 0.04 * (solid(l3) + solid(r3));
    let edge = if inverted { 97. - delta } else { 97. + delta };
    let weight = a.min(255 - a).min(26) as f32 / 26.;
    (flat as f32 + (edge - flat as f32) * weight).round() as u8
}

fn prepare(glyphs: Vec<Glyph>, cuts: &[Cut]) -> Result<Temporary, String> {
    // Map coverage through the B1's measured SDR photo ramp. One byte per
    // pixel, no CPU copy of the background, icons or displayed video.
    let ramp = [
        0, 0, 0, 0, 0, 15, 33, 53, 71, 88, 106, 125, 143, 161, 181, 196, 208, 218, 227, 232, 236,
        241, 246, 251, 255,
    ];
    let mut tone = [0u8; 256];
    tone[255] = 255;
    let mut j = 5;
    for i in 1..255 {
        while i > ramp[j] {
            j += 1;
        }
        let d = ramp[j] - ramp[j - 1];
        tone[i] = (8 * (j - 1) + (8 * (i - ramp[j - 1]) + d / 2) / d) as u8;
    }
    let mut pixels = vec![0u8; W * H];
    // Paint paper before glyphs. Adjacent pale rows may share margins.
    for c in cuts.iter().filter(|c| c.inverted) {
        let [x, y, w, h] = c.rect;
        let left = (x * 2 - 14).max(0) as usize;
        let right = (((x + w) * 2 + 14) as usize).min(W);
        let top = ((1080 - y - h) * 2 - 10).max(0) as usize;
        let bottom = (((1080 - y) * 2 + 10) as usize).min(H);
        for row in top..bottom {
            pixels[row * W + left..row * W + right].fill(255);
        }
    }
    for g in glyphs {
        let width = g.bitmap.width as usize;
        if width == 0 || g.x + width > W || g.y + g.bitmap.height as usize > H {
            return Err("invalid glyph bounds".into());
        }
        for (y, row) in g.bitmap.coverage.chunks_exact(width).enumerate() {
            let pos = (y + g.y) * W + g.x;
            for (x, (target, &alpha)) in pixels[pos..pos + width].iter_mut().zip(row).enumerate() {
                if alpha == 0 {
                    continue;
                }
                let ink = edge_ink(&g.bitmap.coverage, width, y * width + x, g.inverted, &tone);
                *target = if g.inverted {
                    (*target).min(ink)
                } else {
                    (*target).max(ink)
                };
            }
        }
    }
    // tmpfs, private, no user-selected paths and no overwrite on collision.
    let path = format!("/tmp/luma-uhd-{}.png", std::process::id());
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|_| "cannot open private image")?;
    let temp = Temporary(path);
    let mut out = std::io::BufWriter::new(file);
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::NoFilter)
        .write_image(&pixels, W as u32, H as u32, ExtendedColorType::L8)
        .map_err(|_| "cannot encode text")?;
    out.flush().map_err(|_| "cannot finish text")?;
    Ok(temp)
}

type Status = Result<(), String>;
fn present(
    window: &str,
    glyphs: Vec<Glyph>,
    cuts: &[Cut],
    enabled: &AtomicBool,
    ready: &mpsc::Sender<()>,
) -> Status {
    let id = crate::platform::home_id();
    let active = || enabled.load(Ordering::Acquire);
    if !active() || !available(&idle(id)?) {
        return Err("not idle".into());
    }
    let start = Instant::now();
    let image = prepare(glyphs, cuts)?;
    if !active() || !available(&idle(id)?) {
        return Err("no longer idle".into());
    }
    let mut owner = Connection::open().map_err(|_| "connection refused")?;
    let open = owner
        .request(
            &format!("{PHOTO}open"),
            &json!({"appId": id, "type": "photo", "windowId": window}),
            WAIT,
        )
        .map_err(|_| "open unavailable")?;
    let p = open["pipelineID"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("open refused")?;
    let params = json!({"pipelineID": p});
    let owns = |status: &Value, showing: bool| {
        status["video"].as_array().is_some_and(|sinks| {
            sinks.iter().any(|out| {
                out["sink"] == "MAIN"
                    && out["appId"] == id
                    && out["context"] == p
                    && out["connected"] == true
                    && out["connectedSource"] == "JPEG"
                    && (!showing
                        || (out["muted"] == false
                            && ["sourceInput", "displayOutput"]
                                .iter()
                                .all(|&kind| out[kind]["width"] == W && out[kind]["height"] == H)))
            })
        })
    };
    let drain = |owner: &mut Connection| -> Status {
        for _ in 0..12 {
            // SAFETY: private LS2 context dispatched by the owning thread.
            if unsafe { g_main_context_iteration(owner.context, 0) } == 0 {
                break;
            }
            if let Some(Ok(event)) = owner.reply.as_mut().and_then(|r| r.result.take())
                && event["status"] == "about to destroy"
            {
                return Err("window closed".into());
            }
        }
        Ok(())
    };
    let checked = (|| -> Status {
        registered(&mut owner, &open["pipelineID"])?;
        let before = idle(id)?;
        if !active() || (!available(&before) && !owns(&before, false)) {
            return Err("source changed".into());
        }
        call(&format!("{PHOTO}play"), &params).map_err(|e| format!("play {e}"))?;
        let deadline = Instant::now() + WAIT;
        loop {
            if !active() || Instant::now() > deadline {
                return Err("no output".into());
            }
            drain(&mut owner)?;
            let status = idle(id)?;
            if owns(&status, false) {
                break;
            }
            if !available(&status) {
                return Err("occupied".into());
            }
            thread::sleep(Duration::from_millis(55));
        }
        let file = call(
            &format!("{PHOTO}setFilePath"),
            &json!({"pipelineID":p,"uri": &image.0}),
        )
        .map_err(|e| format!("file {e}"))?;
        let header = &file["sourceInfo"]["header"];
        if header["width"] != W || header["height"] != H || !active() || !owns(&idle(id)?, false) {
            return Err("invalid source".into());
        }
        let draw = super::call_with_timeout(
            &format!("{PHOTO}drawPhoto"),
            &params,
            Duration::from_millis(3200),
        )
        .map_err(|_| "drawing timed out")?;
        drop(image);
        if draw["returnValue"] != true || draw["sinkInfo"]["drawRect"]["sink"]["fullScreen"] != true
        {
            return Err("drawing failed".into());
        }
        call(&format!("{PHOTO}pause"), &params).map_err(|e| format!("pause {e}"))?;
        // The draw reply can precede the actual output switch. A fixed
        // 76 ms delay occasionally left the clock view at HD until the
        // next minute. Wait off-thread, keeping the regular frame visible.
        let deadline = Instant::now() + WAIT;
        loop {
            if !active() || Instant::now() >= deadline {
                return Err("display not ready".into());
            }
            thread::sleep(Duration::from_millis(64));
            drain(&mut owner)?;
            let status = idle(id)?;
            if owns(&status, true) && active() {
                break;
            }
            if !owns(&status, false) && !available(&status) {
                return Err("source changed".into());
            }
        }
        ready.send(()).map_err(|_| "cancelled")?;
        while active() && start.elapsed() < Duration::from_secs(76) {
            for _ in 0..25 {
                if !active() {
                    break;
                }
                thread::sleep(Duration::from_millis(40));
            }
            drain(&mut owner)?;
            if active() && !owns(&idle(id)?, true) {
                return Err("no longer visible".into());
            }
        }
        Ok(())
    })();
    let closed = call(&format!("{PHOTO}close"), &params);
    checked?;
    closed.map(|_| ()).map_err(|_| "close unconfirmed".into())
}

struct Job {
    active: Arc<AtomicBool>,
    ready: mpsc::Receiver<()>,
    cuts: Vec<Cut>,
    visible: bool,
    home: Option<Stationary>,
}

// The favourites strip changes independently of the greeting, weather
// and clock. Keep a frame only if every draw touching the upper part of
// Home is identical, including wallpaper, clipping, colour and position.
struct Stationary {
    bottom: f32,
    draws: Vec<(usize, Draw)>,
}

impl Stationary {
    fn capture(commands: &[Draw], cuts: &[Cut]) -> Option<Self> {
        let bottom = cuts.iter().map(|c| 1080 - c.rect[1]).max()? as f32;
        if bottom > 796. {
            return None;
        }
        let draws = commands
            .iter()
            .enumerate()
            .filter(|(_, item)| crate::damage::bounds(item).is_none_or(|r| r.y <= bottom))
            .map(|(i, item)| (i, item.clone()))
            .collect();
        Some(Self { bottom, draws })
    }
    fn remap(&mut self, commands: &[Draw], cuts: &mut [Cut]) -> bool {
        let mut next = commands
            .iter()
            .enumerate()
            .filter(|(_, item)| crate::damage::bounds(item).is_none_or(|r| r.y <= self.bottom));
        let mut indices = Vec::with_capacity(self.draws.len());
        for (_, old) in &self.draws {
            let Some((index, new)) = next.next() else {
                return false;
            };
            if !crate::damage::same(old, new) {
                return false;
            }
            indices.push(index);
        }
        if next.next().is_some() {
            return false;
        }
        let positions: Option<Vec<_>> = cuts
            .iter()
            .map(|cut| {
                self.draws
                    .binary_search_by_key(&cut.index, |(index, _)| *index)
                    .ok()
            })
            .collect();
        let Some(positions) = positions else {
            return false;
        };
        for (cut, p) in cuts.iter_mut().zip(positions) {
            cut.index = indices[p];
        }
        for ((i, _), next) in self.draws.iter_mut().zip(indices) {
            *i = next;
        }
        true
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
    }
}

pub struct Layer {
    export: Export,
    last: Instant,
    interaction: Instant,
    attempts: u8,
    job: Option<Job>,
}
pub enum Change {
    None,
    Restore,
    Present,
}

impl Layer {
    pub fn new(window: &sdl2::video::Window) -> Option<Self> {
        if !crate::platform::runs_as_lg_home()
            || window.drawable_size() != (1920, 1080)
            || !fs::symlink_metadata(ENABLED).is_ok_and(|m| {
                m.is_file() && m.len() == 0 && m.uid() == 0 && m.mode() & 0o777 == 0o600
            })
        {
            return None;
        }
        let export = match Export::new(window) {
            Ok(surface) => surface,
            Err(message) => {
                eprintln!("Luma text: {message}");
                return None;
            }
        };
        Some(Self {
            export,
            last: Instant::now(),
            interaction: Instant::now(),
            attempts: 0,
            job: None,
        })
    }

    pub fn interact(&mut self) {
        self.interaction = Instant::now();
        if self.job.is_none() {
            self.attempts = 0;
        }
    }

    pub fn can_retain(&self) -> bool {
        self.job.as_ref().is_some_and(|job| {
            job.visible
                && job.home.is_some()
                && job.active.load(Ordering::Acquire)
                && self.last.elapsed() < Duration::from_secs(70)
                && self.interaction.elapsed() < Duration::from_secs(72)
        })
    }

    pub fn retain_home(&mut self, renderer: &mut Renderer, commands: &[Draw]) -> bool {
        let Some(job) = &mut self.job else {
            return false;
        };
        if !matches!(job.ready.try_recv(), Err(mpsc::TryRecvError::Empty))
            || !job
                .home
                .as_mut()
                .is_some_and(|h| h.remap(commands, &mut job.cuts))
        {
            return false;
        }
        renderer.render_text_surface(commands, &job.cuts);
        true
    }

    // A job belongs to precisely one static frame. A queued reply can
    // never affect the next frame, even on a quick app switch and return.
    pub fn tick(
        &mut self,
        eligible: bool,
        dirty: bool,
        home: bool,
        renderer: &mut Renderer,
        commands: &[Draw],
    ) -> Change {
        // A clock tick or a weather refresh is not user activity. Give
        // the output back before the screensaver even if a widget redraws.
        let eligible = eligible && self.interaction.elapsed() < Duration::from_secs(72);
        let mut change = Change::None;
        if dirty || !eligible {
            self.last = Instant::now();
            self.attempts = 0;
        }
        if let Some(job) = &mut self.job {
            if dirty || !eligible || self.last.elapsed() > Duration::from_secs(70) {
                job.active.store(false, Ordering::Release);
                if job.visible {
                    job.visible = false;
                    change = Change::Restore;
                }
            }
            match job.ready.try_recv() {
                Ok(()) if job.active.load(Ordering::Acquire) && !commands.is_empty() => {
                    // Success consumes the retry as well. In particular an
                    // idle timeout must not start a replacement surface.
                    self.attempts = 2;
                    renderer.render_text_surface(commands, &job.cuts);
                    job.visible = true;
                    return Change::Present;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    if job.visible {
                        change = Change::Restore;
                    } else if job.active.load(Ordering::Acquire) && self.attempts == 1 {
                        // At a handoff, a previous app may still be closing
                        // its pipeline. One fresh foreground and idle check
                        // is enough. Never re-open during a cancelled job.
                        self.last = Instant::now();
                    }
                    self.job = None;
                }
                _ => {}
            }
            return change;
        }
        if !eligible
            || dirty
            || self.attempts >= 2
            || commands.is_empty()
            || self.last.elapsed()
                < Duration::from_millis(if self.attempts == 0 { 410 } else { 850 })
        {
            return change;
        }
        let Some(plan) = renderer.text_plan(commands) else {
            self.attempts = 2;
            return change;
        };
        self.attempts += 1;
        let cuts = plan.cuts.clone();
        let (tx, rx) = mpsc::channel();
        let active = Arc::new(AtomicBool::new(true));
        let enabled = active.clone();
        let id = self.export.id().to_owned();
        if let Err(e) = thread::Builder::new()
            .name("home-type".into())
            .spawn(move || {
                if let Err(e) = present(&id, plan.letters, &cuts, &enabled, &tx)
                    && enabled.load(Ordering::Acquire)
                {
                    eprintln!("Luma text: keeping standard labels ({e})");
                }
            })
        {
            self.attempts = 2;
            eprintln!("Luma text: thread: {e}");
        } else {
            self.job = Some(Job {
                home: if home {
                    Stationary::capture(commands, &plan.cuts)
                } else {
                    None
                },
                active,
                ready: rx,
                cuts: plan.cuts,
                visible: false,
            });
        }
        change
    }
}
