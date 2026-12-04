//! Read-only USB discovery (libusb is built in; no system packages needed).
use rusb::UsbContext;

pub struct Found {
    pub bus: u8,
    pub address: u8,
    pub vid: u16,
    pub pid: u16,
    pub bcd: u16,
    pub product: Option<String>,
    pub readable: bool,
}

pub fn bcd_version(bcd: u16) -> String { format!("{}.{}", bcd >> 8, bcd & 0xff) }

pub fn list_microsoft() -> Result<Vec<Found>, String> {
    let ctx = rusb::Context::new().map_err(|e| e.to_string())?;
    let mut v = Vec::new();
    for d in ctx.devices().map_err(|e| e.to_string())?.iter() {
        let desc = match d.device_descriptor() { Ok(x) => x, Err(_) => continue };
        if desc.vendor_id() != 0x045e { continue; }
        let ver = desc.device_version();
        let bcd = ((ver.major() as u16) << 8) | ((ver.minor() as u16) << 4) | ver.sub_minor() as u16;
        let (product, readable) = match d.open() {
            Ok(h) => (h.read_product_string_ascii(&desc).ok(), true),
            Err(_) => (None, false),
        };
        v.push(Found { bus: d.bus_number(), address: d.address(), vid: desc.vendor_id(), pid: desc.product_id(), bcd, product, readable });
    }
    Ok(v)
}

/// Xbox accessories: Microsoft devices that speak GIP (vendor class 0xff/0x47/0xd0) or have a known PID.
pub fn list_xbox() -> Result<Vec<Found>, String> {
    let ctx = rusb::Context::new().map_err(|e| e.to_string())?;
    let mut v = Vec::new();
    for d in ctx.devices().map_err(|e| e.to_string())?.iter() {
        let desc = match d.device_descriptor() { Ok(x) => x, Err(_) => continue };
        if desc.vendor_id() != 0x045e { continue; }
        let gip = d.active_config_descriptor().map(|c| c.interfaces().any(|i| i.descriptors().any(|a| a.class_code() == 0xff && a.sub_class_code() == 0x47 && a.protocol_code() == 0xd0))).unwrap_or(false);
        if !gip && crate::known::model_for_pid(desc.product_id()).is_none() { continue; }
        let ver = desc.device_version();
        let bcd = ((ver.major() as u16) << 8) | ((ver.minor() as u16) << 4) | ver.sub_minor() as u16;
        let (product, readable) = match d.open() { Ok(h) => (h.read_product_string_ascii(&desc).ok(), true), Err(_) => (None, false) };
        v.push(Found { bus: d.bus_number(), address: d.address(), vid: desc.vendor_id(), pid: desc.product_id(), bcd, product, readable });
    }
    Ok(v)
}
