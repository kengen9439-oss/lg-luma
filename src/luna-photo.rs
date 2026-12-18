//! Private, idle text surface for a foreground Home. Never disconnect a
//! source that we did not open or switch over an existing TV input.
#[path = "luna-window.rs"]
mod native;
pub use native::Export;
use super::{Connection, Error, LSCall, Reply, g_main_context_iteration, receive};
use serde_json::{Value, json};
use std::{
    ffi::CString,
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    thread,
    time::{Duration, Instant},
};

const DIR: &str = "/tmp/luma-home-text-check";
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
    let active = call("luna://com.webos.applicationManager/getForegroundAppInfo", &json!({}))
        .map_err(|e| format!("foreground {e}"))?;
    if active["appId"] != id {
        return Err("not foreground".into());
    }
    let power = call("luna://com.webos.service.tvpower/power/getPowerState", &json!({}))
        .map_err(|e| format!("power {e}"))?;
    if power["state"] != "Active" {
        return Err("asleep".into());
    }
    call("luna://com.webos.service.videooutput/getStatus", &json!({}))
        .map_err(|e| format!("output {e}"))
}

fn available(status: &Value) -> bool {
    status["video"].as_array().is_some_and(|sinks| {
        sinks.iter().any(|o| o["sink"] == "MAIN")
            && sinks.iter().all(|o| o["connected"] == false)
    })
}

fn registered(conn: &mut Connection, session: &Value) -> Result<(), String> {
    let uri = CString::new(format!("{PHOTO}subscribe")).unwrap();
    let payload = CString::new(json!({"pipelineID": session, "subscribe": true}).to_string()).unwrap();
    let mut reply = Box::<Reply>::default();
    let data = std::ptr::from_mut(reply.as_mut()).cast();
    // The open call has completed. This subscription is the last call made
    // on this connection. Connection::drop unregisters before freeing reply.
    conn.reply = Some(reply);
    let mut token = 0;
    let mut error = Error::new();
    // SAFETY: handle and stable heap slot outlive all local GLib iterations.
    if !unsafe {
        LSCall(conn.handle, uri.as_ptr(), payload.as_ptr(), receive, data, &mut token, &mut error)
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

use crate::renderer::{Draw, Renderer, uhd::Glyph};
use image::{ImageEncoder, ExtendedColorType, codecs::png::{PngEncoder, CompressionType, FilterType}};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc};

const IMAGE: &str = "/tmp/luma-home-text-check/still.png";
const W: usize = 3840;
const H: usize = 2160;

fn diagnostic(message: &str) {
    if let Ok(mut f) = fs::OpenOptions::new().append(true).open(Path::new(DIR).join("result")) {
        let _ = writeln!(f,"{message}");
    }
}

struct Temporary;
impl Drop for Temporary {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(IMAGE) {
            eprintln!("Luma text: temporary file: {error}");
        }
    }
}

fn prepare(glyphs: Vec<Glyph>) -> Result<Temporary,String> {
    // Map coverage through the B1's measured SDR photo ramp. One byte per
    // pixel, no CPU copy of the background, icons or displayed video.
    let ramp = [0,0,0,0,0,15,33,53,71,88,106,125,143,161,181,196,208,218,227,232,236,241,246,251,255];
    let mut tone = [0u8;256];
    tone[255]=255;
    let mut j=5;
    for i in 1..255 {
        while i>ramp[j] { j+=1; }
        let d = ramp[j]-ramp[j-1];
        tone[i] = (8*(j-1)+(8*(i-ramp[j-1])+d/2)/d) as u8;
    }
    let mut pixels = vec![0;W*H];
    for g in glyphs {
        let width = g.bitmap.width as usize;
        if width == 0 || g.x + width > W || g.y + g.bitmap.height as usize > H {
            return Err("invalid glyph bounds".into());
        }
        for (y,row) in g.bitmap.coverage.chunks_exact(width).enumerate() {
            let pos = (y+g.y)*W + g.x;
            for (target,&alpha) in pixels[pos..pos+width].iter_mut().zip(row) {
                let a = (alpha as usize * g.level as usize+127)/255;
                *target = (*target).max(tone[a]);
            }
        }
    }
    let file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
        .open(IMAGE).map_err(|_| "cannot open private image")?;
    let temp = Temporary;
    let mut out = std::io::BufWriter::new(file);
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::NoFilter)
        .write_image(&pixels,W as u32,H as u32,ExtendedColorType::L8)
        .map_err(|_| "cannot encode text")?;
    out.flush().map_err(|_| "cannot finish text")?;
    Ok(temp)
}

type Status = Result<(),String>;
fn present(window: &str, glyphs: Vec<Glyph>, enabled: &AtomicBool, ready: &mpsc::Sender<()>) -> Status {
    let id = crate::platform::home_id();
    let active = || enabled.load(Ordering::Acquire);
    if !active() || !available(&idle(id)?) { return Err("not idle".into()); }
    let start = Instant::now();
    let image = prepare(glyphs)?;
    let encoded = start.elapsed().as_millis();
    if !active() || !available(&idle(id)?) { return Err("no longer idle".into()); }
    let mut owner = Connection::open().map_err(|_| "connection refused")?;
    let open = owner.request(
        &format!("{PHOTO}open"), &json!({"appId": id, "type": "photo", "windowId": window}), WAIT,
    ).map_err(|_| "open unavailable")?;
    let p = open["pipelineID"].as_str().filter(|s| !s.is_empty()).ok_or("open refused")?;
    let params = json!({"pipelineID": p});
    let owns = |status: &Value, showing: bool| {
        status["video"].as_array().is_some_and(|sinks| sinks.iter().any(|out| {
            out["sink"] == "MAIN" && out["appId"] == id && out["context"] == p &&
            out["connected"] == true && out["connectedSource"] == "JPEG" &&
            (!showing || (out["muted"]==false && ["sourceInput","displayOutput"].iter().all(|&kind|
                out[kind]["width"] == W && out[kind]["height"] == H)))
        }))
    };
    let drain = |owner:&mut Connection| -> Status {
        for _ in 0..12 {
            // SAFETY: private LS2 context dispatched by the owning thread.
            if unsafe { g_main_context_iteration(owner.context, 0) } == 0 { break; }
            if let Some(Ok(event)) = owner.reply.as_mut().and_then(|r| r.result.take())
                && event["status"] == "about to destroy" { return Err("window closed".into()); }
        }
        Ok(())
    };
    let checked = (|| -> Status {
        registered(&mut owner, &open["pipelineID"])?;
        let before = idle(id)?;
        if !active() || (!available(&before) && !owns(&before,false)) { return Err("source changed".into()); }
        call(&format!("{PHOTO}play"), &params).map_err(|e| format!("play {e}"))?;
        let deadline = Instant::now()+WAIT;
        loop {
            if !active() || Instant::now() > deadline { return Err("no output".into()); }
            drain(&mut owner)?;
            let status = idle(id)?;
            if owns(&status, false) { break; }
            if !available(&status) { return Err("occupied".into()); }
            thread::sleep(Duration::from_millis(55));
        }
        let file = call(&format!("{PHOTO}setFilePath"), &json!({"pipelineID":p,"uri": IMAGE}))
            .map_err(|e| format!("file {e}"))?;
        let header=&file["sourceInfo"]["header"];
        if header["width"] != W || header["height"] != H || !active() || !owns(&idle(id)?,false) {
            return Err("invalid source".into());
        }
        let draw = super::call_with_timeout(&format!("{PHOTO}drawPhoto"), &params, Duration::from_millis(3200))
            .map_err(|_| "drawing timed out")?;
        drop(image);
        if draw["returnValue"] != true || draw["sinkInfo"]["drawRect"]["sink"]["fullScreen"] != true {
            return Err("drawing failed".into());
        }
        call(&format!("{PHOTO}pause"), &params).map_err(|e| format!("pause {e}"))?;
        thread::sleep(Duration::from_millis(76));
        drain(&mut owner)?;
        if !active() || !owns(&idle(id)?,true) { return Err("display not ready".into()); }
        diagnostic(&format!("accepted PNG {encoded}ms, ready {}ms", start.elapsed().as_millis()));
        ready.send(()).map_err(|_| "cancelled")?;
        while active() && start.elapsed()<Duration::from_secs(76) {
            for _ in 0..25 {
                if !active() { break; }
                thread::sleep(Duration::from_millis(40));
            }
            drain(&mut owner)?;
            if active() && !owns(&idle(id)?,true) { return Err("no longer visible".into()); }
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
    cuts: Vec<(usize,[i32;4])>,
    visible: bool,
}
impl Drop for Job {
    fn drop(&mut self) { self.active.store(false, Ordering::Release); }
}

pub struct Layer {
    export: Export,
    last: Instant,
    attempted: bool,
    job: Option<Job>,
}
pub enum Change { None, Restore, Present }

impl Layer {
    pub fn new(window: &sdl2::video::Window) -> Option<Self> {
        let dir = Path::new(DIR);
        if !crate::platform::runs_as_lg_home() || window.drawable_size() != (1920,1080)
            || !fs::symlink_metadata(dir).is_ok_and(|m| {
                m.is_dir() && m.uid()==0 && m.mode() & 0o777 == 0o700
            }) { return None; }
        let _ = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(dir.join("result")).ok()?;
        let export = match Export::new(window) {
            Ok(surface) => surface,
            Err(message) => { diagnostic(message); return None; }
        };
        diagnostic("window ready");
        Some(Self { export, last:Instant::now(), attempted:false, job:None })
    }

    // A job belongs to precisely one static frame. A queued reply can
    // never affect the next frame, even on a quick app switch and return.
    pub fn tick(&mut self, eligible:bool, dirty:bool, renderer:&mut Renderer, commands:&[Draw]) -> Change {
        let mut change = Change::None;
        if dirty || !eligible {
            self.last=Instant::now();
            self.attempted=false;
        }
        if let Some(job)=&mut self.job {
            if dirty || !eligible || self.last.elapsed()>Duration::from_secs(70) {
                job.active.store(false,Ordering::Release);
                if job.visible {
                    job.visible=false;
                    change=Change::Restore;
                }
            }
            match job.ready.try_recv() {
                Ok(()) if job.active.load(Ordering::Acquire) && !commands.is_empty() => {
                    let start=Instant::now();
                    renderer.render_text_surface(commands, &job.cuts);
                    diagnostic(&format!("present {}us", start.elapsed().as_micros()));
                    job.visible=true;
                    return Change::Present;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    if job.visible { change=Change::Restore; }
                    self.job=None;
                }
                _ => {}
            }
            return change;
        }
        if !eligible || dirty || self.attempted || commands.is_empty()
            || self.last.elapsed()<Duration::from_millis(560) { return change; }
        self.attempted=true;
        let start=Instant::now();
        let Some(plan) = renderer.text_plan(commands) else { diagnostic("nothing eligible"); return change };
        diagnostic(&format!("plan {}us {} layers {} glyphs", start.elapsed().as_micros(), plan.cuts.len(),plan.letters.len()));
        let (tx,rx)=mpsc::channel();
        let active=Arc::new(AtomicBool::new(true));
        let enabled=active.clone();
        let id=self.export.id().to_owned();
        if let Err(e)=thread::Builder::new().name("home-type".into()).spawn(move||{
            if let Err(e)=present(&id,plan.letters,&enabled,&tx) {
                diagnostic(&format!("return {e}"));
            }
        }) {
            eprintln!("Luma text: thread: {e}");
        } else {
            self.job=Some(Job {active, ready:rx, cuts:plan.cuts, visible:false});
        }
        change
    }
}
