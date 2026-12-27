//! JSON engine for the graphical app: the PyQt window calls these subcommands and reads the output.
//!   xpadzap status                 -> one JSON object (devices, offers, download state on disk)
//!   xpadzap download <file>        -> JSON lines: {"done":N,"total":N} ... then {"ok":true} or {"error":"..."}
//!   xpadzap manual <path.bin>      -> one JSON object (is this file usable for the connected controller)
//!   xpadzap refresh                -> asks Microsoft for the current firmware list (aka.ms link) and keeps a copy
//!   xpadzap flash <path.bin> --expect A.B.C [--allow-unverified] [--dry-run]
//!                                  -> JSON lines (TEST BUILD ONLY, cargo feature "flash"): {"event":...} ... then {"ok":true} or {"error":"..."}
use crate::{catalogue, image, known, link, proto, usb};
use serde_json::{json, Value};
use std::io::Read;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn fw_dir() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    let base = if cfg!(target_os = "macos") { format!("{home}/Library/Application Support/XPadZap") }
               else { std::env::var("XDG_DATA_HOME").ok().filter(|d| !d.trim().is_empty()).map(|d| format!("{d}/xpadzap")).unwrap_or_else(|| format!("{home}/.local/share/xpadzap")) };
    std::path::Path::new(&base).join("firmware")
}

fn file_state(name: &str) -> (bool, bool) {
    let p = fw_dir().join(name);
    match std::fs::read(&p) {
        Ok(d) => (true, image::expected_sha256_from_name(name).map_or(false, |w| w == image::sha256(&d))),
        Err(_) => (false, false),
    }
}

fn data_dir() -> std::path::PathBuf { fw_dir().parent().map(|p| p.to_path_buf()).unwrap_or_default() }
fn cache_path() -> std::path::PathBuf { data_dir().join("catalogue-cache.json") }

/// The last firmware list that came from Microsoft (when it was fetched, the list). Anything that does not pass
/// the same checks as a live list is ignored.
fn load_cache() -> Option<(u64, catalogue::Catalogue)> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(cache_path()).ok()?).ok()?;
    let c: catalogue::Catalogue = serde_json::from_value(v.get("catalogue")?.clone()).ok()?;
    if !catalogue::base_ok(&c.p) { return None; }
    Some((v.get("fetched")?.as_u64()?, c))
}
fn save_cache(c: &catalogue::Catalogue) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0);
    let p = cache_path();
    if let Some(d) = p.parent() { let _ = std::fs::create_dir_all(d); }
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, json!({"fetched": now, "catalogue": c}).to_string()).is_ok() { let _ = std::fs::rename(&tmp, &p); }
}

#[derive(Clone)]
struct Offer { file: String, major: u16, minor: u16, build: u32, from_catalogue: bool }

/// What may be installed on a controller with this USB product id: the built-in known files for its model
/// (older versions that Microsoft's list no longer shows, and an offline fallback) plus every file of the live list
/// whose NAME says it is for this product. Models XPadZap does not understand get nothing.
fn offers_for(pid: u16, cat: Option<&catalogue::Catalogue>) -> Vec<Offer> {
    let model = match known::model_for_pid(pid) { Some(m) if m.level != known::Level::Unsupported => m, _ => return vec![] };
    let listed: Vec<(String, catalogue::NameInfo)> = cat.map(catalogue::files).unwrap_or_default();
    let mut v: Vec<Offer> = model.fws.iter().map(|f| Offer { file: f.file.to_string(), major: f.major, minor: f.minor, build: f.build,
        from_catalogue: listed.iter().any(|(n, _)| n == f.file) }).collect();
    for (name, i) in &listed {
        if i.vid == 0x045e && i.pid == pid && !v.iter().any(|o| &o.file == name) {
            v.push(Offer { file: name.clone(), major: i.major, minor: i.minor, build: i.build, from_catalogue: true });
        }
    }
    v
}

fn parse_version3(s: &str) -> Option<(u16, u16, u32)> {
    let mut it = s.split('.');
    let r = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    if it.next().is_some() { return None; }
    Some(r)
}

/// Asks Microsoft for the current list and keeps a copy for the offline case.
pub fn refresh() -> i32 {
    match catalogue::fetch_live() {
        Ok((_, c)) => { save_cache(&c); line(json!({"ok": true, "source": "live", "version": c.v, "files": catalogue::files(&c).len()})); 0 }
        Err(e) => { line(json!({"error": e, "source": if load_cache().is_some() { "cached" } else { "built-in" }})); 1 }
    }
}

pub fn status() -> Value {
    let cat = load_cache();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0);
    let cat_info = match &cat {
        Some((t, c)) => json!({"source": "microsoft", "version": c.v, "age_seconds": now.saturating_sub(*t), "files": catalogue::files(c).len()}),
        None => json!({"source": "built-in"}),
    };
    let (devs, err) = match usb::list_xbox() { Ok(v) => (v, String::new()), Err(e) => (vec![], e) };
    let out: Vec<Value> = devs.iter().map(|x| {
        let (cm, cn) = ((x.bcd >> 8) as u16, (x.bcd & 0xff) as u16);
        let model = known::model_for_pid(x.pid);
        let offers: Vec<Value> = offers_for(x.pid, cat.as_ref().map(|c| &c.1)).iter().map(|f| {
            let (have, ok) = file_state(&f.file);
            let dir = if (f.major, f.minor) > (cm, cn) { "upgrade" } else if (f.major, f.minor) < (cm, cn) { "downgrade" } else { "same" };
            json!({ "file": f.file, "version": format!("{}.{}.{}", f.major, f.minor, f.build), "direction": dir,
                    "downloaded": have && ok, "corrupt": have && !ok, "from_catalogue": f.from_catalogue })
        }).collect();
        json!({ "bus": x.bus, "address": x.address, "vid": format!("{:04x}", x.vid), "pid": format!("{:04x}", x.pid),
                "firmware": format!("{}.{}", cm, cn), "name": model.map(|m| m.name).unwrap_or("Xbox accessory (not recognised)"),
                "code": model.map(|m| m.code).unwrap_or(""),
                "level": match model.map(|m| m.level) { Some(known::Level::Verified) => "verified", Some(known::Level::Limited) => "limited", Some(known::Level::Unverified) => "unverified", _ => "unsupported" },
                "downgrade": model.map(|m| m.downgrade).unwrap_or(false),
                "readable": x.readable, "driver_missing": !crate::link::xbox_driver_present(), "offers": offers })
    }).collect();
    json!({ "version": VERSION, "catalogue": cat_info, "devices": out, "usb_error": err, "flash_enabled": cfg!(feature = "flash"), "interrupted": journal_read(), "fw_dir": fw_dir().to_string_lossy() })
}

// Errors are ignored on purpose: if the app window disappears, an update that has started must still finish cleanly.
fn line(v: Value) { use std::io::Write; let mut o = std::io::stdout().lock(); let _ = writeln!(o, "{v}"); let _ = o.flush(); }

fn journal_path() -> std::path::PathBuf { fw_dir().parent().map(|p| p.to_path_buf()).unwrap_or_default().join("update-journal.json") }
fn journal_write(v: Value) {
    let p = journal_path();
    if let Some(d) = p.parent() { let _ = std::fs::create_dir_all(d); }
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, v.to_string()).is_ok() { let _ = std::fs::rename(&tmp, &p); }
}
fn journal_read() -> Option<Value> { std::fs::read_to_string(journal_path()).ok().and_then(|t| serde_json::from_str(&t).ok()) }
fn journal_clear() { let _ = std::fs::remove_file(journal_path()); }

/// Downloads one listed file, checks it against the hash in its name AND against the image layout rules, and only then saves it.
/// Only files that `offers_for` would offer for some supported model can be fetched.
fn download_verified(file: &str, mut progress: impl FnMut(usize, u64)) -> Result<usize, String> {
    let cat = load_cache().map(|c| c.1);
    let info = catalogue::parse_name(file).filter(|_| catalogue::file_name_ok(file)).ok_or("unknown file")?;
    if !offers_for(info.pid, cat.as_ref()).iter().any(|o| o.file == file) { return Err("unknown file".into()); }
    let base = cat.as_ref().map(|c| c.p.clone()).unwrap_or_else(|| known::BASE.to_string());
    if !catalogue::base_ok(&base) { return Err("untrusted download address".into()); }
    let url = format!("{}{}", base, file);
    let resp = ureq::get(&url).timeout(std::time::Duration::from_secs(300)).call().map_err(|e| format!("download failed: {}", catalogue::net_err_hint(&e)))?;
    if !catalogue::final_host_ok(resp.get_url()) { return Err("the download was redirected somewhere XPadZap does not trust".into()); }
    let total: u64 = resp.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut rd = resp.into_reader().take(16 * 1024 * 1024); let mut body = Vec::new(); let mut buf = [0u8; 32768];
    let mut last = 0usize;
    loop {
        match rd.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => { body.extend_from_slice(&buf[..n]); if body.len() - last >= 65536 { last = body.len(); progress(body.len(), total); } }
            Err(e) => return Err(format!("download interrupted: {e}")),
        }
    }
    if image::expected_sha256_from_name(file).map_or(true, |w| w != image::sha256(&body)) {
        return Err("the downloaded file failed its hash check and was thrown away".into());
    }
    let img = image::parse(&body).map_err(|e| format!("the downloaded file is not a firmware image XPadZap can read ({e}); it was thrown away"))?;
    let problems = image::layout_problems(&img, file);
    if !problems.is_empty() { return Err(format!("the downloaded file was thrown away because {}", problems.join("; "))); }
    let dir = fw_dir();
    let tmp = dir.join(format!("{file}.part"));
    if std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&tmp, &body)).and_then(|_| std::fs::rename(&tmp, dir.join(file))).is_err() { let _ = std::fs::remove_file(&tmp); return Err("could not save the file".into()); }
    Ok(body.len())
}

pub fn download(file: &str) -> i32 {
    match download_verified(file, |done, total| line(json!({"done": done, "total": total}))) {
        Ok(n) => { line(json!({"done": n, "total": n})); line(json!({"ok": true})); 0 }
        Err(e) => { line(json!({"error": e})); 1 }
    }
}

fn inspect_manual(name: &str, data: &[u8], devs: &[usb::Found]) -> Value {
    let mut notes: Vec<String> = Vec::new();
    let mut ok = true;
    match image::expected_sha256_from_name(name) {
        Some(w) if w == image::sha256(data) => notes.push("The file matches the checksum in its name.".into()),
        Some(_) => { ok = false; notes.push("The file does NOT match the checksum in its name. Do not use it.".into()); }
        None if cfg!(feature = "flash") => { ok = false; notes.push("Do not use this file: its name has no checksum, and this test build only writes files whose name carries one (as Microsoft's files do).".into()); }
        None => notes.push("The file name has no checksum, so its origin cannot be checked. Only use files you trust.".into()),
    }
    let mut stages = Vec::new();
    match image::parse(data) {
        Ok(img) => {
            for s in &img.stages {
                stages.push(json!({ "stage": s.stage, "bytes": s.length, "addr": format!("0x{:08x}", s.flash_addr), "version": format!("{}.{}.{}", s.major, s.minor, s.build) }));
            }
            for pr in image::layout_problems(&img, name) { ok = false; notes.push(format!("Do not use this file: {pr}.")); }
            let target = format!("{:04x}:{:04x}", img.vid, img.pid);
            if !devs.iter().any(|d| d.vid == img.vid && d.pid == img.pid) {
                ok = false; notes.push(format!("This file is for {target}, which is not connected. It cannot be used with the controller that is plugged in."));
            }
            match known::model_for_pid(img.pid) {
                Some(m) if m.level == known::Level::Unsupported => { ok = false; notes.push("This controller type uses a flash layout XPadZap does not understand yet.".into()); }
                None => { ok = false; notes.push("Unknown controller type.".into()); }
                _ => {}
            }
            json!({ "ok": ok, "device": target, "version": format!("{}.{}.{}", img.major, img.minor, img.build), "stages": stages, "notes": notes })
        }
        Err(e) => { notes.push(format!("Not a firmware image XPadZap can read: {e}")); json!({ "ok": false, "stages": stages, "notes": notes }) }
    }
}

pub fn manual(path: &str) -> i32 {
    let name = std::path::Path::new(path).file_name().and_then(|s| s.to_str()).unwrap_or("");
    let data = match std::fs::read(path) { Ok(d) => d, Err(e) => { line(json!({"ok":false,"notes":[format!("could not read the file: {e}")],"stages":[]})); return 1; } };
    if data.len() > 16 * 1024 * 1024 { line(json!({"ok":false,"notes":["that file is too large to be controller firmware"],"stages":[]})); return 1; }
    let devs = usb::list_xbox().unwrap_or_default();
    line(inspect_manual(name, &data, &devs));
    0
}

/// Read-only: opens the controller once and asks what each of these parts is running (power-on, LED, timestamp, info and
/// version questions only, nothing is written and nothing restarts). Returns (part, version the controller reports).
/// The controller must identify itself as the model we found, and every part must answer in a form we understand.
/// `restore`: when this is the last thing XPadZap does with the controller, restart it as an update does between stages
/// (see proto::probe_session_reset), so it comes back as after a plug-in and the system makes a game controller for it again.
/// `restored` reports whether that game controller was there again afterwards.
fn read_current(d: &usb::Found, stages: &[proto::PlanStage], restore: bool, restored: &mut Option<bool>) -> Result<Vec<(u32, (u16, u16, u32))>, String> {
    let (mut l, _) = link::open_session(d.vid, d.pid, None, std::time::Duration::from_secs(5))?;
    let res = proto::probe_session_reset(&mut l, stages, restore, &mut |_| {});
    drop(l); // lets go of the controller
    if restore { *restored = Some(link::wait_input(d.vid, d.pid, std::time::Duration::from_secs(10))); } else { std::thread::sleep(std::time::Duration::from_millis(1500)); }
    let res = res?;
    if let Some(e) = &res.error { return Err(format!("the controller stopped answering ({e})")); }
    match &res.info { Some(r) => proto::check_info(r, Some((d.vid, d.pid))).map_err(|e| format!("the controller's identity reply is not as expected ({e})"))?, None => return Err("the controller did not answer".into()) }
    if res.stages.len() != stages.len() { return Err("the controller answered only some of the questions".into()); }
    let mut out = Vec::new();
    for s in &res.stages {
        match s.ver {
            Some(v) => out.push((s.stage, v)),
            None => return Err(format!("the controller's answer for part {} is not in a form XPadZap understands", s.stage)),
        }
    }
    Ok(out)
}

/// After a read that found nothing to write: restart the controller so it comes back as after a plug-in.
fn hand_back(d: &usb::Found, stages: &[proto::PlanStage]) {
    if let Ok((mut l, _)) = link::open_session(d.vid, d.pid, None, std::time::Duration::from_secs(5)) {
        proto::hand_back(&mut l, stages);
        drop(l);
        link::wait_input(d.vid, d.pid, std::time::Duration::from_secs(10));
    }
}

fn v3(v: (u16, u16, u32)) -> String { format!("{}.{}.{}", v.0, v.1, v.2) }

/// Read-only: the exact firmware version of the one connected controller, read from the controller itself (the USB descriptor
/// only carries major.minor). Output: one JSON line {"ok":true,"version":"A.B.C","parts":[...],"unfinished":bool} or {"ok":false,"error":...}.
pub fn version() -> i32 {
    let fail = |m: String| { line(json!({"ok": false, "error": m})); 1 };
    let devs = match usb::list_xbox() { Ok(d) => d, Err(e) => return fail(format!("cannot access USB: {e}")) };
    if devs.len() != 1 { return fail(format!("exactly one controller must be connected (found {})", devs.len())); }
    let d = &devs[0];
    if !d.readable { return fail("XPadZap is not allowed to open the controller (udev rule)".into()); }
    let model = match known::model_for_pid(d.pid) { Some(m) if m.level != known::Level::Unsupported => m, _ => return fail("this type of controller is not supported".into()) };
    let (bm, bn) = ((d.bcd >> 8) as u16, (d.bcd & 0xff) as u16);
    let plan: Vec<proto::PlanStage> = known::version_stages(model).iter().map(|s| proto::PlanStage { stage: *s, addr: 0, len: 0, ver: (bm, bn, 0), data: &[] }).collect();
    let mut restored = None;
    match read_current(d, &plan, true, &mut restored) {
        Ok(v) => {
            let main = v.iter().find(|x| x.0 == 2).map(|x| x.1).unwrap_or(v[0].1);
            let unfinished = v.iter().any(|x| x.1 != main);
            line(json!({"ok": true, "version": v3(main), "unfinished": unfinished, "code": model.code, "restored": restored,
                        "parts": v.iter().map(|(s, x)| json!({"stage": s, "version": v3(*x)})).collect::<Vec<_>>()}));
            0
        }
        Err(e) => { line(json!({"ok": false, "error": e, "restored": restored})); 1 }
    }
}

/// Writes a firmware file to the one connected controller. Only works in the test build (feature "flash").
/// `expect` = the version the person chose ("A.B.C"); the file must contain exactly that. `allow_unverified` = the model has
/// never been written by XPadZap: allowed only after the read-only version read (read_current) succeeds. `dry_run` = do every check, write nothing. `reinstall` = the person chose the version the controller already has: run the update anyway (blocks the controller already holds are skipped, as always).
pub fn flash(path: &str, expect: Option<&str>, allow_unverified: bool, allow_downgrade: bool, dry_run: bool, reinstall: bool) -> i32 {
    if !cfg!(feature = "flash") { line(json!({"error":"this build cannot write firmware"})); return 2; }
    let fail = |m: String| { line(json!({"error": m})); 1 };
    let want = match expect.and_then(parse_version3) { Some(v) => v, None => return fail("flash needs --expect A.B.C: the firmware version you chose, so a wrong file can never be written".into()) };
    let name = std::path::Path::new(path).file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
    let data = match std::fs::read(path) { Ok(d) => d, Err(e) => return fail(format!("could not read the file: {e}")) };
    if data.len() > 16 * 1024 * 1024 { return fail("that file is too large to be controller firmware".into()); }
    // Every check below happens before anything is sent to the controller.
    match image::expected_sha256_from_name(&name) {
        Some(w) if w == image::sha256(&data) => {}
        Some(_) => return fail("the file does not match the checksum in its name".into()),
        None => return fail("this test build only installs files whose name carries a checksum".into()),
    }
    let devs = match usb::list_xbox() { Ok(d) => d, Err(e) => return fail(format!("cannot access USB: {e}")) };
    if devs.len() != 1 { return fail(format!("exactly one controller must be connected (found {})", devs.len())); }
    let d = &devs[0];
    if !d.readable { return fail("XPadZap is not allowed to open the controller (udev rule)".into()); }
    let model = match known::model_for_pid(d.pid) { Some(m) => m, None => return fail("this controller type is not known to XPadZap".into()) };
    let unverified = match model.level {
        known::Level::Verified => false,
        known::Level::Unverified | known::Level::Limited if allow_unverified => true,
        known::Level::Unverified | known::Level::Limited => return fail("this controller model has not been written to by XPadZap before; it needs --allow-unverified".into()),
        known::Level::Unsupported => return fail("only controller models that XPadZap understands can be updated".into()),
    };
    let img = match image::parse(&data) { Ok(i) => i, Err(e) => return fail(format!("not a firmware image XPadZap can read: {e}")) };
    if img.vid != d.vid || img.pid != d.pid { return fail("this firmware file is for a different controller".into()); }
    let problems = image::layout_problems(&img, &name);
    if !problems.is_empty() { return fail(format!("this firmware file is not safe to write: {}", problems.join("; "))); }
    if (img.major, img.minor, img.build) != want {
        return fail(format!("the file contains {}.{}.{} but you chose {}.{}.{}; nothing was written", img.major, img.minor, img.build, want.0, want.1, want.2));
    }
    let stages = match proto::plan(&data) { Ok(s) => s, Err(e) => return fail(e) };
    let (vid, pid) = (d.vid, d.pid);
    let count = stages.len();
    let to = format!("{}.{}.{}", img.major, img.minor, img.build);
    let target = (img.major, img.minor, img.build);
    // The USB descriptor only carries major.minor, so the exact version is read from the controller itself (read-only, nothing is
    // written). A Verified model whose answer cannot be read keeps working on the USB value; every other model needs the answer.
    let (from, dirn) = match read_current(d, &stages, false, &mut None) {
        Ok(cur) => {
            let main = cur.iter().find(|x| x.0 == 2).or(cur.first()).map(|x| x.1).unwrap_or((0, 0, 0));
            let from = v3(main);
            let all_same = stages.iter().all(|s| cur.iter().any(|c| c.0 == s.stage && c.1 == s.ver));
            if all_same && !reinstall {
                line(json!({"event":"info","text":"Putting the controller back as it was"})); hand_back(d, &stages);
                line(json!({"event":"info","text":format!("The controller is already on {from}")}));
                line(json!({"ok": true, "unchanged": true, "version": from, "dry_run": dry_run}));
                return 0;
            }
            let dirn = if target > main { "upgrade" } else if target < main { "downgrade" } else { "same version, rewrite" };
            (from, dirn)
        }
        Err(e) if matches!(model.level, known::Level::Verified) && !dry_run => {
            line(json!({"event":"info","text":format!("Could not read the exact version ({e}); using the USB version")}));
            let (cm, cn) = ((d.bcd >> 8) as u16, (d.bcd & 0xff) as u16);
            let dirn = if (img.major, img.minor) > (cm, cn) { "upgrade" } else if (img.major, img.minor) < (cm, cn) { "downgrade" } else { "same version, rewrite" };
            (usb::bcd_version(d.bcd), dirn)
        }
        Err(e) => { hand_back(d, &stages); return fail(format!("could not check what the controller is running, nothing was written: {e}")) }
    };
    // Older firmware is refused for every model not shown to go back, whatever the app sent (the app does not offer it either).
    let newest = {
        let cat = load_cache().map(|c| c.1);
        let listed = offers_for(d.pid, cat.as_ref()).iter().map(|o| (o.major, o.minor, o.build)).max();
        listed.max(known::newest_builtin(model))
    };
    if known::downgrade_refused(model, dirn, allow_downgrade, target, newest) {
        hand_back(d, &stages);
        return fail("going back to older firmware is not supported for this controller model; nothing was written".into());
    }
    line(json!({"event":"plan","model":model.name,"code":model.code,"file":name,"sha256":image::hex(&image::sha256(&data)),"from":from,"to":to,"direction":dirn,
                "unverified":unverified,"dry_run":dry_run,
                "stages": stages.iter().map(|s| json!({"stage":s.stage,"addr":format!("0x{:08x}",s.addr),"bytes":s.len,"version":format!("{}.{}.{}",s.ver.0,s.ver.1,s.ver.2)})).collect::<Vec<_>>()}));
    if dry_run {
        hand_back(d, &stages);   // the check above read the controller: leave it as a plug-in does
        line(json!({"ok": true, "dry_run": true, "from": from, "to": to, "direction": dirn}));
        return 0;
    }

    #[cfg(unix)]
    unsafe {
        extern "C" fn on_stop(_: libc::c_int) { proto::STOP.store(true, std::sync::atomic::Ordering::SeqCst); }
        libc::signal(libc::SIGHUP, libc::SIG_IGN);              // closing a terminal must not cut an update in half
        libc::signal(libc::SIGINT, on_stop as libc::sighandler_t);  // Ctrl-C and termination: stop at the next safe point
        libc::signal(libc::SIGTERM, on_stop as libc::sighandler_t);
    }
    journal_write(json!({"state":"running","from":from,"to":to,"file":name,
                         "started": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0)}));

    let mut prev: Option<link::Where> = None;
    let open = |n: usize| {
        if n > 0 { line(json!({"event":"waiting","text":"Waiting for the controller to restart"})); }
        line(json!({"event":"session","n":n + 1}));
        let (l, w) = if n == 0 {
            // the system driver may still be settling after XPadZap's earlier look at the controller: try a few times before giving up (nothing has been written yet)
            let mut tries = 0;
            loop {
                match link::open_session(vid, pid, None, std::time::Duration::from_secs(5)) {
                    Ok(x) => break x,
                    Err(e) => { tries += 1; if tries >= 8 { return Err(e); } std::thread::sleep(std::time::Duration::from_millis(600)); }
                }
            }
        } else { link::open_session(vid, pid, prev.as_ref(), std::time::Duration::from_secs(90))? };
        prev = Some(w);
        Ok(l)
    };
    let order: Vec<u32> = stages.iter().map(|s| s.stage).collect();
    let stage_no = |stage: u32| order.iter().position(|s| *s == stage).map(|i| i + 1).unwrap_or(1);
    let mut on = |e: proto::Event| match e {
        proto::Event::Skipped { stage } => line(json!({"event":"skipped","stage":stage,"stage_no":stage_no(stage)})),
        proto::Event::Matched { stage } => line(json!({"event":"matched","stage":stage,"stage_no":stage_no(stage)})),
        proto::Event::Info(t) => line(json!({"event":"info","text":t})),
        proto::Event::Block { stage, done, total } => {
            let no = stage_no(stage);
            line(json!({"event":"block","stage":stage,"stage_no":no,"stage_count":count,"done":done,"total":total}));
        }
    };
    match proto::run_update(open, &stages, Some((vid, pid)), &mut on) {
        Ok(logs) => {
            // Final check: the last session already confirmed every stage version with the controller itself.
            // Now confirm it restarted and reports the expected firmware over USB.
            let expected = format!("{}.{}", img.major, img.minor);
            let seen = match prev.as_ref() { Some(w) => link::wait_version(vid, pid, w, std::time::Duration::from_secs(40)), None => Err("no connection to check".into()) };
            let (ok, seen_s) = match &seen { Ok(v) => (*v == expected, v.clone()), Err(e) => (false, e.clone()) };
            line(json!({"event":"verify","stages":count,"usb_version":seen_s,"expected":expected,"ok":ok}));
            if ok { journal_clear(); }
            else {
                let msg = format!("the controller reported {seen_s} after the restart, expected {expected}");
                let f = proto::Fault { code: "verify-failed", detail: msg.clone(), stage: None, block_addr: None, status: None, state: proto::State::EarlierStagesDone };
                let header = report_header(&name, &data, model, d, &img, &stages, Some(&f));
                if let Some(p) = write_trace(&header, &msg) { line(json!({"event":"trace","path":p})); }
                line(json!({"event":"fault","fault":f.json()}));
                // every part was confirmed by the controller itself, but it was not seen reporting the new version over USB: keep a note so the person is guided
                let mut j = journal_read().unwrap_or(json!({}));
                j["state"] = json!("unverified"); j["error"] = json!(format!("the controller reported {seen_s} after the restart, expected {expected}"));
                journal_write(j);
            }
            // The GUI handles "verified" separately. A script also needs a failing exit status.
            let success = ok || !cfg!(feature = "headless");
            line(json!({"ok":success,"sessions":logs.len(),"verified":ok}));
            if success { 0 } else { 1 }
        }
        Err(e) => {
            let fault = proto::last_fault();
            let mut j = journal_read().unwrap_or(json!({}));
            j["state"] = json!("failed"); j["error"] = json!(e.clone());
            if let Some(f) = &fault { j["fault"] = f.json(); }
            let header = report_header(&name, &data, model, d, &img, &stages, fault.as_ref());
            if let Some(p) = write_trace(&header, &e) {
                j["trace"] = json!(p.clone());
                line(json!({"event":"trace","path":p}));
            }
            journal_write(j);
            // "error" stays the one line the app shows; "fault" carries the code, the controller's state and what to do next
            line(json!({"error": e, "fault": fault.as_ref().map(|f| f.json()), "advice": fault.as_ref().map(|f| f.advice())}));
            1
        }
    }
}

/// The top of a trace file: everything a bug report needs besides the packets (what was being written, to which model, and why it stopped).
/// Contains no personal data: no serial number, no user name, no paths other than the firmware file's name.
fn report_header(name: &str, data: &[u8], model: &known::Model, d: &usb::Found, img: &image::Image, stages: &[proto::PlanStage], fault: Option<&proto::Fault>) -> String {
    let mut h = format!("# file: {name}\n# image sha256: {}\n# model: {} ({}) {:04x}:{:04x}, USB-reported firmware {}\n# update: {} -> {}.{}.{}, platform {}\n",
        image::hex(&image::sha256(data)), model.name, model.code, d.vid, d.pid, usb::bcd_version(d.bcd), usb::bcd_version(d.bcd), img.major, img.minor, img.build, std::env::consts::OS);
    for s in stages { h.push_str(&format!("# plan: stage {} addr 0x{:08x} {} bytes version {}.{}.{}\n", s.stage, s.addr, s.len, s.ver.0, s.ver.1, s.ver.2)); }
    if let Some(f) = fault {
        h.push_str(&format!("# fault: {} (stage {:?}, block {:?}, status {:?})\n# controller state: {}\n# advice: {}\n", f.code, f.stage, f.block_addr.map(|a| format!("0x{a:08x}")), f.status, f.state.text(), f.advice()));
    }
    h
}

/// Saves every packet of the failed update to a text file next to the journal, so what happened can be compared with the
/// official app's traffic. Returns the file's path, or None if it could not be written.
fn write_trace(header: &str, error: &str) -> Option<String> {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0);
    let p = data_dir().join(format!("xpadzap-trace-{secs}.txt"));
    let mut text = format!("# XPadZap {VERSION} packet trace\n{header}# error: {error}\n# '>' host to controller, '<' controller to host, '#' note; time in seconds since the update started\n");
    text.push_str(&proto::trace_text());
    std::fs::create_dir_all(data_dir()).ok()?;
    std::fs::write(&p, text).ok()?;
    Some(p.to_string_lossy().into_owned())
}

/// Read-only check of the one connected controller: asks it what firmware each part is running and compares that with
/// the firmware file for its model. Writes nothing and does not restart the controller. Works on any model that has an image.
/// Output: JSON lines ({"event":...}), then {"ok":true,...} or {"error":"..."}.
pub fn probe(path: Option<&str>) -> i32 {
    let fail = |m: String| { line(json!({"error": m})); 1 };
    let devs = match usb::list_xbox() { Ok(d) => d, Err(e) => return fail(format!("cannot access USB: {e}")) };
    if devs.len() != 1 { return fail(format!("exactly one controller must be connected (found {})", devs.len())); }
    let d = &devs[0];
    if !d.readable { return fail("XPadZap is not allowed to open the controller (udev rule)".into()); }
    let model = match known::model_for_pid(d.pid) { Some(m) if m.level != known::Level::Unsupported => m, _ => return fail("this type of controller is not supported by the safe check yet".into()) };
    // which image to compare against: the one given, or the newest known file for this model (downloaded first if needed)
    let (name, data) = match path {
        Some(p) => {
            let data = match std::fs::read(p) { Ok(x) => x, Err(e) => return fail(format!("could not read the file: {e}")) };
            (std::path::Path::new(p).file_name().and_then(|s| s.to_str()).unwrap_or("").to_string(), data)
        }
        None => {
            let cat = load_cache().map(|c| c.1);
            let offers = offers_for(d.pid, cat.as_ref());
            let newest = match offers.iter().max_by_key(|f| (f.major, f.minor, f.build)) { Some(f) => f.clone(), None => return fail("no firmware file is known for this model".into()) };
            if !file_state(&newest.file).1 {
                line(json!({"event":"downloading","file":newest.file}));
                if let Err(e) = download_verified(&newest.file, |_, _| {}) { return fail(e); }
            }
            match std::fs::read(fw_dir().join(&newest.file)) { Ok(x) => (newest.file.clone(), x), Err(e) => return fail(format!("could not read the file: {e}")) }
        }
    };
    if image::expected_sha256_from_name(&name).map_or(false, |w| w != image::sha256(&data)) { return fail("the firmware file does not match the checksum in its name".into()); }
    let img = match image::parse(&data) { Ok(i) => i, Err(e) => return fail(format!("not a firmware image XPadZap can read: {e}")) };
    if img.vid != d.vid || img.pid != d.pid { return fail("that firmware file is for a different controller".into()); }
    let stages = match proto::plan(&data) { Ok(s) => s, Err(e) => return fail(e) };
    line(json!({"event":"start","code":model.code,"name":model.name,"level":match model.level { known::Level::Verified => "verified", known::Level::Limited => "limited", _ => "unverified" },
                "usb_firmware":usb::bcd_version(d.bcd),"image":format!("{}.{}.{}", img.major, img.minor, img.build)}));
    let (mut link, _) = match link::open_session(d.vid, d.pid, None, std::time::Duration::from_secs(5)) { Ok(x) => x, Err(e) => return fail(e) };
    let res = match proto::probe_session_reset(&mut link, &stages, true, &mut |_| {}) { Ok(r) => r, Err(e) => return fail(e) };
    drop(link);
    link::wait_input(d.vid, d.pid, std::time::Duration::from_secs(10)); // the controller restarts and comes back as after a plug-in

    // ---- what it means, in plain words ----
    let mut report = String::new();
    let mut put = |t: String| { report.push_str(&t); report.push('\n'); };
    put(format!("XPadZap safe check   {}", model.name));
    put(format!("USB id {:04x}:{:04x}   USB firmware {}   firmware file {} ({})", d.vid, d.pid, usb::bcd_version(d.bcd), name, image::hex(&image::sha256(&data))[..16].to_string()));
    match &res.info { Some(r) => put(format!("info reply   {}", image::hex(r))), None => put("info reply   (none)".into()) }
    let mut answered = 0; let mut understood = 0; let mut same = 0;
    let mut rows = Vec::new();
    for s in &res.stages {
        answered += 1;
        let (shown, ok) = match s.ver { Some(v) => { understood += 1; (format!("{}.{}.{}", v.0, v.1, v.2), true) } None => ("(not understood)".to_string(), false) };
        let want = format!("{}.{}.{}", s.expected.0, s.expected.1, s.expected.2);
        let is_same = ok && s.ver == Some(s.expected);
        if is_same { same += 1; }
        put(format!("stage {}   controller {:<14} file {:<12} {}   raw {}", s.stage, shown, want, if is_same { "same" } else { "different" }, image::hex(&s.raw)));
        rows.push(json!({"stage": s.stage, "controller": shown, "file": want, "same": is_same, "understood": ok, "raw": image::hex(&s.raw)}));
    }
    if let Some(e) = &res.error { put(format!("stopped: {e}")); }
    let total = stages.len();
    let info_ok = res.info.as_ref().map_or(false, |r| r.first() == Some(&0x00));
    // verdict: 0 = same conversation as a tested model, 1 = answered but something unfamiliar, 2 = did not answer
    let limited = matches!(model.level, known::Level::Limited);
    let tail = if limited {
        "The update steps look the same as the ones that worked once on this model (one controller, upgrade only). Going back to older firmware is not supported."
    } else {
        "The update steps look the same as on the tested model, but this model is still not tested until a real update has worked on it."
    };
    let (verdict, text) = if res.info.is_none() || answered == 0 {
        ("silent", "The controller did not answer the firmware questions. Nothing was changed. This model probably needs a different approach, so updating stays switched off.".to_string())
    } else if info_ok && understood == total && res.error.is_none() {
        let who = if limited { "the same way as when this model was updated successfully" } else { "the same way a tested controller does" };
        if same == total { ("same_current", format!("The controller answered every question {who}, and it is already on exactly this firmware. Nothing was changed. {tail}")) }
        else { ("same_different", format!("The controller answered every question {who}, but its firmware differs from the file. Nothing was changed. {tail}")) }
    } else {
        ("unfamiliar", "The controller answered, but not in the way the tested model does. Nothing was changed. Updating stays switched off for this model.".to_string())
    };
    put(String::new());
    put(text.clone());
    let report_path = fw_dir().parent().map(|p| p.to_path_buf()).unwrap_or_default().join(format!("safe-check-{}.txt", model.code.to_lowercase()));
    let _ = std::fs::create_dir_all(report_path.parent().unwrap_or(std::path::Path::new(".")));
    let saved = std::fs::write(&report_path, &report).is_ok();
    line(json!({"ok": true, "verdict": verdict, "text": text, "stages": rows, "answered": answered, "total": total, "same": same,
                "report": report, "report_path": if saved { report_path.to_string_lossy().to_string() } else { String::new() }}));
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    const REAL: &str = include_str!("../tests/golden/catalogue.json");
    fn cat() -> catalogue::Catalogue { catalogue::parse(REAL).unwrap() }
    #[test]
    fn series_pad_is_offered_new_and_old() {
        let o = offers_for(0x0b12, Some(&cat()));
        let v: Vec<(u16, u16, u32)> = o.iter().map(|x| (x.major, x.minor, x.build)).collect();
        assert!(v.contains(&(5, 23, 6)) && v.contains(&(5, 13, 3146)), "{v:?}");
        assert!(o.iter().all(|x| x.file.contains("_045E_0B12_")));
    }
    #[test]
    fn works_offline_with_the_built_in_list() {
        let o = offers_for(0x02ea, None);
        assert!(o.iter().any(|x| (x.major, x.minor, x.build) == (3, 1, 1221)) && o.iter().all(|x| !x.from_catalogue));
    }
    #[test]
    fn unknown_and_unsupported_models_get_nothing() {
        assert!(offers_for(0x1234, Some(&cat())).is_empty());
        assert!(offers_for(0x0b1a, Some(&cat())).is_empty());  // DURA: different flash layout
        assert!(offers_for(0x0b17, Some(&cat())).is_empty());
    }
    #[test]
    fn a_new_microsoft_release_is_offered_without_a_new_xpadzap() {
        let mut c = cat();
        c.d.push(catalogue::Device { name: "merl".into(), id: "045E_0B12".into(), req: None,
            f: vec![catalogue::File { kind: Some("beta".into()), p: "MERL_045E_0B12_v_5_24_4_0_h_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=.bin".into() }] });
        let o = offers_for(0x0b12, Some(&c));
        assert!(o.iter().any(|x| (x.major, x.minor, x.build) == (5, 24, 4) && x.from_catalogue));
    }
    #[test]
    fn hostile_catalogue_entries_are_ignored() {
        let mut c = cat();
        c.d.push(catalogue::Device { name: "x".into(), id: "045E_0B12".into(), req: None, f: vec![
            catalogue::File { kind: None, p: "../../.bashrc".into() },
            catalogue::File { kind: None, p: "MERL_045E_0B12_v_9_9_9_0_h_x/../../y=.bin".into() },
            catalogue::File { kind: None, p: "MERL_045E_0B12_v_9_9_9_0_h_AAAA.sh".into() } ] });
        let o = offers_for(0x0b12, Some(&c));
        assert!(o.iter().all(|x| x.major != 9), "{:?}", o.iter().map(|x| &x.file).collect::<Vec<_>>());
    }
    #[test]
    fn version_argument() {
        assert_eq!(parse_version3("5.13.3146"), Some((5, 13, 3146)));
        assert_eq!(parse_version3("5.13"), None);
        assert_eq!(parse_version3("5.13.3146.0"), None);
        assert_eq!(parse_version3("x.1.2"), None);
    }
}
