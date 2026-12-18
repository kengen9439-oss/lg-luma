//! Opt-in, single-shot capability check for the foreground Home text surface.
//! No image is loaded. The directory must be created by root, only for the
//! current boot. Tests never launch anything or change an existing source.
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

fn check(id: &str, window: &str) -> Result<(), String> {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        match idle(id) {
            Ok(v) if available(&v) => break,
            Err(e) if e == "not foreground" && Instant::now() < until => {
                thread::sleep(Duration::from_millis(500));
            }
            Err(e) => return Err(e),
            Ok(_) => return Err("occupied".into()),
        }
    }
    thread::sleep(Duration::from_millis(800));
    if !available(&idle(id)?) {
        return Err("no longer available".into());
    }
    let mut owner = Connection::open().map_err(|_| "connection refused")?;
    let open = owner.request(
        &format!("{PHOTO}open"), &json!({"appId": id, "type": "photo", "windowId": window}), WAIT,
    ).map_err(|_| "open unavailable")?;
    let p = open["pipelineID"].as_str().filter(|s| !s.is_empty())
        .ok_or_else(|| format!("open refused {}", open["errorCode"].as_i64().unwrap_or(-1)))?;
    let params = json!({"pipelineID": p});
    let mine = |out: &Value| {
        out["sink"] == "MAIN" && out["appId"] == id && out["context"] == p
            && out["connected"] == true && out["connectedSource"] == "JPEG"
    };
    let checked = (|| -> Result<(), String> {
        registered(&mut owner, &open["pipelineID"])?;
        let before = idle(id)?;
        if !available(&before) && !before["video"].as_array().is_some_and(|o| o.iter().any(mine)) {
            return Err("changed source".into());
        }
        call(&format!("{PHOTO}play"), &params).map_err(|e| format!("play {e}"))?;
        let mut playing = false;
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(80));
            // SAFETY: drive only our private GLib context, with its slot still alive.
            unsafe { g_main_context_iteration(owner.context, 0) };
            if let Some(Ok(event)) = owner.reply.as_mut().and_then(|r| r.result.take()) {
                if event["status"] == "about to destroy" { return Err("surface rejected".into()); }
                playing |= event["status"] == "playing";
            }
            let status = idle(id)?;
            if status["video"].as_array().is_some_and(|o| o.iter().any(mine)) {
                return Ok(());
            }
            if !available(&status) {
                return Err("no exclusive output".into());
            }
        }
        Err(if playing { "playing without output" } else { "no output" }.into())
    })();
    let closed = call(&format!("{PHOTO}close"), &params);
    checked?;
    closed.map_err(|_| "close unconfirmed")?;
    Ok(())
}

pub fn start(window: &sdl2::video::Window) -> Option<Export> {
    let dir = Path::new(DIR);
    if !crate::platform::runs_as_lg_home()
        || !fs::symlink_metadata(dir).is_ok_and(|m| {
            m.is_dir() && m.uid() == 0 && m.mode() & 0o777 == 0o700
        })
    {
        return None;
    }
    let id = crate::platform::home_id();
    let mut log = fs::OpenOptions::new().write(true).create_new(true)
        .mode(0o600).open(dir.join("result")).ok()?;
    let surface = match Export::new(window) {
        Ok(surface) => surface,
        Err(message) => { let _ = writeln!(log, "{message}"); return None; }
    };
    let native_id = surface.id().to_owned();
    if let Err(e) = thread::Builder::new().name("text-capability".into()).spawn(move || {
        let result = check(id, &native_id);
        let _ = writeln!(log, "{}", result.err().as_deref().unwrap_or("own output verified"));
    }) {
        eprintln!("Could not start text display check: {e}");
    }
    Some(surface)
}
