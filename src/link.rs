//! The real USB connection to one controller (implements proto::Link).
//! libusb is built in. On Linux the kernel `xpad` driver is detached when we claim the interface and
//! re-attached automatically when the link is dropped.
use crate::proto::Link;
use rusb::{Context, Device, DeviceHandle, Direction, TransferType, UsbContext};
use std::time::{Duration, Instant};

/// Where a controller sits. The port path stays the same when it re-enumerates; the address changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Where { pub bus: u8, pub ports: Vec<u8>, pub address: u8 }

pub struct UsbLink { h: DeviceHandle<Context>, ep_out: u8, ep_in: u8 }

fn where_of(d: &Device<Context>) -> Where {
    Where { bus: d.bus_number(), ports: d.port_numbers().unwrap_or_default(), address: d.address() }
}

fn same_port(a: &Where, b: &Where) -> bool { a.bus == b.bus && a.ports == b.ports && !a.ports.is_empty() }

/// True when `cur` is a fresh enumeration of the controller that was at `prev`:
/// it has gone away and come back, or it came back with a different USB address.
pub fn is_new_session(prev: &Where, cur: &Where, gone: bool) -> bool { gone || cur.address != prev.address }

fn find_all(ctx: &Context, vid: u16, pid: u16) -> Result<Vec<Device<Context>>, String> {
    let mut v = Vec::new();
    for d in ctx.devices().map_err(|e| format!("cannot list USB devices: {e}"))?.iter() {
        if let Ok(desc) = d.device_descriptor() { if desc.vendor_id() == vid && desc.product_id() == pid { v.push(d); } }
    }
    Ok(v)
}

/// The GIP interface (class ff/47/d0, alternate setting 0) and its interrupt OUT and IN endpoints.
fn endpoints(d: &Device<Context>) -> Result<(u8, u8, u8), String> {
    let cfg = d.active_config_descriptor().map_err(|e| format!("cannot read the controller's configuration: {e}"))?;
    for i in cfg.interfaces() {
        for a in i.descriptors() {
            if a.class_code() == 0xff && a.sub_class_code() == 0x47 && a.protocol_code() == 0xd0 && a.setting_number() == 0 {
                let (mut o, mut n) = (None, None);
                for e in a.endpoint_descriptors() {
                    if e.transfer_type() != TransferType::Interrupt { continue; }
                    match e.direction() { Direction::Out => o = o.or(Some(e.address())), Direction::In => n = n.or(Some(e.address())) }
                }
                if let (Some(o), Some(n)) = (o, n) { return Ok((a.interface_number(), o, n)); }
            }
        }
    }
    Err("the controller does not offer the expected data connection".into())
}

/// Names of programs that currently have this USB device open. Linux only, best effort (sees your own processes).
pub fn holders(bus: u8, addr: u8) -> Vec<String> { holders_of(&format!("/dev/bus/usb/{:03}/{:03}", bus, addr)) }

fn holders_of(target: &str) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(procs) = std::fs::read_dir("/proc") {
        for p in procs.flatten() {
            let pid = p.file_name().to_string_lossy().to_string();
            if !pid.chars().all(|c| c.is_ascii_digit()) { continue; }
            let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
            let hit = fds.flatten().any(|f| std::fs::read_link(f.path()).map(|l| l.to_string_lossy() == target).unwrap_or(false));
            if hit {
                let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim().to_string();
                if !name.is_empty() && !names.contains(&name) { names.push(name); }
            }
        }
    }
    names
}

fn open_err(e: rusb::Error) -> String {
    match e {
        rusb::Error::Access => "XPadZap is not allowed to open the controller (install the udev rule, or run with sudo).".into(),
        other => format!("cannot open the controller: {other}"),
    }
}

impl UsbLink {
    fn open(d: &Device<Context>) -> Result<UsbLink, String> {
        let (iface, ep_out, ep_in) = endpoints(d)?;
        let mut h = d.open().map_err(open_err)?;
        let _ = h.set_auto_detach_kernel_driver(true); // not supported everywhere; claim below tells us if it matters
        match h.claim_interface(iface) {
            Ok(()) => {}
            Err(rusb::Error::Busy) => match h.detach_kernel_driver(iface) {
                Ok(()) => h.claim_interface(iface).map_err(|e| format!("cannot claim the controller: {e}"))?,
                Err(_) => {
                    // no kernel driver to release, so another program has the controller open
                    let who = holders(d.bus_number(), d.address());
                    return Err(if who.is_empty() { "another program is using the controller".into() }
                               else { format!("another program is using the controller ({})", who.join(", ")) });
                }
            },
            Err(e) => return Err(format!("cannot claim the controller: {e}")),
        }
        Ok(UsbLink { h, ep_out, ep_in })
    }
}

/// Opens the controller for one session. The first call (`prev` = None) needs exactly one matching controller.
/// Later calls wait for the controller to restart and come back on the same port.
pub fn open_session(vid: u16, pid: u16, prev: Option<&Where>, wait: Duration) -> Result<(UsbLink, Where), String> {
    let ctx = Context::new().map_err(|e| format!("cannot start USB: {e}"))?;
    let prev = match prev {
        None => {
            let mut v = find_all(&ctx, vid, pid)?;
            return match v.len() {
                0 => Err("the controller is not connected".into()),
                1 => { let d = v.remove(0); let w = where_of(&d); Ok((UsbLink::open(&d)?, w)) }
                _ => Err("more than one matching controller is connected: unplug the others".into()),
            };
        }
        Some(p) => p,
    };
    let deadline = Instant::now() + wait;
    let (mut gone, mut last_err) = (false, String::new());
    while Instant::now() < deadline {
        let devs = find_all(&ctx, vid, pid)?;
        // Without a known port the controller can only be recognised when it is the only one: never guess between two.
        let devs = if prev.ports.is_empty() && devs.len() > 1 { Vec::new() } else { devs };
        let here = devs.into_iter().find(|d| { let w = where_of(d); if prev.ports.is_empty() { true } else { same_port(prev, &w) } });
        match here {
            None => gone = true,
            Some(d) => {
                let w = where_of(&d);
                if is_new_session(prev, &w, gone) {
                    std::thread::sleep(Duration::from_millis(300)); // let the system finish configuring it
                    match UsbLink::open(&d) { Ok(l) => return Ok((l, w)), Err(e) => last_err = e }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(if last_err.is_empty() { "the controller did not come back after restarting".into() } else { format!("the controller came back but could not be opened: {last_err}") })
}

/// After the last restart: wait for the controller to reappear on its port and return the firmware version it reports ("5.23").
pub fn wait_version(vid: u16, pid: u16, prev: &Where, wait: Duration) -> Result<String, String> {
    let ctx = Context::new().map_err(|e| format!("cannot start USB: {e}"))?;
    let deadline = Instant::now() + wait;
    let mut gone = false;
    while Instant::now() < deadline {
        let devs = find_all(&ctx, vid, pid)?;
        match devs.into_iter().find(|d| prev.ports.is_empty() || same_port(prev, &where_of(d))) {
            None => gone = true,
            Some(d) => {
                if is_new_session(prev, &where_of(&d), gone) {
                    std::thread::sleep(Duration::from_millis(500));
                    if let Ok(desc) = d.device_descriptor() {
                        let v = desc.device_version();
                        let bcd = ((v.major() as u16) << 8) | ((v.minor() as u16) << 4) | v.sub_minor() as u16;
                        return Ok(crate::usb::bcd_version(bcd));
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err("the controller did not reappear after its final restart".into())
}

impl Link for UsbLink {
    fn real_time(&self) -> bool { true }
    fn send(&mut self, pkt: &[u8]) -> Result<(), String> {
        for attempt in 0..2 {
            match self.h.write_interrupt(self.ep_out, pkt, Duration::from_secs(2)) {
                Ok(n) if n == pkt.len() => return Ok(()),
                Ok(n) => return Err(format!("USB write was cut short ({n} of {} bytes)", pkt.len())),
                // a stalled endpoint is cleared once, as the Windows driver does on its own
                Err(rusb::Error::Pipe) if attempt == 0 => { let _ = self.h.clear_halt(self.ep_out); }
                Err(e) => return Err(format!("USB write failed: {e}")),
            }
        }
        Err("USB write failed: endpoint stalled".into())
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        let mut buf = [0u8; 512];
        for attempt in 0..2 {
            match self.h.read_interrupt(self.ep_in, &mut buf, timeout.max(Duration::from_millis(1))) {
                Ok(n) => return Ok(Some(buf[..n].to_vec())),
                Err(rusb::Error::Timeout) => return Ok(None),
                Err(rusb::Error::Pipe) if attempt == 0 => { let _ = self.h.clear_halt(self.ep_in); }
                Err(e) => return Err(format!("USB read failed: {e}")),
            }
        }
        Err("USB read failed: endpoint stalled".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn w(addr: u8) -> Where { Where { bus: 1, ports: vec![2], address: addr } }
    #[test]
    fn spots_a_system_with_no_xbox_driver() {
        let t = std::env::temp_dir().join(format!("xpz-drv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(t.join("bus/usb/drivers/usbhid")).unwrap();
        std::fs::create_dir_all(t.join("module/joydev")).unwrap();
        assert!(!xbox_driver_present_at(&t));
        std::fs::create_dir_all(t.join("module/xpad")).unwrap();
        assert!(xbox_driver_present_at(&t));
        let _ = std::fs::remove_dir_all(&t);
        assert!(xbox_driver_present_at(std::path::Path::new("/definitely/not/here")));
    }
    #[test]
    fn new_session_detection() {
        assert!(!is_new_session(&w(5), &w(5), false)); // still the old device (reset not done yet)
        assert!(is_new_session(&w(5), &w(6), false));  // came back with a new address
        assert!(is_new_session(&w(5), &w(5), true));   // went away and returned (address reused)
    }
    #[test]
    fn finds_the_program_holding_a_file_open() {
        let path = std::env::temp_dir().join("xpadzap-holder-test");
        let _f = std::fs::File::create(&path).unwrap();
        let who = holders_of(&path.to_string_lossy());
        assert!(!who.is_empty(), "this process holds the file open, so it must be listed");
        drop(_f);
        assert!(holders_of(&path.to_string_lossy()).is_empty());
        let _ = std::fs::remove_file(&path);
    }
    #[test]
    fn same_port_needs_a_port_path() {
        assert!(same_port(&w(5), &w(9)));
        let root = Where { bus: 1, ports: vec![], address: 3 };
        assert!(!same_port(&root, &root));
    }
}

// ---------- what the kernel driver is doing with the controller (Linux, read-only) ----------

/// One USB interface of a controller as the kernel sees it: its sysfs name, whether it is the GIP data interface
/// (class ff/47/d0), and the driver bound to it (None = nothing is bound, so there is no input device).
#[derive(Clone, Debug, PartialEq)]
pub struct IfaceState { pub name: String, pub gip: bool, pub driver: Option<String>, pub input: bool, pub bus: u8, pub address: u8 }

fn read_trim(p: &std::path::Path) -> String { std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default() }

/// Interfaces of every connected controller with this VID/PID, from sysfs. Empty on other systems or when it is not connected.
pub fn driver_state(vid: u16, pid: u16) -> Vec<IfaceState> { driver_state_at(std::path::Path::new("/sys/bus/usb/devices"), vid, pid) }

fn driver_state_at(root: &std::path::Path, vid: u16, pid: u16) -> Vec<IfaceState> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else { return out };
    let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    names.sort();
    for dev in names.iter().filter(|n| !n.contains(':')) {
        let d = root.join(dev);
        if read_trim(&d.join("idVendor")) != format!("{vid:04x}") || read_trim(&d.join("idProduct")) != format!("{pid:04x}") { continue; }
        let bus: u8 = read_trim(&d.join("busnum")).parse().unwrap_or(0);
        let address: u8 = read_trim(&d.join("devnum")).parse().unwrap_or(0);
        for i in names.iter().filter(|n| n.starts_with(&format!("{dev}:"))) {
            let p = root.join(i);
            let gip = read_trim(&p.join("bInterfaceClass")) == "ff" && read_trim(&p.join("bInterfaceSubClass")) == "47" && read_trim(&p.join("bInterfaceProtocol")) == "d0";
            let driver = std::fs::read_link(p.join("driver")).ok().and_then(|l| l.file_name().map(|n| n.to_string_lossy().to_string()));
            // the game controller (evdev) the system made for this interface, if any: <iface>/input/inputN/eventM
            let input = std::fs::read_dir(p.join("input")).map(|rd| rd.flatten().any(|n| std::fs::read_dir(n.path()).map(|r| r.flatten().any(|e| e.file_name().to_string_lossy().starts_with("event"))).unwrap_or(false))).unwrap_or(false);
            out.push(IfaceState { name: i.clone(), gip, driver, input, bus, address });
        }
    }
    out
}


/// Is any Xbox controller driver (xpad, xone, Valve's xbox-gip) loaded or built in? `sys` is /sys. Where /sys has no USB driver list at all
/// (not Linux), answers true so nothing is flagged. A live USB image whose kernel has no such driver answers false.
pub fn xbox_driver_present_at(sys: &std::path::Path) -> bool {
    let names = |dir: &str| -> Option<Vec<String>> { std::fs::read_dir(sys.join(dir)).ok().map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_lowercase()).collect()) };
    let Some(usb) = names("bus/usb/drivers") else { return true };
    let hit = |n: &String| n.contains("xpad") && !n.contains("xpadneo") || n.contains("xone") || n.contains("xbox") || n.contains("gip");
    usb.iter().any(hit) || names("module").map_or(false, |m| m.iter().any(hit)) || sys.join("bus/gip").exists()
}
pub fn xbox_driver_present() -> bool { xbox_driver_present_at(std::path::Path::new("/sys")) }

/// True when the system has made a game controller (input device) for the controller's data interface.
pub fn input_ready(vid: u16, pid: u16) -> bool {
    let st = driver_state(vid, pid);
    st.iter().any(|i| i.gip && i.driver.is_some() && i.input) || class_input_ready_at(std::path::Path::new("/sys/class/input"), vid, pid)
}

/// The same question answered from /sys/class/input: some input device carries this vendor and product id.
/// The xone driver (Bazzite, some Arch and Nobara setups) puts its controller on its own bus instead of under the USB interface, so the check above cannot see it.
fn class_input_ready_at(root: &std::path::Path, vid: u16, pid: u16) -> bool {
    let (v, p) = (format!("{vid:04x}"), format!("{pid:04x}"));
    let Ok(rd) = std::fs::read_dir(root) else { return false };
    rd.flatten().any(|e| {
        let n = e.file_name().to_string_lossy().to_string();
        n.starts_with("input") && read_trim(&e.path().join("id/vendor")).eq_ignore_ascii_case(&v) && read_trim(&e.path().join("id/product")).eq_ignore_ascii_case(&p)
    })
}

/// Waits until `input_ready`, at most `max`.
pub fn wait_input(vid: u16, pid: u16, max: Duration) -> bool {
    let end = Instant::now() + max;
    while Instant::now() < end {
        if input_ready(vid, pid) { return true; }
        std::thread::sleep(Duration::from_millis(200));
    }
    input_ready(vid, pid)
}

#[cfg(test)]
mod sysfs_tests {
    use super::*;
    fn w(p: &std::path::Path, t: &str) { std::fs::create_dir_all(p.parent().unwrap()).unwrap(); std::fs::write(p, t).unwrap(); }
    #[test]
    fn reads_driver_and_input_node_from_sysfs() {
        let root = std::env::temp_dir().join(format!("xpz-sysfs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dev = root.join("1-2");
        w(&dev.join("idVendor"), "045e\n"); w(&dev.join("idProduct"), "0b12\n"); w(&dev.join("busnum"), "1\n"); w(&dev.join("devnum"), "7\n");
        let i0 = root.join("1-2:1.0");
        w(&i0.join("bInterfaceClass"), "ff\n"); w(&i0.join("bInterfaceSubClass"), "47\n"); w(&i0.join("bInterfaceProtocol"), "d0\n");
        std::fs::create_dir_all(root.join("drivers/xpad")).unwrap();
        // bound to xpad but no input node yet
        std::os::unix::fs::symlink(root.join("drivers/xpad"), i0.join("driver")).unwrap();
        let st = driver_state_at(&root, 0x045e, 0x0b12);
        assert_eq!(st.len(), 1);
        assert!(st[0].gip && st[0].driver.as_deref() == Some("xpad") && !st[0].input && st[0].bus == 1 && st[0].address == 7);
        // the system makes the game controller
        std::fs::create_dir_all(i0.join("input/input23/event9")).unwrap();
        assert!(driver_state_at(&root, 0x045e, 0x0b12)[0].input);
        // another model is not picked up
        assert!(driver_state_at(&root, 0x045e, 0x02ea).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn finds_a_controller_made_by_another_driver_in_class_input() {
        let root = std::env::temp_dir().join(format!("xpz-classinput-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        assert!(!class_input_ready_at(&root, 0x045e, 0x0b12));   // folder missing
        w(&root.join("input3/id/vendor"), "045e\n"); w(&root.join("input3/id/product"), "028e\n");   // Steam's virtual pad: a different product
        assert!(!class_input_ready_at(&root, 0x045e, 0x0b12));
        w(&root.join("input9/id/vendor"), "045E\n"); w(&root.join("input9/id/product"), "0b12\n");   // xone / xpadneo style node
        assert!(class_input_ready_at(&root, 0x045e, 0x0b12));
        assert!(!class_input_ready_at(&root, 0x045e, 0x02ea));
        let _ = std::fs::remove_dir_all(&root);
    }
}
