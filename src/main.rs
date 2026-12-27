mod api;
mod catalogue;
mod gip;
mod image;
#[cfg(feature = "headless")]
mod inhibit;
mod known;
mod link;
mod pad;
#[allow(dead_code)]
mod proto;
mod usb;

use std::io::{Read, Write};

fn help() {
    let name = if cfg!(feature = "headless") { "xpadzap-cli" } else { "xpadzap" };
    let version = env!("CARGO_PKG_VERSION");
    let mode = if cfg!(feature = "flash") { "Firmware writing enabled (test build)." } else { "Read-only build." };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{name} {version} (Alpha) - Xbox accessory firmware tool
  {mode}

USAGE
  {name} status                        JSON: connected controllers and what can be installed (used by the app)
  {name} refresh                       ask Microsoft for the current firmware list (aka.ms/xboxaccessoriesfwcdnpcga) and keep a copy
  {name} download <file>               download + verify one firmware file (used by the app)
  {name} manual <file.bin>             JSON: is this file usable for the connected controller (used by the app)
  {name} pad [pid]                     controller tester stream (used by the app)
  {name} version                      reads the exact firmware version from the connected controller (read-only; used by the app)
  {name} probe [file.bin]              safe check: asks the connected controller about its firmware; writes nothing (used by the app)
  {name} list                          show connected Microsoft USB devices and their firmware version
  {name} inspect <file.bin>            check a firmware file: hash vs. its name, stages, flash addresses
  {name} catalogue <FirmwareMetadata.json | live>   list what the catalogue offers (live = fetch it now)
  {name} fetch <FirmwareMetadata.json> <outdir>   download every file in the catalogue and verify its hash
                                     (files are Microsoft's: for personal use, never redistribute)
  {name} flash <file.bin> --expect A.B.C [--allow-unverified] [--allow-downgrade] [--dry-run] [--reinstall]
                                     write firmware (flash build only). --expect = the version you chose
                                     --dry-run = run every check, write nothing");
    #[cfg(feature = "headless")]
    let _ = writeln!(out, "  xpadzap-cli check-sleep [--sudo-inhibit]   test sleep protection without touching USB
  Real writes require a sleep lock. Add --sudo-inhibit to flash to run only the lock helper via sudo -n.");
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let code = match a.first().map(|s| s.as_str()) {
        #[cfg(feature = "headless")]
        Some("check-sleep") if a.len() == 1 || (a.len() == 2 && a[1] == "--sudo-inhibit") => {
            match inhibit::acquire(a.len() == 2) {
                Ok(_lock) => { println!("Sleep lock acquired. Releasing it now."); 0 }
                Err(e) => { eprintln!("{e}"); 1 }
            }
        }
        Some("status") => { println!("{}", api::status()); 0 }
        Some("refresh") => api::refresh(),
        Some("download") if a.len() == 2 => api::download(&a[1]),
        Some("manual") if a.len() == 2 => api::manual(&a[1]),
        Some("pad") => pad::run(a.get(1).and_then(|p| u16::from_str_radix(p, 16).ok())),
        Some("version") => api::version(),
        Some("probe") => api::probe(a.get(1).map(|s| s.as_str())),
        Some("list") => cmd_list(),
        Some("inspect") if a.len() == 2 => cmd_inspect(&a[1]),
        Some("catalogue") if a.len() == 2 => cmd_catalogue(&a[1]),
        Some("fetch") if a.len() == 3 => cmd_fetch(&a[1], &a[2]),
        Some("flash") if a.len() >= 2 => {
            let mut path: Option<&str> = None; let mut expect: Option<&str> = None; let (mut unv, mut dry, mut dng, mut rei) = (false, false, false, false);
            #[cfg(feature = "headless")]
            let mut sudo = false;
            let mut i = 1;
            while i < a.len() {
                match a[i].as_str() {
                    "--expect" if expect.is_none() => {
                        let Some(v) = a.get(i + 1).filter(|v| !v.starts_with('-')) else {
                            eprintln!("--expect needs a version (A.B.C)"); std::process::exit(2);
                        };
                        expect = Some(v.as_str()); i += 1;
                    }
                    "--allow-unverified" => unv = true,
                    "--allow-downgrade" => dng = true,
                    #[cfg(feature = "headless")]
                    "--sudo-inhibit" => sudo = true,
                    "--dry-run" => dry = true,
                    "--reinstall" => rei = true,
                    x if !x.starts_with("--") && path.is_none() => path = Some(x),
                    _ => { eprintln!("unknown or repeated argument: {}", a[i]); std::process::exit(2); }
                }
                i += 1;
            }
            let (Some(p), Some(version)) = (path, expect) else {
                eprintln!("flash needs a firmware file and --expect A.B.C"); std::process::exit(2);
            };
            #[cfg(feature = "headless")]
            let _lock = if cfg!(feature = "flash") && !dry {
                match inhibit::acquire(sudo) {
                    Ok(lock) => Some(lock),
                    Err(e) => { println!("{}", serde_json::json!({"error": e})); std::process::exit(1) }
                }
            } else { None };
            api::flash(p, Some(version), unv, dng, dry, rei)
        }
        Some("flash") => { eprintln!("flash needs a firmware file and --expect A.B.C"); 2 }
        None | Some("--help" | "-h") => { help(); 0 }
        _ => { help(); if cfg!(feature = "headless") { 2 } else { 0 } }
    };
    std::process::exit(code);
}

fn cmd_list() -> i32 {
    match usb::list_microsoft() {
        Ok(v) if v.is_empty() => { println!("no Microsoft USB devices found"); 0 }
        Ok(v) => {
            for d in v {
                println!("bus {} dev {:3}  {:04x}:{:04x}  firmware {}  {}{}", d.bus, d.address, d.vid, d.pid,
                    usb::bcd_version(d.bcd), d.product.unwrap_or_default(), if d.readable { "" } else { "  (cannot open: needs udev rule or sudo)" });
            }
            0
        }
        Err(e) => { eprintln!("could not access USB ({e}). On Linux you may need the udev rule in packaging/ or to run as root."); 1 }
    }
}

fn cmd_inspect(path: &str) -> i32 {
    let data = match std::fs::read(path) { Ok(d) => d, Err(e) => { eprintln!("{path}: {e}"); return 1; } };
    let name = std::path::Path::new(path).file_name().and_then(|s| s.to_str()).unwrap_or("");
    let got = image::sha256(&data);
    match image::expected_sha256_from_name(name) {
        Some(want) if want == got => println!("sha256   OK (matches the hash in the file name)"),
        Some(_) => { println!("sha256   MISMATCH - do not use this file"); return 1; }
        None => println!("sha256   {} (file name has no hash to compare)", image::hex(&got)),
    }
    match image::parse(&data) {
        Ok(img) => {
            println!("device   {:04x}:{:04x}  version {}.{}.{}  size {} bytes", img.vid, img.pid, img.major, img.minor, img.build, data.len());
            for s in &img.stages {
                println!("stage {}  file 0x{:06x}  {:>7} bytes  flash 0x{:08x}  {}.{}.{}{}{}", s.stage, s.file_offset, s.length, s.flash_addr, s.major, s.minor, s.build,
                    if s.critical() { "  critical (never written)" } else { "" },
                    if image::is_4k_aligned(s) { "" } else { "  (not 4 KB aligned: other flash layout, flashing needs separate research)" });
            }
            0
        }
        Err(e) => { println!("layout   not understood: {e} (this image type may use a different container)"); 0 }
    }
}

fn cmd_catalogue(path: &str) -> i32 {
    let text = if path == "live" {
        match catalogue::fetch_live() { Ok((t, _)) => t, Err(e) => { eprintln!("{e}"); return 1; } }
    } else {
        match std::fs::read_to_string(path) { Ok(t) => t, Err(e) => { eprintln!("{path}: {e}"); return 1; } }
    };
    match catalogue::parse(&text) {
        Ok(c) => {
            println!("base {}   version {}", c.p, c.v);
            for d in &c.d {
                for f in &d.f { println!("{:9} {:18} {}", d.name, d.id, f.p); }
            }
            0
        }
        Err(e) => { eprintln!("cannot read catalogue: {e}"); 1 }
    }
}

fn cmd_fetch(path: &str, out: &str) -> i32 {
    let text = match std::fs::read_to_string(path) { Ok(t) => t, Err(e) => { eprintln!("{path}: {e}"); return 1; } };
    let c = match catalogue::parse(&text) { Ok(c) => c, Err(e) => { eprintln!("{e}"); return 1; } };
    if let Err(e) = std::fs::create_dir_all(out) { eprintln!("{out}: {e}"); return 1; }
    let mut seen = std::collections::BTreeSet::new();
    let mut bad = 0;
    for d in &c.d { for f in &d.f {
        if !seen.insert(f.p.clone()) { continue; }
        if !catalogue::file_name_ok(&f.p) { println!("SKIPPED (unsafe file name)  {}", f.p); bad += 1; continue; }
        let url = catalogue::url_for(&c, &f.p);
        let mut body = Vec::new();
        match ureq::get(&url).call().map_err(|e| catalogue::net_err_hint(&e)).and_then(|r| { r.into_reader().take(16 * 1024 * 1024).read_to_end(&mut body).map_err(|e| e.to_string()) }) {
            Ok(_) => {}
            Err(e) => { println!("FAIL  {}  ({e})", f.p); bad += 1; continue; }
        }
        let ok = image::expected_sha256_from_name(&f.p).map_or(false, |w| w == image::sha256(&body));
        if ok { match std::fs::write(std::path::Path::new(out).join(&f.p), &body) { Ok(()) => println!("OK    {}  {} bytes", f.p, body.len()), Err(e) => { println!("FAIL  {}  could not save the file: {e}", f.p); bad += 1; } } }
        else { println!("HASH MISMATCH (not saved)  {}", f.p); bad += 1; }
    } }
    if bad == 0 { 0 } else { 1 }
}
