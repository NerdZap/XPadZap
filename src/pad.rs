//! Controller tester: reads the controller's buttons, sticks and triggers and can make it vibrate.
//!   xpadzap pad [pid-hex]   -> JSON lines on stdout: {"event":"ready",...}, then {"state":{...}} whenever something changes.
//! Commands on stdin (one JSON object per line): {"rumble":{"strong":0-65535,"weak":0-65535,"ms":400}} or {"quit":true}.
//! Linux only for now (evdev: no extra driver or permission beyond what a game needs).
use serde_json::{json, Value};

/// Raw axis value to 0..1 (triggers) or -1..1 (sticks).
pub fn norm(v: i32, min: i32, max: i32, signed: bool) -> f64 {
    if max <= min { return 0.0; }
    let t = ((v - min) as f64 / (max - min) as f64).clamp(0.0, 1.0);
    if signed { t * 2.0 - 1.0 } else { t }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct State {
    pub buttons: Vec<&'static str>,
    pub lx: f64, pub ly: f64, pub rx: f64, pub ry: f64, pub lt: f64, pub rt: f64,
    pub dx: i32, pub dy: i32,
}

pub fn button_name(code: u16) -> Option<&'static str> {
    Some(match code {
        0x130 => "A", 0x131 => "B", 0x133 => "X", 0x134 => "Y",
        0x136 => "LB", 0x137 => "RB", 0x13a => "View", 0x13b => "Menu", 0x13c => "Guide",
        0x13d => "LS", 0x13e => "RS",
        _ => return None,
    })
}

/// Every button the tester draws, with its evdev code.
pub const ALL_BUTTONS: [u16; 11] = [0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13a, 0x13b, 0x13c, 0x13d, 0x13e];

/// Names of drawn buttons the input device does not declare at all (so it can never report them), given a "declared?" test.
pub fn undeclared_buttons(declared: impl Fn(u16) -> bool) -> Vec<&'static str> {
    ALL_BUTTONS.iter().filter(|c| !declared(**c)).filter_map(|c| button_name(*c)).collect()
}

/// A key code the tester does not draw (and that is not one of the four d-pad button codes).
pub fn is_unmapped_key(code: u16) -> bool { button_name(code).is_none() && !(0x220..=0x223).contains(&code) }

impl State {
    pub fn set_button(&mut self, code: u16, down: bool) {
        // some drivers report the d-pad as four buttons instead of a hat
        match code {
            0x220 => { self.dy = if down { -1 } else if self.dy == -1 { 0 } else { self.dy }; return; }
            0x221 => { self.dy = if down { 1 } else if self.dy == 1 { 0 } else { self.dy }; return; }
            0x222 => { self.dx = if down { -1 } else if self.dx == -1 { 0 } else { self.dx }; return; }
            0x223 => { self.dx = if down { 1 } else if self.dx == 1 { 0 } else { self.dx }; return; }
            _ => {}
        }
        if let Some(n) = button_name(code) {
            let has = self.buttons.contains(&n);
            if down && !has { self.buttons.push(n); }
            if !down && has { self.buttons.retain(|b| *b != n); }
        }
    }
    /// `code` is the evdev axis number; `min`/`max` its range.
    pub fn set_axis(&mut self, code: u16, v: i32, min: i32, max: i32) {
        match code {
            0 => self.lx = norm(v, min, max, true), 1 => self.ly = norm(v, min, max, true),
            3 => self.rx = norm(v, min, max, true), 4 => self.ry = norm(v, min, max, true),
            2 => self.lt = norm(v, min, max, false), 5 => self.rt = norm(v, min, max, false),
            16 => self.dx = v.signum(), 17 => self.dy = v.signum(),
            _ => {}
        }
    }
    pub fn to_json(&self) -> Value {
        let r = |x: f64| (x * 1000.0).round() / 1000.0;
        json!({"state": {"buttons": self.buttons, "lx": r(self.lx), "ly": r(self.ly), "rx": r(self.rx), "ry": r(self.ry),
                          "lt": r(self.lt), "rt": r(self.rt), "dx": self.dx, "dy": self.dy}})
    }
}

pub struct Cand { pub vid: u16, pub pid: u16, pub gamepad: bool, pub name: String }

/// Which input device to read. Prefer the real controller (same product id); otherwise any Microsoft game pad
/// (for example the virtual pad Steam creates).
pub fn pick(cands: &[Cand], want_pid: Option<u16>) -> Option<usize> {
    let mut best: Option<(u8, usize)> = None;
    for (i, c) in cands.iter().enumerate() {
        if c.vid != 0x045e || !c.gamepad { continue; }
        let score = if want_pid == Some(c.pid) { 2 } else { 1 };
        if best.map_or(true, |(s, _)| score > s) { best = Some((score, i)); }
    }
    best.map(|(_, i)| i)
}

#[cfg(not(target_os = "linux"))]
pub fn run(_pid: Option<u16>) -> i32 {
    println!("{}", json!({"error": "the controller test is only available on Linux for now"}));
    1
}

#[cfg(target_os = "linux")]
pub fn run(want_pid: Option<u16>) -> i32 {
    use evdev::{FFEffectData, FFEffectKind, FFReplay, FFTrigger};
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::time::{Duration, Instant};

    fn line(v: Value) { let mut o = std::io::stdout().lock(); if writeln!(o, "{v}").is_err() { std::process::exit(0); } let _ = o.flush(); } // closed window: stop quietly

    fn look(want_pid: Option<u16>) -> (Vec<(std::path::PathBuf, evdev::Device)>, Vec<Cand>, Option<usize>) {
        let devs: Vec<(std::path::PathBuf, evdev::Device)> = evdev::enumerate().collect();
        let cands: Vec<Cand> = devs.iter().map(|(_, d)| Cand {
            vid: d.input_id().vendor(), pid: d.input_id().product(),
            gamepad: d.supported_keys().map_or(false, |k| k.contains(evdev::Key::BTN_SOUTH)) && d.supported_absolute_axes().map_or(false, |a| a.contains(evdev::AbsoluteAxisType::ABS_X)),
            name: d.name().unwrap_or("").to_string(),
        }).collect();
        let idx = pick(&cands, want_pid);
        (devs, cands, idx)
    }
    let (mut devs, cands, found) = look(want_pid);
    let idx = match found {
        Some(i) => i,
        None => {
            let any = !devs.is_empty();
            // read-only look at what the system is doing with the controller, for the log
            let st = want_pid.map(|p| crate::link::driver_state(0x045e, p)).unwrap_or_default();
            let gip = st.iter().find(|i| i.gip);
            let seen: Vec<String> = cands.iter().filter(|c| c.vid == 0x045e).map(|c| format!("{} {:04x}:{:04x}{}", c.name, c.vid, c.pid, if c.gamepad { "" } else { " (not a pad)" })).collect();
            let detail = format!("usb={} driver={} input_node={} microsoft_inputs=[{}] inputs_opened={}", !st.is_empty(), gip.and_then(|i| i.driver.clone()).unwrap_or_else(|| "none".into()),
                                 gip.map_or(false, |i| i.input), seen.join("; "), devs.len());
            let text = if gip.and_then(|i| i.driver.as_deref()) == Some("usbfs") {
                let who = gip.map(|i| crate::link::holders(i.bus, i.address)).unwrap_or_default();
                format!("another program has taken hold of the controller{}, so the system cannot read it", if who.is_empty() { String::new() } else { format!(" ({})", who.join(", ")) })
            } else if gip.map_or(false, |i| i.driver.is_none()) && !crate::link::xbox_driver_present() {
                "this system has no Xbox controller driver loaded (xpad or xone), so no game controller can be made for it. Some live USB images are built that way; an installed system normally has one".to_string()
            } else if gip.map_or(false, |i| !i.input) {
                "the controller is connected, but the system has not made a game controller for it. Unplug it and plug it back in.".to_string()
            } else if any { "no Xbox controller input found. If the controller is plugged in, it may need a moment, or the system may not allow reading it (input permission).".to_string() }
            else { "cannot read any input devices. The system may not allow it (input permission).".to_string() };
            line(json!({"error": text, "detail": detail}));
            return 1;
        }
    };
    let (path, mut dev) = devs.swap_remove(idx);
    drop(devs);
    let name = cands[idx].name.clone();
    let rumble = dev.supported_ff().map_or(false, |f| f.contains(evdev::FFEffectType::FF_RUMBLE));
    let fd = dev.as_raw_fd();
    unsafe { let fl = libc::fcntl(fd, libc::F_GETFL); libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK); }

    let mut st = State::default();
    if let Ok(keys) = dev.get_key_state() { for k in keys.iter() { st.set_button(k.code(), true); } }
    if let Ok(abs) = dev.get_abs_state() { for (code, a) in abs.iter().enumerate() { st.set_axis(code as u16, a.value, a.minimum, a.maximum); } }
    // what the driver says this input device can report (for the log: a button it never declares can never light up)
    let missing = undeclared_buttons(|c| dev.supported_keys().map_or(false, |k| k.contains(evdev::Key::new(c))));
    let declared: Vec<String> = dev.supported_keys().map(|k| k.iter().map(|x| format!("{:x}", x.code())).collect()).unwrap_or_default();
    let bus = dev.input_id().bus_type().0;
    line(json!({"event":"ready","name":name,"path":path.to_string_lossy(),"rumble":rumble,"pid":format!("{:04x}", cands[idx].pid),
                "bus":bus,"missing":missing,"keys":declared.join(" ")}));
    line(st.to_json());

    // axis ranges once
    let ranges: Vec<(i32, i32)> = match dev.get_abs_state() { Ok(a) => a.iter().map(|x| (x.minimum, x.maximum)).collect(), Err(_) => vec![(0, 1); 64] };
    let mut last_sent = st.clone();
    let mut last_time = Instant::now();
    let mut effect: Option<evdev::FFEffect> = None;
    let mut inbuf = String::new();
    let mut unmapped: Vec<u16> = Vec::new(); // key codes seen that we do not draw, each reported once
    let stdin_fd = 0;
    loop {
        let mut fds = [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: stdin_fd, events: libc::POLLIN, revents: 0 }];
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, 40) };
        if n < 0 { continue; }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 { line(json!({"error":"the controller was disconnected"})); return 1; }
        if fds[0].revents & libc::POLLIN != 0 {
            match dev.fetch_events() {
                Ok(it) => for ev in it {
                    match ev.event_type().0 {
                        1 => {
                            if is_unmapped_key(ev.code()) && !unmapped.contains(&ev.code()) { unmapped.push(ev.code()); line(json!({"event":"unmapped_key","code":format!("{:x}", ev.code())})); }
                            st.set_button(ev.code(), ev.value() != 0)
                        }
                        3 => { let (mn, mx) = ranges.get(ev.code() as usize).copied().unwrap_or((0, 1)); st.set_axis(ev.code(), ev.value(), mn, mx) }
                        _ => {}
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => { line(json!({"error":"the controller was disconnected"})); return 1; }
            }
        }
        if st != last_sent && last_time.elapsed() >= Duration::from_millis(16) {
            line(st.to_json()); last_sent = st.clone(); last_time = Instant::now();
        }
        if fds[1].revents & libc::POLLHUP != 0 && fds[1].revents & libc::POLLIN == 0 { return 0; } // the app closed
        if fds[1].revents & libc::POLLIN != 0 {
            let mut buf = [0u8; 512];
            let k = unsafe { libc::read(stdin_fd, buf.as_mut_ptr() as *mut _, buf.len()) };
            if k <= 0 { return 0; }
            inbuf.push_str(&String::from_utf8_lossy(&buf[..k as usize]));
            while let Some(p) = inbuf.find('\n') {
                let cmd: String = inbuf.drain(..=p).collect();
                let Ok(v) = serde_json::from_str::<Value>(cmd.trim()) else { continue };
                if v.get("quit").is_some() { return 0; }
                if let Some(r) = v.get("rumble") {
                    if !rumble { line(json!({"event":"no_rumble"})); continue; }
                    let g = |k: &str, d: u64| r.get(k).and_then(|x| x.as_u64()).unwrap_or(d);
                    let (strong, weak, ms) = (g("strong", 0).min(65535) as u16, g("weak", 0).min(65535) as u16, g("ms", 400).clamp(50, 3000) as u16);
                    effect = None; // erase the previous effect first
                    match dev.upload_ff_effect(FFEffectData { direction: 0, trigger: FFTrigger::default(), replay: FFReplay { length: ms, delay: 0 },
                                                              kind: FFEffectKind::Rumble { strong_magnitude: strong, weak_magnitude: weak } }) {
                        Ok(mut e) => { match e.play(1) { Ok(()) => line(json!({"event":"rumbled"})), Err(x) => line(json!({"event":"rumble_failed","text":x.to_string()})) } effect = Some(e); }
                        Err(x) => line(json!({"event":"rumble_failed","text":x.to_string()})),
                    }
                }
            }
        }
    }
    #[allow(unreachable_code)] { let _ = &effect; 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn axis_scaling() {
        assert_eq!(norm(-32768, -32768, 32767, true), -1.0);
        assert_eq!(norm(32767, -32768, 32767, true), 1.0);
        assert!(norm(0, -32768, 32767, true).abs() < 0.001);
        assert_eq!(norm(0, 0, 1023, false), 0.0);
        assert_eq!(norm(1023, 0, 1023, false), 1.0);
        assert_eq!(norm(5, 0, 0, false), 0.0); // broken range must not divide by zero
    }
    #[test]
    fn buttons_and_dpad() {
        let mut s = State::default();
        s.set_button(0x130, true); s.set_button(0x136, true);
        assert_eq!(s.buttons, vec!["A", "LB"]);
        s.set_button(0x130, false);
        assert_eq!(s.buttons, vec!["LB"]);
        s.set_axis(16, -1, -1, 1); s.set_axis(17, 1, -1, 1);
        assert_eq!((s.dx, s.dy), (-1, 1));
        s.set_button(0x220, true); assert_eq!(s.dy, -1);
        s.set_button(0x220, false); assert_eq!(s.dy, 0);
    }
    #[test]
    fn reports_buttons_the_driver_does_not_declare() {
        assert!(undeclared_buttons(|_| true).is_empty());
        let no_shoulders = undeclared_buttons(|c| !matches!(c, 0x136 | 0x137 | 0x13d | 0x13e));
        assert_eq!(no_shoulders, vec!["LB", "RB", "LS", "RS"]);
        assert!(is_unmapped_key(0x138) && is_unmapped_key(0x132) && !is_unmapped_key(0x136) && !is_unmapped_key(0x221));
    }
    #[test]
    fn json_shape() {
        let mut s = State::default();
        s.set_axis(2, 1023, 0, 1023);
        let j = s.to_json();
        assert_eq!(j["state"]["lt"], 1.0);
        assert_eq!(j["state"]["dx"], 0);
    }
    #[test]
    fn picks_the_real_pad_over_steams_virtual_pad() {
        let c = |pid, gp| Cand { vid: 0x045e, pid, gamepad: gp, name: String::new() };
        let list = vec![c(0x028e, true), c(0x02ea, true), c(0x02ea, false)];
        assert_eq!(pick(&list, Some(0x02ea)), Some(1));
        assert_eq!(pick(&list, None), Some(0));
        assert_eq!(pick(&[Cand { vid: 0x1234, pid: 1, gamepad: true, name: String::new() }], None), None);
    }
}
