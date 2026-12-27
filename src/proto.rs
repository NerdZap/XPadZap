//! Host side of the firmware update, decoded from USB captures of the Xbox Accessories app
//! (CRET / Xbox One S controller, 5.23.6 <-> 3.1.1221, both directions, 10 sessions).
//! Nothing in here talks to real hardware: it works against the `Link` trait, so it can be replayed
//! against a simulated controller (see the tests) before any USB write is ever enabled.
//!
//! Message layout (all little endian):
//!   firmware command  0c 30 <seq> <len> <payload>        host -> device, device answers the same way
//!     payload 00                       info request          (first session only)
//!     payload 01 <stage u32>           query stage version   -> 01 00 <stage> <major u16> <minor u16> <build u32>
//!     payload 02 <stage> <addr> <len> <ver 8 bytes>   begin stage -> 02 <status>  (00 ok, 03 "reboot first")
//!     payload 03 <addr u32> <0x1000>   block begin           -> 03 00 <SHA-1 of the 4 KB the device holds there>
//!     data message (4104 bytes: u32 4 (constant), addr u32, 4096 data) chunked by gip.rs, then 04 00 from the device
//!     payload 05                       commit                -> 05 03
//!   05 20 <seq> 01 00 power on, 05 20 <seq> 01 07 reset (device re-enumerates on USB)
//!   0d 20 <seq> 05 00 <microseconds u32> host clock, about every 500 ms while data is flowing
//!   01 20 <dev seq> 09 00 0c 20 <len u16> 00 00 00 00   ack for every device message
//! Every message of a session takes the next number of one 8-bit host counter.

use crate::{gip, image};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, Instant};

/// Set by a termination signal. The update only stops at safe points (before starting the next stage), never in the middle of one.
pub static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn stop_requested() -> bool { STOP.load(std::sync::atomic::Ordering::SeqCst) }

pub trait Link {
    fn send(&mut self, pkt: &[u8]) -> Result<(), String>;
    /// One packet from the device, or None if nothing arrived within `timeout`.
    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String>;
    /// True for a real controller: enables the short real-world pauses seen in the captures (the simulator skips them).
    fn real_time(&self) -> bool { false }
}


// ---- packet trace: every packet of an update, kept in memory and written to a file when an update fails ----
const TRACE_CAP: usize = 80_000;
static TRACE: std::sync::Mutex<Vec<(u64, u8, Vec<u8>)>> = std::sync::Mutex::new(Vec::new());
static TRACE_T0: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
static TRACE_NOTES: std::sync::Mutex<Vec<(u64, String)>> = std::sync::Mutex::new(Vec::new());

fn trace_us() -> u64 {
    let mut t = TRACE_T0.lock().unwrap_or_else(|e| e.into_inner());
    let t0 = *t.get_or_insert_with(Instant::now);
    t0.elapsed().as_micros() as u64
}
/// Start a new trace (called at the start of an update).
pub fn trace_reset() {
    *TRACE_T0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    TRACE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    TRACE_NOTES.lock().unwrap_or_else(|e| e.into_inner()).clear();
}
pub fn trace_note(text: &str) {
    let us = trace_us();
    TRACE_NOTES.lock().unwrap_or_else(|e| e.into_inner()).push((us, text.to_string()));
}
fn trace_pkt(dir: u8, p: &[u8]) {
    let us = trace_us();
    let mut t = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    if t.len() >= TRACE_CAP { t.drain(0..TRACE_CAP / 4); }
    t.push((us, dir, p.to_vec()));
}
/// The trace as text: one line per packet, `<seconds> > <hex>` host to device and `<seconds> < <hex>` device to host,
/// with notes (connection starts, errors) in between.
pub fn trace_text() -> String {
    let t = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    let n = TRACE_NOTES.lock().unwrap_or_else(|e| e.into_inner());
    let mut rows: Vec<(u64, String)> = Vec::with_capacity(t.len() + n.len());
    for (us, d, p) in t.iter() { rows.push((*us, format!("{:10.6} {} {}", *us as f64 / 1e6, if *d == b'S' { '>' } else { '<' }, image::hex(p)))); }
    for (us, s) in n.iter() { rows.push((*us, format!("{:10.6} # {}", *us as f64 / 1e6, s))); }
    rows.sort_by_key(|r| r.0);
    let mut out = String::new();
    for (_, l) in rows { out.push_str(&l); out.push('\n'); }
    out
}

/// Wraps a link and records every packet that crosses it.
struct Traced<'a, L: Link> { inner: &'a mut L }
impl<'a, L: Link> Link for Traced<'a, L> {
    fn send(&mut self, pkt: &[u8]) -> Result<(), String> { trace_pkt(b'S', pkt); self.inner.send(pkt) }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        let r = self.inner.recv(timeout)?;
        if let Some(p) = &r { trace_pkt(b'R', p); }
        Ok(r)
    }
    fn real_time(&self) -> bool { self.inner.real_time() }
}

// Pauses the official Accessories app makes (measured in its captures); XPadZap used to send everything back to back.
const PAUSE_AFTER_HASH: Duration = Duration::from_millis(76);   // after the controller's hash reply, before the data of a block
const PAUSE_AFTER_STATUS: Duration = Duration::from_millis(90); // after a block was accepted, before asking for the next one
const PAUSE_AFTER_WINDOW_ACK: Duration = Duration::from_millis(8);
const PAUSE_BEFORE_END_MARK: Duration = Duration::from_millis(12);

/// The official app sends its host clock message (`0d 20`) only while it writes the older 3.x images of the One S, and none
/// while it writes any 5.x image (One S 5.23 and Series X|S, all captured sessions). Do the same.
pub fn timestamps_wanted(stages: &[PlanStage]) -> bool { stages.first().map_or(true, |s| s.ver.0 < 5) }

/// What the host did, in order. Used by the replay tests and for the log in the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Info,
    Query(u32),
    Begin { stage: u32, addr: u32, len: u32, ver: (u16, u16, u32) },
    BlockBegin(u32),
    Data { addr: u32, sha256: String },
    Commit,
    Reset(u8),
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Op::Info => write!(f, "INFO"),
            Op::Query(s) => write!(f, "Q {s}"),
            Op::Begin { stage, addr, len, ver } => write!(f, "BEGIN {stage} {addr:x} {len} {}.{}.{}", ver.0, ver.1, ver.2),
            Op::BlockBegin(a) => write!(f, "BLK {a:x}"),
            Op::Data { addr, sha256 } => write!(f, "DATA {addr:x} {sha256}"),
            Op::Commit => write!(f, "COMMIT"),
            Op::Reset(a) => write!(f, "RESET {a}"),
        }
    }
}

pub struct PlanStage<'a> {
    pub stage: u32,
    pub addr: u32,
    pub len: u32,
    pub ver: (u16, u16, u32),
    pub data: &'a [u8],
}

/// Stages the app flashes, in the order of the image's stage table. Parts the image flags as critical (the boot code at
/// 0x10000000) are never queried or written by Windows or by the official app, so they are skipped here too.
pub fn plan(data: &[u8]) -> Result<Vec<PlanStage<'_>>, String> {
    let img = image::parse(data)?;
    let problems = image::layout_problems(&img, "");
    if !problems.is_empty() { return Err(format!("this image has a layout XPadZap will not write: {}", problems.join("; "))); }
    let mut out = Vec::new();
    for s in &img.stages {
        if s.critical() { continue; }
        if !image::is_4k_aligned(s) { return Err(format!("stage {} is not 4 KB aligned: other flash layout, not supported", s.stage)); }
        out.push(PlanStage { stage: s.stage, addr: s.flash_addr, len: s.length, ver: (s.major, s.minor, s.build), data: image::stage_bytes(data, s) });
    }
    if out.is_empty() { return Err("image has no flashable stages".into()); }
    Ok(out)
}

// ---- faults: what went wrong, what state the controller is in, what to do next (for the app, the log and bug reports) ----

/// How far an update got on the controller when it stopped. Decides the advice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// nothing has been written to the controller in this update
    Untouched,
    /// one or more earlier parts were written and verified; the current part was not started
    EarlierStagesDone,
    /// the controller accepted the start of a part, but no data was sent yet
    StageBegun,
    /// some data of the current part was sent
    StagePartial,
    /// the part was written and committed, the restart/verification is still outstanding
    StageCommitted,
}
impl State {
    pub fn code(&self) -> &'static str {
        match self { State::Untouched => "untouched", State::EarlierStagesDone => "earlier-parts-done", State::StageBegun => "part-begun", State::StagePartial => "part-partially-written", State::StageCommitted => "part-committed" }
    }
    pub fn text(&self) -> &'static str {
        match self {
            State::Untouched => "nothing was written to the controller",
            State::EarlierStagesDone => "earlier parts were updated, the current part was not touched",
            State::StageBegun => "the controller accepted the start of a write, but no data was sent",
            State::StagePartial => "part of the current firmware part was written",
            State::StageCommitted => "the current part was written and committed, but not yet restarted and checked",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    /// short stable name, quoted in reports: no-answer, data-stalled, link-error, bad-reply, identity-mismatch, begin-refused,
    /// component-in-use, hash-refused, block-rejected, commit-unexpected, not-kept, restart-loop, too-many-sessions, stopped
    pub code: &'static str,
    pub detail: String,
    pub stage: Option<u32>,
    pub block_addr: Option<u32>,
    /// the status byte the controller sent, where there was one
    pub status: Option<u8>,
    pub state: State,
}
impl Fault {
    fn lead(&self) -> &'static str {
        match self.code {
            "component-in-use" => "The controller says this part is in use right now. Close anything else that uses the controller (Steam, games, other tools).",
            "begin-refused" => "The controller refused to start this write. It may not accept this firmware, so XPadZap stopped instead of trying other ways.",
            "identity-mismatch" => "The controller identifies itself as a different model than the one XPadZap found. XPadZap stopped without writing anything.",
            "bad-reply" | "hash-refused" | "commit-unexpected" => "The controller answered in a way XPadZap does not know, so it stopped rather than guess.",
            "block-rejected" => "The controller rejected a block of data.",
            "no-answer" | "data-stalled" => "The controller stopped answering. Usually this is a loose cable, a hub or a controller whose battery or pairing dropped out.",
            "link-error" => "The USB connection failed.",
            "not-kept" => "The controller accepted the write but still reports its old firmware, so XPadZap did not write it a second time.",
            "restart-loop" | "too-many-sessions" => "The controller keeps restarting without getting further, so XPadZap stopped.",
            "stopped" => "The update was stopped on request, between steps.",
            _ => "The update stopped.",
        }
    }
    fn tail(&self) -> &'static str {
        match self.state {
            State::Untouched => "Nothing was written, so it is safe to unplug the controller, plug it back in and try again.",
            State::EarlierStagesDone => "Earlier parts are already updated and finished parts are recognised and skipped, so unplug, plug in again and run it again.",
            State::StageBegun => "No data was sent. Unplug, plug in again and run it again.",
            State::StagePartial => "Part of this write is on the controller. Blocks that are already correct are recognised and skipped, so running the update again is the normal way to finish it. Do not leave the controller half-updated: if it will not start or XPadZap cannot finish, use Microsoft's Xbox Accessories app on Windows to recover it.",
            State::StageCommitted => "The write was finished. Unplug, plug in again and run it again: XPadZap checks every part and only writes what is still missing.",
        }
    }
    pub fn advice(&self) -> String { format!("{} {}", self.lead(), self.tail()) }
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({ "code": self.code, "detail": self.detail, "stage": self.stage, "block_addr": self.block_addr.map(|a| format!("0x{a:08x}")),
            "status": self.status, "controller_state": self.state.code(), "controller_state_text": self.state.text(), "advice": self.advice() })
    }
}
static FAULT: std::sync::Mutex<Option<Fault>> = std::sync::Mutex::new(None);
/// Stages that answered "in use" (status 4) in this update and still have to be written.
static SKIPPED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
/// Stages seen matching the image in this update; they are not looked at (or written) again.
static DONE: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

pub fn clear_fault() { *FAULT.lock().unwrap_or_else(|e| e.into_inner()) = None; }
/// The fault behind the last error returned by an update (None when it ended without one).
pub fn last_fault() -> Option<Fault> { FAULT.lock().unwrap_or_else(|e| e.into_inner()).clone() }
fn store_fault(f: Fault) {
    trace_note(&format!("FAULT {} state={} stage={:?} block={:?} status={:?}: {}", f.code, f.state.code(), f.stage, f.block_addr.map(|a| format!("{a:x}")), f.status, f.detail));
    *FAULT.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
}
fn classify(e: &str) -> &'static str {
    if e.contains("did not answer") { "no-answer" } else if e.contains("stopped acknowledging") { "data-stalled" } else { "link-error" }
}

pub enum Event {
    Info(String),
    Block { stage: u32, done: u32, total: u32 },
    /// the controller said this part is in use: it is written later
    Skipped { stage: u32 },
    /// the controller reports the image's version for this part (already up to date, or verified after writing)
    Matched { stage: u32 },
}

enum Incoming { Fw(Vec<u8>), Ack(gip::Ack), Announce, Other }

pub struct Session<'l, L: Link> {
    link: &'l mut L,
    seq: u8,
    queue: VecDeque<Vec<u8>>,
    pub log: Vec<Op>,
    last_ts: Instant,
    t0: Instant,
    ts: bool,
    // how far this session got, for the fault report
    earlier_done: bool,
    cur_stage: Option<u32>,
    cur_block: Option<u32>,
    begun: bool,
    written: u32,
    committed: bool,
    ignored: u32,
    fault_set: bool,
}

/// What came of one block.
enum Block { Skipped, Written, /// the controller says no update is running (status 9): Windows recovers by restarting it
    NotInProgress }

const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const COMMIT_TIMEOUT: Duration = Duration::from_secs(30);

fn sha1_of(b: &[u8]) -> [u8; 20] { let mut h = Sha1::new(); h.update(b); h.finalize().into() }

impl<'l, L: Link> Session<'l, L> {
    pub fn new(link: &'l mut L) -> Self {
        Session { link, seq: 2, queue: VecDeque::new(), log: Vec::new(), last_ts: Instant::now(), t0: Instant::now(), ts: true,
            earlier_done: false, cur_stage: None, cur_block: None, begun: false, written: 0, committed: false, ignored: 0, fault_set: false }
    }

    fn pace(&self, d: Duration) { if self.link.real_time() { std::thread::sleep(d); } }

    fn state(&self) -> State {
        if self.committed { State::StageCommitted } else if self.written > 0 { State::StagePartial } else if self.begun { State::StageBegun }
        else if self.earlier_done { State::EarlierStagesDone } else { State::Untouched }
    }

    /// Record why this session is stopping (the controller's state is read from what the session did so far).
    fn fault(&mut self, code: &'static str, detail: String, status: Option<u8>) {
        self.fault_set = true;
        let block_addr = self.cur_block;
        store_fault(Fault { code, detail, stage: self.cur_stage, block_addr, status, state: self.state() });
    }

    /// Records the fault and returns the error text.
    fn fail<T>(&mut self, code: &'static str, detail: String, status: Option<u8>) -> Result<T, String> {
        self.fault(code, detail.clone(), status);
        Err(detail)
    }

    fn next_seq(&mut self) -> u8 { let s = self.seq; self.seq = self.seq.wrapping_add(1); s }

    fn send_small(&mut self, cmd: u8, flags: u8, payload: &[u8]) -> Result<u8, String> {
        let seq = self.next_seq();
        let mut p = vec![cmd, flags, seq, payload.len() as u8];
        p.extend_from_slice(payload);
        self.link.send(&p)?;
        Ok(seq)
    }

    fn send_fw(&mut self, payload: &[u8]) -> Result<(), String> { self.send_small(0x0c, 0x30, payload).map(|_| ()) }

    fn pump(&mut self, timeout: Duration) -> Result<Option<Incoming>, String> {
        let p = match self.link.recv(timeout)? { Some(p) => p, None => return Ok(None) };
        if p.is_empty() { return Ok(Some(Incoming::Other)); }
        if p[0] == 0x02 { return Ok(Some(Incoming::Announce)); }
        if let Some(a) = gip::parse_ack(&p) { return Ok(Some(Incoming::Ack(a))); }
        if p[0] == 0x0c && p.len() >= 5 && p[1] == 0x30 {
            let len = p[3] as usize;
            if p.len() < 4 + len { return Ok(Some(Incoming::Other)); }
            // every device message is acknowledged
            let ack = [0x01, 0x20, p[2], 0x09, 0x00, 0x0c, 0x20, len as u8, 0x00, 0, 0, 0, 0];
            self.link.send(&ack)?;
            return Ok(Some(Incoming::Fw(p[4..4 + len].to_vec())));
        }
        Ok(Some(Incoming::Other))
    }

    fn wait_fw(&mut self, timeout: Duration) -> Result<Vec<u8>, String> {
        if let Some(m) = self.queue.pop_front() { return Ok(m); }
        let start = Instant::now();
        loop {
            let left = timeout.checked_sub(start.elapsed()).ok_or("the controller did not answer in time")?;
            match self.pump(left)? {
                Some(Incoming::Fw(m)) => return Ok(m),
                Some(_) => {}
                None => return Err("the controller did not answer in time".into()),
            }
        }
    }

    /// The reply to command `cmd`. Windows ignores any firmware message whose first byte is not the command it is waiting for
    /// ("mismatched response"), so a stray message can neither be taken for the answer nor stop the update.
    fn wait_reply(&mut self, cmd: u8, timeout: Duration) -> Result<Vec<u8>, String> {
        let start = Instant::now();
        loop {
            let left = timeout.checked_sub(start.elapsed());
            let m = match left.map(|l| self.wait_fw(l)) {
                Some(Ok(m)) => m,
                _ => return Err(if self.ignored > 0 { format!("the controller did not answer in time (it only sent {} message(s) that answer other commands)", self.ignored) }
                                else { "the controller did not answer in time".into() }),
            };
            if m.first() == Some(&cmd) { return Ok(m); }
            self.ignored += 1;
            trace_note(&format!("ignored a message that does not answer command {cmd:02x}: {}", image::hex(&m)));
        }
    }

    fn wait_announce(&mut self) {
        // The device announces itself right after it enumerates; the app waits for that before power-on.
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            match self.pump(Duration::from_millis(200)) {
                Ok(Some(Incoming::Announce)) => return,
                Ok(Some(Incoming::Fw(m))) => self.queue.push_back(m),
                _ => {}
            }
        }
    }

    fn power_on(&mut self) -> Result<(), String> { self.send_small(0x05, 0x20, &[0x00]).map(|_| ()) }
    /// LED on, as the Accessories app does right after power-on (`0a 20 <seq> 03 00 01 14` in every captured session).
    fn led(&mut self) -> Result<(), String> { self.send_small(0x0a, 0x20, &[0x00, 0x01, 0x14]).map(|_| ()) }
    fn reset(&mut self) -> Result<(), String> { self.log.push(Op::Reset(7)); self.send_small(0x05, 0x20, &[0x07]).map(|_| ()) }

    /// The captures show the controller keeps running for a second or so after the reset command, and the app keeps
    /// sending its timestamps meanwhile. Do the same, so the system driver does not grab it in that moment.
    fn reset_and_linger(&mut self) -> Result<(), String> {
        self.reset()?;
        if self.link.real_time() {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(2) {
                if self.last_ts.elapsed() >= Duration::from_millis(500) && self.timestamp().is_err() { break; }
                if self.pump(Duration::from_millis(100)).is_err() { break; } // device gone: it has restarted
            }
        }
        Ok(())
    }

    fn info(&mut self, id: Option<(u16, u16)>) -> Result<(), String> {
        let r = self.info_raw()?;
        check_info(&r, id)
    }

    /// The controller's reply to the info request, exactly as it came (not checked).
    fn info_raw(&mut self) -> Result<Vec<u8>, String> {
        self.log.push(Op::Info);
        self.send_fw(&[0x00])?;
        self.wait_reply(0x00, REPLY_TIMEOUT)
    }

    fn query(&mut self, stage: u32) -> Result<(u16, u16, u32), String> {
        let r = self.query_raw(stage)?;
        parse_query_reply(&r, stage).ok_or_else(|| format!("unexpected reply when asking for stage {stage}"))
    }

    /// The controller's reply to a version question for one stage, exactly as it came (not checked).
    fn query_raw(&mut self, stage: u32) -> Result<Vec<u8>, String> {
        self.log.push(Op::Query(stage));
        let mut p = vec![0x01];
        p.extend_from_slice(&stage.to_le_bytes());
        self.send_fw(&p)?;
        self.wait_reply(0x01, REPLY_TIMEOUT)
    }

    fn begin(&mut self, s: &PlanStage) -> Result<u8, String> {
        self.log.push(Op::Begin { stage: s.stage, addr: s.addr, len: s.len, ver: s.ver });
        let mut p = vec![0x02];
        for v in [s.stage, s.addr, s.len] { p.extend_from_slice(&v.to_le_bytes()); }
        p.extend_from_slice(&s.ver.0.to_le_bytes());
        p.extend_from_slice(&s.ver.1.to_le_bytes());
        p.extend_from_slice(&s.ver.2.to_le_bytes());
        self.send_fw(&p)?;
        let r = self.wait_reply(0x02, REPLY_TIMEOUT)?;
        if r.len() != 2 { return self.fail("bad-reply", format!("unexpected reply to begin ({})", image::hex(&r)), None); }
        Ok(r[1])
    }

    fn timestamp(&mut self) -> Result<(), String> {
        if !self.ts { return Ok(()); }
        let us = (self.t0.elapsed().as_micros() as u32).wrapping_add(1_000_000);
        let mut p = vec![0x00];
        p.extend_from_slice(&us.to_le_bytes());
        self.last_ts = Instant::now();
        self.send_small(0x0d, 0x20, &p).map(|_| ())
    }

    /// Sends one chunked message and drives the device's ACK windows until it has all of it.
    fn send_data(&mut self, payload: &[u8]) -> Result<(), String> {
        let seq = self.next_seq();
        self.link.send(&gip::first_chunk(0x0c, seq, payload))?;
        let mut idle = Instant::now();
        loop {
            if self.last_ts.elapsed() >= Duration::from_millis(500) { self.timestamp()?; }
            match self.pump(Duration::from_millis(250))? {
                Some(Incoming::Ack(a)) if a.seq == seq => {
                    idle = Instant::now();
                    let got = a.received as usize;
                    if got >= payload.len() {
                        self.pace(PAUSE_BEFORE_END_MARK);
                        let end = gip::varint2_pub(payload.len());
                        self.link.send(&[0x0c, gip::FLAG_MID, seq, 0x00, end[0], end[1]])?;
                        return Ok(());
                    }
                    if a.window > 0 {
                        self.pace(PAUSE_AFTER_WINDOW_ACK);
                        for p in gip::window_chunks(0x0c, seq, payload, got, a.window as usize) { self.link.send(&p)?; }
                    }
                }
                Some(Incoming::Fw(m)) => self.queue.push_back(m),
                Some(_) => {}
                None => {}
            }
            if idle.elapsed() > REPLY_TIMEOUT { return Err("the controller stopped acknowledging data".into()); }
        }
    }

    fn block(&mut self, s: &PlanStage, index: usize) -> Result<Block, String> {
        let off = index * 0x1000;
        let addr = s.addr + off as u32;
        let new = &s.data[off..off + 0x1000];
        self.cur_block = Some(addr);
        self.log.push(Op::BlockBegin(addr));
        let mut p = vec![0x03];
        p.extend_from_slice(&addr.to_le_bytes());
        p.extend_from_slice(&0x1000u32.to_le_bytes());
        self.send_fw(&p)?;
        let r = self.wait_reply(0x03, REPLY_TIMEOUT)?;
        if r.len() == 22 && r[1] == 0x00 {
            if r[2..22] == sha1_of(new) { return Ok(Block::Skipped); } // device already holds exactly this block
        } else if r.len() >= 2 && r[1] == 0x09 {
            return Ok(Block::NotInProgress);
        } else if r.len() >= 2 && r[1] != 0x00 {
            return self.fail("hash-refused", format!("the controller refused the hash request for block 0x{addr:08x} (status {})", r[1]), Some(r[1]));
        } else {
            return self.fail("bad-reply", format!("unexpected reply for block 0x{addr:08x} ({})", image::hex(&r)), None);
        }
        self.pace(PAUSE_AFTER_HASH);
        let mut msg = Vec::with_capacity(8 + 0x1000);
        msg.extend_from_slice(&4u32.to_le_bytes()); // constant 4 in every captured block, whatever the stage (it is not the stage number)
        msg.extend_from_slice(&addr.to_le_bytes());
        msg.extend_from_slice(new);
        let mut h = Sha256::new(); h.update(&msg);
        self.log.push(Op::Data { addr, sha256: image::hex(&h.finalize()) });
        self.written += 1; // from here on the controller may hold part of the stage
        self.send_data(&msg)?;
        let st = self.wait_reply(0x04, REPLY_TIMEOUT)?;
        if st.as_slice() == [0x04, 0x09] { return Ok(Block::NotInProgress); }
        if st.as_slice() != [0x04, 0x00] {
            let status = st.get(1).copied();
            return self.fail("block-rejected", format!("the controller rejected block 0x{addr:08x} (reply {})", image::hex(&st)), status);
        }
        self.pace(PAUSE_AFTER_STATUS);
        Ok(Block::Written)
    }

    /// Ok(true) = committed (the controller asks for its restart), Ok(false) = the controller says no update is running.
    fn commit(&mut self) -> Result<bool, String> {
        self.log.push(Op::Commit);
        self.cur_block = None;
        self.send_fw(&[0x05])?;
        let r = self.wait_reply(0x05, COMMIT_TIMEOUT)?;
        match r.as_slice() {
            [0x05, 0x03] => { self.committed = true; Ok(true) }
            [0x05, 0x09] => Ok(false),
            _ => { let status = r.get(1).copied(); self.fail("commit-unexpected", format!("unexpected reply to commit ({})", image::hex(&r)), status) }
        }
    }
}

/// A well-formed stage-version reply: `01 00 <stage u32> <major u16> <minor u16> <build u32> ...`.
pub fn parse_query_reply(r: &[u8], stage: u32) -> Option<(u16, u16, u32)> {
    if r.len() < 14 || r[0] != 0x01 || r[1] != 0x00 || u32::from_le_bytes([r[2], r[3], r[4], r[5]]) != stage { return None; }
    Some((u16::from_le_bytes([r[6], r[7]]), u16::from_le_bytes([r[8], r[9]]), u32::from_le_bytes([r[10], r[11], r[12], r[13]])))
}

pub struct ProbeStage { pub stage: u32, pub raw: Vec<u8>, pub ver: Option<(u16, u16, u32)>, pub expected: (u16, u16, u32) }

/// What a read-only probe learned. `error` is set when the controller stopped answering part-way.
pub struct ProbeResult { pub info: Option<Vec<u8>>, pub stages: Vec<ProbeStage>, pub error: Option<String> }

/// Read-only: the same opening as an update (power-on, info request, one version question per stage), then stop.
/// It never sends begin, data or commit, so nothing on the controller can change.
pub fn probe_session<L: Link>(link: &mut L, stages: &[PlanStage], on: &mut dyn FnMut(Event)) -> Result<ProbeResult, String> {
    probe_session_reset(link, stages, false, on)
}

/// Same as `probe_session`. With `reset` the controller is restarted at the end, exactly the way an update ends each stage
/// (power reset, then a short linger): it drops off the bus and comes back as after a plug-in, so the system driver gets a
/// clean controller instead of one left in the middle of a conversation it knows nothing about.
pub fn probe_session_reset<L: Link>(link: &mut L, stages: &[PlanStage], reset: bool, on: &mut dyn FnMut(Event)) -> Result<ProbeResult, String> {
    let mut s = Session::new(link);
    s.ts = timestamps_wanted(stages);
    s.wait_announce();
    s.power_on()?;
    s.led()?;
    s.timestamp()?;
    if s.link.real_time() { std::thread::sleep(Duration::from_millis(120)); }
    let mut res = ProbeResult { info: None, stages: Vec::new(), error: None };
    match s.info_raw() {
        Ok(r) => {
            res.info = Some(r);
            for st in stages {
                match s.query_raw(st.stage) {
                    Ok(raw) => {
                        let ver = parse_query_reply(&raw, st.stage);
                        on(Event::Info(format!("stage {} answered", st.stage)));
                        res.stages.push(ProbeStage { stage: st.stage, raw, ver, expected: st.ver });
                    }
                    Err(e) => { res.error = Some(e); break; }
                }
            }
        }
        Err(e) => res.error = Some(e),
    }
    if reset { let _ = s.reset_and_linger(); }
    Ok(res)
}

/// Only restarts the controller (power-on as in every session, then the same power reset and linger an update ends with).
/// For the case where XPadZap has read the controller, found nothing to do, and must leave it as a plug-in does.
pub fn hand_back<L: Link>(link: &mut L, stages: &[PlanStage]) {
    let mut s = Session::new(link);
    s.ts = timestamps_wanted(stages);
    let _ = s.power_on();
    let _ = s.reset_and_linger();
}

pub enum End { Done, Reboot { stage_index: usize, flashed: bool } }

/// Is this reply to the info request what a real controller of the expected model sends? Layout seen on every pad so far:
/// `00 00 02 00 <vid lo> <vid hi> <pid lo> <pid hi> ...`. With `id` given, the controller must name the same USB ids as the one we found.
pub fn check_info(r: &[u8], id: Option<(u16, u16)>) -> Result<(), String> {
    if r.len() < 2 || r[0] != 0x00 || r[1] != 0x00 { return Err("unexpected reply to the info request".into()); }
    if let Some((vid, pid)) = id {
        if r.len() < 8 { return Err("the controller's identity reply is too short".into()); }
        let (v, p) = (u16::from_le_bytes([r[4], r[5]]), u16::from_le_bytes([r[6], r[7]]));
        if (v, p) != (vid, pid) { return Err(format!("the controller says it is {v:04x}:{p:04x} but it was found as {vid:04x}:{pid:04x}")); }
    }
    Ok(())
}

/// One USB session (from enumeration to the next reset). `id` = the USB ids the info reply must agree with.
/// `flashed[i]` = how many times stage i has already been written in this update; a stage is never written a second time.
/// On an error the reason is also available from `last_fault()`.
pub fn run_session<L: Link>(link: &mut L, stages: &[PlanStage], first: bool, resume: usize, id: Option<(u16, u16)>, flashed: &[u32], on: &mut dyn FnMut(Event)) -> Result<(End, Vec<Op>), String> {
    let mut s = Session::new(link);
    s.earlier_done = flashed.iter().any(|&n| n > 0);
    match session_body(&mut s, stages, first, resume, id, flashed, on) {
        Ok(end) => Ok((end, s.log)),
        Err(e) => {
            if !s.fault_set { let code = classify(&e); s.fault(code, e.clone(), None); }
            Err(e)
        }
    }
}

fn session_body<L: Link>(s: &mut Session<L>, stages: &[PlanStage], first: bool, resume: usize, id: Option<(u16, u16)>, flashed: &[u32], on: &mut dyn FnMut(Event)) -> Result<End, String> {
    s.ts = timestamps_wanted(stages);
    s.wait_announce();
    s.power_on()?;
    s.led()?;
    s.timestamp()?;
    if s.link.real_time() { std::thread::sleep(Duration::from_millis(120)); } // the app waits about this long before its first query
    if first {
        let r = s.info_raw()?;
        if let Err(e) = check_info(&r, id) {
            let code = if e.contains("it is") { "identity-mismatch" } else { "bad-reply" };
            return s.fail(code, format!("{e} (reply {})", image::hex(&r)), None);
        }
    }
    // Which stages to look at in this session: the stage that was just written (`resume`, to verify it) and the stages after
    // it that were not written yet, as before; plus any stage the controller skipped earlier as "in use", so it gets another
    // try once the controller has restarted on the other, freshly written stages. A stage that was written or seen matching
    // the image is never looked at again in this update: stages 4 and 3 share a flash address, so an earlier one may read
    // differently after a later one was written.
    let skipped: Vec<u32> = SKIPPED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut mismatches = Vec::new();
    for (i, st) in stages.iter().enumerate() {
        let n = flashed.get(i).copied().unwrap_or(0);
        let confirmed = DONE.lock().unwrap_or_else(|e| e.into_inner()).contains(&st.stage);
        let look = !confirmed && (skipped.contains(&st.stage) || (i >= resume && (n == 0 || i == resume)));
        if look {
            if query_checked(s, st.stage)? != st.ver { mismatches.push(i); }
            else { DONE.lock().unwrap_or_else(|e| e.into_inner()).push(st.stage); on(Event::Matched { stage: st.stage }); }
        }
    }
    if mismatches.is_empty() { s.reset_and_linger()?; return Ok(End::Done); }
    // a stage that was written but still differs means the controller did not keep it: stop before writing anything else
    if let Some(&m) = mismatches.iter().find(|&&m| flashed.get(m).copied().unwrap_or(0) > 0) {
        s.cur_stage = Some(stages[m].stage);
        return s.fail("not-kept", format!("stage {} still differs after it was written, so the controller did not keep it. Stopping here without writing it again", stages[m].stage), None);
    }
    let mut in_use = Vec::new();
    for &m in &mismatches {
        let st = &stages[m];
        query_checked(s, st.stage)?; // the app queries a stage right before it begins it
        if stop_requested() { return s.fail("stopped", "stopped before the next step, as requested. The controller was left at rest between steps.".into(), None); }
        on(Event::Info(format!("stage {} -> {}.{}.{}", st.stage, st.ver.0, st.ver.1, st.ver.2)));
        // What the controller answers decides what happens next, as in Windows' own update code:
        // 0 = go on, 3 = it wants a restart first, 4 = the part is in use: skip it for now, like Windows does, and try the next
        // differing stage (if every differing stage is in use, stop), 9 on any later step = no update is running, so restart
        // and begin again. Anything else stops.
        let status = s.begin(st)?;
        if status == 0x04 {
            trace_note(&format!("stage {} is in use (status 4): skipping it for now and trying the next part", st.stage));
            on(Event::Info(format!("stage {} is in use, skipping it for now", st.stage)));
            on(Event::Skipped { stage: st.stage });
            in_use.push(st.stage);
            let mut g = SKIPPED.lock().unwrap_or_else(|e| e.into_inner());
            if !g.contains(&st.stage) { g.push(st.stage); }
            continue;
        }
        return match status {
            0x00 => {
                s.begun = true;
                let total = st.data.len() / 0x1000;
                for i in 0..total {
                    match s.block(st, i)? {
                        Block::NotInProgress => { trace_note("the controller says no update is running: restarting it and beginning again"); s.reset_and_linger()?; return Ok(End::Reboot { stage_index: m, flashed: false }); }
                        Block::Skipped | Block::Written => {}
                    }
                    on(Event::Block { stage: st.stage, done: i as u32 + 1, total: total as u32 });
                }
                if !s.commit()? { trace_note("the controller says no update is running: restarting it and beginning again"); s.reset_and_linger()?; return Ok(End::Reboot { stage_index: m, flashed: false }); }
                SKIPPED.lock().unwrap_or_else(|e| e.into_inner()).retain(|&x| x != st.stage);
                s.reset_and_linger()?;
                Ok(End::Reboot { stage_index: m, flashed: true })
            }
            0x03 => { s.reset_and_linger()?; Ok(End::Reboot { stage_index: m, flashed: false }) }
            other => s.fail("begin-refused", format!("the controller refused to start stage {} (status {other})", st.stage), Some(other)),
        };
    }
    // every stage that still differs answered "in use": nothing else is left to write, so stop
    s.cur_stage = Some(in_use[0]);
    s.fail("component-in-use", format!("the controller says stage(s) {:?} are in use right now (status 4) and nothing else is left to write", in_use), Some(4))
}

/// A version answer that also has to be well formed; anything else is recorded as a bad reply.
fn query_checked<L: Link>(s: &mut Session<L>, stage: u32) -> Result<(u16, u16, u32), String> {
    s.cur_stage = Some(stage);
    let r = s.query_raw(stage)?;
    match parse_query_reply(&r, stage) {
        Some(v) => Ok(v),
        None => { let status = r.get(1).copied().filter(|&b| b != 0); s.fail("bad-reply", format!("unexpected reply when asking for stage {stage} ({})", image::hex(&r)), status) }
    }
}

/// Runs sessions until every stage matches the image. `open(n)` must return the link for the n-th session
/// (after the controller has re-enumerated). On an error the reason is available from `last_fault()`.
pub fn run_update<L: Link>(mut open: impl FnMut(usize) -> Result<L, String>, stages: &[PlanStage], id: Option<(u16, u16)>, on: &mut dyn FnMut(Event)) -> Result<Vec<Vec<Op>>, String> {
    let (mut resume, mut first) = (0usize, true);
    let mut logs = Vec::new();
    let mut flashes = vec![0u32; stages.len()];
    let mut rejects = 0u32;
    trace_reset();
    clear_fault();
    SKIPPED.lock().unwrap_or_else(|e| e.into_inner()).clear();
    DONE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    // Windows gives up after 10 rounds; one round per part plus its check, plus a few restarts the controller asks for
    let max_sessions = stages.len() * 2 + 4;
    let state = |flashes: &[u32]| if flashes.iter().any(|&n| n > 0) { State::EarlierStagesDone } else { State::Untouched };
    for n in 0..max_sessions {
        if n > 0 && stop_requested() {
            let e = "stopped before the next step, as requested. The controller was left at rest between steps.".to_string();
            trace_note(&format!("STOPPED: {e}"));
            store_fault(Fault { code: "stopped", detail: e.clone(), stage: None, block_addr: None, status: None, state: state(&flashes) });
            return Err(e);
        }
        let mut raw = match open(n) {
            Ok(l) => l,
            Err(e) => {
                trace_note(&format!("connection {} could not be opened: {e}", n + 1));
                store_fault(Fault { code: "link-error", detail: e.clone(), stage: None, block_addr: None, status: None, state: state(&flashes) });
                return Err(e);
            }
        };
        trace_note(&format!("connection {} open", n + 1));
        let mut link = Traced { inner: &mut raw };
        let (end, log) = match run_session(&mut link, stages, first, resume, id, &flashes, on) {
            Ok(x) => x,
            Err(e) => { trace_note(&format!("STOPPED: {e}")); return Err(e); }
        };
        logs.push(log);
        match end {
            End::Done => return Ok(logs),
            End::Reboot { stage_index, flashed } => {
                let stage = stages[stage_index].stage;
                if flashed {
                    flashes[stage_index] += 1;
                    if flashes[stage_index] > 1 {
                        let e = format!("stage {stage} still differs after it was written");
                        store_fault(Fault { code: "not-kept", detail: e.clone(), stage: Some(stage), block_addr: None, status: None, state: State::EarlierStagesDone });
                        return Err(e);
                    }
                } else {
                    rejects += 1;
                    if rejects > 3 {
                        let e = "the controller keeps asking for a restart".to_string();
                        store_fault(Fault { code: "restart-loop", detail: e.clone(), stage: Some(stage), block_addr: None, status: None, state: state(&flashes) });
                        return Err(e);
                    }
                }
                resume = stage_index;
                first = false;
            }
        }
    }
    let e = format!("the update needed more than {max_sessions} rounds with the controller and was stopped");
    store_fault(Fault { code: "too-many-sessions", detail: e.clone(), stage: None, block_addr: None, status: None, state: state(&flashes) });
    Err(e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// Simulated controller driven by the facts recorded in one captured session.
    struct Sim { out: VecDeque<Vec<u8>>, dseq: u8, f: Value, total: usize, rcvd: usize, since_ack: usize, window: usize, began: bool }

    impl Sim {
        fn new(f: &Value) -> Sim {
            let mut s = Sim { out: VecDeque::new(), dseq: 1, f: f.clone(), total: 0, rcvd: 0, since_ack: 0, window: 0, began: false };
            let mut ann = vec![0x02, 0x20, 0x08, 0x1c]; ann.resize(32, 0);
            s.out.push_back(ann);
            s
        }
        fn push_fw(&mut self, payload: &[u8]) {
            let mut p = vec![0x0c, 0x30, self.dseq, payload.len() as u8];
            p.extend_from_slice(payload);
            self.dseq = self.dseq.wrapping_add(1);
            self.out.push_back(p);
        }
        fn push_ack(&mut self, seq: u8, recv: u16, window: u16) {
            let mut p = vec![0x01, 0x20, seq, 0x09, 0x00, 0x0c, 0x20];
            p.extend_from_slice(&recv.to_le_bytes());
            p.extend_from_slice(&[0, 0]);
            p.extend_from_slice(&window.to_le_bytes());
            self.out.push_back(p);
        }
    }

    impl Link for Sim {
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            match (p[0], p[1]) {
                (0x05, _) | (0x0d, _) | (0x01, _) | (0x0a, _) => {}
                (0x0c, 0x30) => {
                    let len = p[3] as usize;
                    let pl = &p[4..4 + len];
                    self.push_ack(p[2], len as u16, 0);
                    match pl[0] {
                        0x00 => { let mut r = vec![0x00, 0x00, 0x02, 0x00, 0x5e, 0x04, 0xea, 0x02]; r.resize(14, 0); self.push_fw(&r) }
                        0x01 => {
                            let stage = u32::from_le_bytes(pl[1..5].try_into().unwrap());
                            let v = self.f["versions"][stage.to_string()].as_array().unwrap_or_else(|| panic!("fixture has no version for stage {stage}")).clone();
                            let mut r = vec![0x01, 0x00];
                            r.extend_from_slice(&stage.to_le_bytes());
                            r.extend_from_slice(&(v[0].as_u64().unwrap() as u16).to_le_bytes());
                            r.extend_from_slice(&(v[1].as_u64().unwrap() as u16).to_le_bytes());
                            r.extend_from_slice(&(v[2].as_u64().unwrap() as u32).to_le_bytes());
                            self.push_fw(&r)
                        }
                        0x02 => { self.began = true; let st = self.f["begin_status"].as_u64().expect("fixture has no begin status") as u8; self.push_fw(&[0x02, st]) }
                        0x03 => {
                            let addr = u32::from_le_bytes(pl[1..5].try_into().unwrap());
                            let h = self.f["sha1"][format!("{addr:x}")].as_str().unwrap_or_else(|| panic!("fixture has no sha1 for {addr:x}")).to_string();
                            let mut r = vec![0x03, 0x00];
                            for i in 0..20 { r.push(u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).unwrap()); }
                            self.push_fw(&r)
                        }
                        0x05 => self.push_fw(&[0x05, 0x03]),
                        x => panic!("host sent unknown firmware op {x:02x}"),
                    }
                }
                (0x0c, f) if f & 0xe0 == 0xa0 || f & 0xf0 == 0xf0 => {
                    let (len, off) = if p[3] & 0x80 != 0 && p[4] == 0 { ((p[3] & 0x7f) as usize, p[5] as usize) }
                                     else { (p[3] as usize, ((p[4] & 0x7f) as usize) | ((p[5] as usize) << 7)) };
                    if f & 0xf0 == 0xf0 {
                        self.total = off;
                        self.rcvd = len;
                        self.window = 512.min(self.total - len);
                        self.since_ack = 0;
                        self.push_ack(p[2], len as u16, self.window as u16);
                    } else if len == 0 {
                        assert_eq!(off, self.total, "final chunk must carry the total length");
                        assert_eq!(self.rcvd, self.total, "final chunk sent before all data was acknowledged");
                        self.push_fw(&[0x04, 0x00]);
                    } else {
                        assert_eq!(off, self.rcvd, "chunks must be contiguous");
                        self.rcvd += len;
                        self.since_ack += len;
                        if f & 0xf0 == 0xb0 {
                            assert_eq!(self.since_ack, self.window, "host must send exactly the window the device opened");
                            self.window = 512.min(self.total - self.rcvd);
                            self.since_ack = 0;
                            self.push_ack(p[2], self.rcvd as u16, self.window as u16);
                        }
                    }
                }
                _ => panic!("host sent an unexpected packet {}", image::hex(p)),
            }
            Ok(())
        }
        fn recv(&mut self, _t: Duration) -> Result<Option<Vec<u8>>, String> { Ok(self.out.pop_front()) }
    }

    /// A controller that answers the info request and every version question, and records what it was sent.
    struct Dummy { out: VecDeque<Vec<u8>>, seen: Vec<Vec<u8>>, ver: (u16, u16, u32), silent: bool }
    impl Link for Dummy {
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            self.seen.push(p.to_vec());
            if p[0] == 0x0c && p[1] == 0x30 && !self.silent {
                let pl = &p[4..4 + p[3] as usize];
                let mut r = match pl[0] {
                    0x00 => vec![0x00, 0x00, 0x02, 0x00],
                    0x01 => { let mut r = vec![0x01, 0x00]; r.extend_from_slice(&pl[1..5]); r.extend_from_slice(&self.ver.0.to_le_bytes()); r.extend_from_slice(&self.ver.1.to_le_bytes()); r.extend_from_slice(&self.ver.2.to_le_bytes()); r }
                    x => panic!("probe must never send firmware op {x:02x}"),
                };
                r.resize(r.len().max(14), 0);
                let mut m = vec![0x0c, 0x30, 1, r.len() as u8]; m.extend_from_slice(&r);
                self.out.push_back(m);
            }
            Ok(())
        }
        fn recv(&mut self, _t: Duration) -> Result<Option<Vec<u8>>, String> { Ok(self.out.pop_front()) }
    }

    fn two_stage_plan(data: &[u8]) -> Vec<PlanStage<'_>> {
        vec![PlanStage { stage: 2, addr: 0x1000, len: 0x1000, ver: (5, 23, 6), data }, PlanStage { stage: 4, addr: 0x2000, len: 0x1000, ver: (5, 23, 6), data }]
    }

    #[test]
    fn probe_reads_versions_and_writes_nothing() {
        let blob = vec![0u8; 0x1000];
        let mut d = Dummy { out: VecDeque::from(vec![vec![0x02, 0x20, 0x08, 0x04, 0, 0, 0, 0]]), seen: vec![], ver: (5, 23, 6), silent: false };
        let r = probe_session(&mut d, &two_stage_plan(&blob), &mut |_| {}).unwrap();
        assert!(r.error.is_none());
        assert_eq!(r.stages.len(), 2);
        assert!(r.stages.iter().all(|s| s.ver == Some((5, 23, 6))));
        // only power, LED, timestamp, info and version questions were ever sent
        for p in &d.seen { assert!(matches!((p[0], p[1]), (0x05, _) | (0x0a, _) | (0x0d, _) | (0x01, _) | (0x0c, 0x30)), "unexpected packet {}", image::hex(p)); }
        assert!(!d.seen.iter().any(|p| p[0] == 0x05 && p[4] == 0x07), "probe must not reset the controller");
    }

    #[test]
    fn reading_the_current_version_without_a_file_sends_only_questions() {
        // the app's "what is this controller running" read uses empty stages: it must still be questions only
        let mut d = Dummy { out: VecDeque::from(vec![vec![0x02, 0x20, 0x08, 0x04, 0, 0, 0, 0]]), seen: vec![], ver: (5, 23, 6), silent: false };
        let plan = vec![PlanStage { stage: 2, addr: 0, len: 0, ver: (5, 23, 0), data: &[] }, PlanStage { stage: 3, addr: 0, len: 0, ver: (5, 23, 0), data: &[] }];
        let r = probe_session(&mut d, &plan, &mut |_| {}).unwrap();
        assert!(r.error.is_none());
        assert_eq!(r.stages.iter().map(|s| (s.stage, s.ver)).collect::<Vec<_>>(), vec![(2, Some((5, 23, 6))), (3, Some((5, 23, 6)))]);
        for p in &d.seen { assert!(matches!((p[0], p[1]), (0x05, _) | (0x0a, _) | (0x0d, _) | (0x01, _) | (0x0c, 0x30)), "unexpected packet {}", image::hex(p)); }
        assert!(!d.seen.iter().any(|p| p[0] == 0x05 && p[4] == 0x07));
    }

    #[test]
    fn a_read_that_ends_with_restart_asks_questions_then_sends_only_the_power_reset() {
        let blob = vec![0u8; 0x1000];
        let mut d = Dummy { out: VecDeque::from(vec![vec![0x02, 0x20, 0x08, 0x04, 0, 0, 0, 0]]), seen: vec![], ver: (5, 23, 6), silent: false };
        let r = probe_session_reset(&mut d, &two_stage_plan(&blob), true, &mut |_| {}).unwrap();
        assert!(r.error.is_none());
        assert_eq!(r.stages.len(), 2);
        let resets: Vec<usize> = d.seen.iter().enumerate().filter(|(_, p)| p[0] == 0x05 && p[4] == 0x07).map(|(i, _)| i).collect();
        assert_eq!(resets.len(), 1, "exactly one power reset");
        assert_eq!(resets[0], d.seen.len() - 1, "the reset is the last thing sent");
        for p in &d.seen { assert!(matches!((p[0], p[1]), (0x05, _) | (0x0a, _) | (0x0d, _) | (0x01, _) | (0x0c, 0x30)), "unexpected packet {}", image::hex(p)); }
    }

    #[test]
    fn handing_back_sends_only_power_on_and_the_power_reset() {
        let blob = vec![0u8; 0x1000];
        let mut d = Dummy { out: VecDeque::new(), seen: vec![], ver: (5, 23, 6), silent: false };
        hand_back(&mut d, &two_stage_plan(&blob));
        assert!(d.seen.iter().all(|p| p[0] == 0x05), "only power packets");
        assert!(d.seen.last().map_or(false, |p| p[4] == 0x07), "ends with the reset");
    }

    #[test]
    fn info_reply_must_be_ok_and_name_the_same_model() {
        let good = [0x00, 0x00, 0x02, 0x00, 0x5e, 0x04, 0x12, 0x0b, 0x00, 0x10];
        assert!(check_info(&good, Some((0x045e, 0x0b12))).is_ok());
        assert!(check_info(&good, None).is_ok());
        assert!(check_info(&good, Some((0x045e, 0x02ea))).is_err(), "a different model must be refused");
        assert!(check_info(&[0x00], None).is_err());
        assert!(check_info(&[0x00, 0x01, 0, 0, 0x5e, 0x04, 0x12, 0x0b], None).is_err());
        assert!(check_info(&[0x00, 0x00, 0x02], Some((0x045e, 0x0b12))).is_err());
        assert!(check_info(&[0x01, 0x00, 0x02, 0x00, 0x5e, 0x04, 0x12, 0x0b], None).is_err());
    }

    #[test]
    fn probe_reports_a_silent_controller_instead_of_failing() {
        let blob = vec![0u8; 0x1000];
        let mut d = Dummy { out: VecDeque::from(vec![vec![0x02, 0x20, 0x08, 0x04, 0, 0, 0, 0]]), seen: vec![], ver: (0, 0, 0), silent: true };
        let r = probe_session(&mut d, &two_stage_plan(&blob), &mut |_| {}).unwrap();
        assert!(r.error.is_some());
        assert!(r.info.is_none() && r.stages.is_empty());
    }

    #[test]
    fn query_reply_must_echo_the_stage() {
        let mut r = vec![0x01, 0x00, 4, 0, 0, 0, 5, 0, 23, 0, 6, 0, 0, 0];
        assert_eq!(parse_query_reply(&r, 4), Some((5, 23, 6)));
        assert_eq!(parse_query_reply(&r, 3), None);
        r.truncate(10);
        assert_eq!(parse_query_reply(&r, 4), None);
    }

    #[test]
    fn host_timestamps_only_for_the_old_three_point_x_images() {
        let blob = vec![0u8; 0x1000];
        let old = vec![PlanStage { stage: 2, addr: 0x1000, len: 0x1000, ver: (3, 1, 1221), data: &blob }];
        assert!(timestamps_wanted(&old));
        assert!(!timestamps_wanted(&two_stage_plan(&blob)));
        assert!(!timestamps_wanted(&[PlanStage { stage: 4, addr: 0x2000, len: 0x1000, ver: (5, 13, 328), data: &blob }]));
        // a probe of a 5.x plan sends no clock message at all; a probe of a 3.x plan sends exactly one
        let mk = || Dummy { out: VecDeque::from(vec![vec![0x02, 0x20, 0x08, 0x04, 0, 0, 0, 0]]), seen: vec![], ver: (5, 23, 6), silent: false };
        let mut d = mk();
        probe_session(&mut d, &two_stage_plan(&blob), &mut |_| {}).unwrap();
        assert!(!d.seen.iter().any(|p| p[0] == 0x0d), "no clock message on a 5.x write");
        let mut d = mk();
        probe_session(&mut d, &old, &mut |_| {}).unwrap();
        assert_eq!(d.seen.iter().filter(|p| p[0] == 0x0d).count(), 1);
    }

    #[test]
    fn the_trace_records_both_directions_and_notes() {
        let _g = guard();
        let blob = vec![0u8; 0x1000];
        trace_reset();
        let mut d = Dummy { out: VecDeque::from(vec![vec![0x02, 0x20, 0x08, 0x04, 0, 0, 0, 0]]), seen: vec![], ver: (5, 23, 6), silent: false };
        {
            let mut t = Traced { inner: &mut d };
            probe_session(&mut t, &two_stage_plan(&blob), &mut |_| {}).unwrap();
        }
        trace_note("note one");
        let text = trace_text();
        assert!(text.contains(" > 0c30"), "host packets are recorded");
        assert!(text.contains(" < 0c30"), "controller packets are recorded");
        assert!(text.contains("# note one"));
    }

    /// Replays both captured update runs (downgrade 5.23 -> 3.1.1221 and upgrade back) through the real
    /// session logic against the simulated controller and requires the host to do exactly what the
    /// Accessories app did: same queries, same stage order, same blocks sent or skipped, byte-identical data.
    /// Needs Microsoft's firmware files (not in the repo): set XPADZAP_FW_DIR to a folder that has them.
    /// A controller that silently keeps its old firmware must never be written to twice.
    #[test]
    fn a_stage_that_was_already_written_is_not_written_again() {
        let _g = guard();
        let dir = match std::env::var("XPADZAP_FW_DIR") { Ok(d) => d, Err(_) => { eprintln!("XPADZAP_FW_DIR not set: skipping"); return; } };
        let fx: Value = serde_json::from_str(include_str!("../tests/golden/sessions.json")).unwrap();
        let name = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| n.starts_with("CRET_045E_02EA_v_3_1_1221_0_h_")).expect("firmware file missing");
        let data = std::fs::read(std::path::Path::new(&dir).join(&name)).unwrap();
        let stages = plan(&data).unwrap();
        let sessions = fx["down"]["sessions"].as_array().unwrap();
        let mut sim = Sim::new(&sessions[0]);
        let r = run_session(&mut sim, &stages, true, 0, Some((0x045e, 0x02ea)), &vec![1u32; stages.len()], &mut |_| {});
        assert!(r.is_err() && r.err().unwrap().contains("still differs"));
        assert!(!sim.began, "nothing may be written when a stage was already written once");
    }

    #[test]
    fn replays_captured_runs() {
        let _g = guard();
        let dir = match std::env::var("XPADZAP_FW_DIR") { Ok(d) => d, Err(_) => { eprintln!("XPADZAP_FW_DIR not set: skipping replay"); return; } };
        let fx: Value = serde_json::from_str(include_str!("../tests/golden/sessions.json")).unwrap();
        for (run, ver) in [("down", "3_1_1221"), ("up", "5_23_6")] {
            let name = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned())
                .find(|n| n.starts_with(&format!("CRET_045E_02EA_v_{ver}_0_h_"))).expect("firmware file missing");
            let data = std::fs::read(std::path::Path::new(&dir).join(&name)).unwrap();
            assert_eq!(image::sha256(&data), image::expected_sha256_from_name(&name).unwrap(), "firmware file is damaged");
            let stages = plan(&data).unwrap();
            let sessions = fx[run]["sessions"].as_array().unwrap();
            let logs = run_update(|n| Ok(Sim::new(&sessions[n])), &stages, None, &mut |_| {}).unwrap();
            assert_eq!(logs.len(), sessions.len(), "{run}: number of sessions");
            for (i, (log, want)) in logs.iter().zip(sessions).enumerate() {
                let got: Vec<String> = log.iter().map(|o| o.to_string()).collect();
                let exp: Vec<String> = want["expected"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
                assert_eq!(got.len(), exp.len(), "{run} session {i}: number of operations");
                for (k, (g, e)) in got.iter().zip(&exp).enumerate() { assert_eq!(g, e, "{run} session {i} op {k}"); }
            }
        }
    }

    // ---- fault handling: a controller simulated from scratch, with switches for every kind of misbehaviour ----

    /// The trace and the last-fault slot are process-wide, so tests that use them take turns.
    fn guard() -> std::sync::MutexGuard<'static, ()> {
        static G: std::sync::Mutex<()> = std::sync::Mutex::new(());
        G.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[derive(Clone)]
    struct Knobs {
        begin: u8,
        hash: Option<u8>,        // status instead of a hash for every request
        data: u8,                // status after each block
        commit: [u8; 2],
        keeps: bool,             // does the controller really keep what was committed?
        stray: bool,             // a reply to some other command arrives before every real reply
        die_after_blocks: Option<u32>, // stops answering after this many written blocks
        unknown_begin_once: bool, // answers the first begin with status 3 (restart first)
        not_in_progress_at_block: Option<u32>, // status 9 on the n-th block write, once
        stage2_busy_until_others: bool, // stage 2 answers begin with 4 (in use) while any other stage is still old
        stage3_clobbers_4: bool, // committing stage 3 changes what stage 4 reports (they share a flash address)
        stage2_always_busy: bool, // stage 2 never accepts a begin
    }
    impl Knobs { fn ok() -> Knobs { Knobs { begin: 0, hash: None, data: 0, commit: [0x05, 0x03], keeps: true, stray: false, die_after_blocks: None, unknown_begin_once: false, not_in_progress_at_block: None, stage2_busy_until_others: false, stage3_clobbers_4: false, stage2_always_busy: false } } }

    struct Dev { ver: std::collections::HashMap<u32, (u16, u16, u32)>, pending: Option<(u32, (u16, u16, u32))>, written: u32, begins: u32, k: Knobs,
                 hashes: std::collections::HashMap<u32, [u8; 20]>, resets: u32 }
    struct Fake { dev: std::rc::Rc<std::cell::RefCell<Dev>>, out: VecDeque<Vec<u8>>, dseq: u8, total: usize, payload: Vec<u8> }

    fn fake_dev(stages: &[PlanStage], old: (u16, u16, u32), k: Knobs) -> std::rc::Rc<std::cell::RefCell<Dev>> {
        std::rc::Rc::new(std::cell::RefCell::new(Dev { ver: stages.iter().map(|s| (s.stage, old)).collect(), pending: None, written: 0, begins: 0, k, hashes: Default::default(), resets: 0 }))
    }
    impl Fake {
        fn open(dev: &std::rc::Rc<std::cell::RefCell<Dev>>) -> Fake {
            let mut ann = vec![0x02, 0x20, 0x08, 0x1c]; ann.resize(32, 0);
            Fake { dev: dev.clone(), out: VecDeque::from(vec![ann]), dseq: 1, total: 0, payload: Vec::new() }
        }
        fn reply(&mut self, payload: &[u8]) {
            if self.dev.borrow().k.die_after_blocks.map_or(false, |n| self.dev.borrow().written >= n) { return; }
            if self.dev.borrow().k.stray {
                let mut p = vec![0x0c, 0x30, self.dseq, 3, 0x7f, 0x00, 0x00];
                self.dseq = self.dseq.wrapping_add(1);
                p.truncate(7); self.out.push_back(p);
            }
            let mut p = vec![0x0c, 0x30, self.dseq, payload.len() as u8];
            p.extend_from_slice(payload);
            self.dseq = self.dseq.wrapping_add(1);
            self.out.push_back(p);
        }
        fn ack(&mut self, seq: u8, recv: u16, window: u16) {
            let mut p = vec![0x01, 0x20, seq, 0x09, 0x00, 0x0c, 0x20];
            p.extend_from_slice(&recv.to_le_bytes());
            p.extend_from_slice(&[0, 0]);
            p.extend_from_slice(&window.to_le_bytes());
            self.out.push_back(p);
        }
    }
    impl Link for Fake {
        fn send(&mut self, p: &[u8]) -> Result<(), String> {
            match (p[0], p[1]) {
                (0x05, _) => { if p.len() > 4 && p[4] == 0x07 { self.dev.borrow_mut().resets += 1; } }
                (0x0d, _) | (0x01, _) | (0x0a, _) => {}
                (0x0c, 0x30) => {
                    let len = p[3] as usize;
                    let pl = p[4..4 + len].to_vec();
                    self.ack(p[2], len as u16, 0);
                    match pl[0] {
                        0x00 => { let mut r = vec![0x00, 0x00, 0x02, 0x00, 0x5e, 0x04, 0x12, 0x0b]; r.resize(14, 0); self.reply(&r) }
                        0x01 => {
                            let stage = u32::from_le_bytes(pl[1..5].try_into().unwrap());
                            let v = self.dev.borrow().ver[&stage];
                            let mut r = vec![0x01, 0x00];
                            r.extend_from_slice(&stage.to_le_bytes());
                            r.extend_from_slice(&v.0.to_le_bytes()); r.extend_from_slice(&v.1.to_le_bytes()); r.extend_from_slice(&v.2.to_le_bytes());
                            self.reply(&r)
                        }
                        0x02 => {
                            let stage = u32::from_le_bytes(pl[1..5].try_into().unwrap());
                            let ver = (u16::from_le_bytes([pl[13], pl[14]]), u16::from_le_bytes([pl[15], pl[16]]), u32::from_le_bytes([pl[17], pl[18], pl[19], pl[20]]));
                            let st = { let mut d = self.dev.borrow_mut(); d.begins += 1;
                                let busy = stage == 2 && (d.k.stage2_always_busy || (d.k.stage2_busy_until_others && d.ver.iter().any(|(s, v)| *s != 2 && (*v == (5, 0, 0) || *v == (0, 0, 0)))));
                                if busy { 4 } else if d.k.unknown_begin_once && d.begins == 1 { 3 } else { if d.k.begin == 0 { d.pending = Some((stage, ver)); } d.k.begin } };
                            self.reply(&[0x02, st])
                        }
                        0x03 => {
                            let addr = u32::from_le_bytes(pl[1..5].try_into().unwrap());
                            let forced = self.dev.borrow().k.hash;
                            if let Some(h) = forced { self.reply(&[0x03, h]); return Ok(()); }
                            let hash = self.dev.borrow().hashes.get(&addr).copied().unwrap_or_else(|| sha1_of(&[0xff; 0x1000]));
                            let mut r = vec![0x03, 0x00]; r.extend_from_slice(&hash); self.reply(&r)
                        }
                        0x05 => {
                            let (reply, apply) = { let d = self.dev.borrow(); (d.k.commit, d.k.keeps && d.k.commit == [0x05, 0x03]) };
                            if apply { let mut d = self.dev.borrow_mut(); if let Some((st, v)) = d.pending.take() { d.ver.insert(st, v); if st == 3 && d.k.stage3_clobbers_4 { d.ver.insert(4, (9, 9, 9)); } } }
                            self.reply(&reply)
                        }
                        x => panic!("host sent unknown firmware op {x:02x}"),
                    }
                }
                (0x0c, f) if f & 0xe0 == 0xa0 || f & 0xf0 == 0xf0 => {
                    let (len, off) = if p[3] & 0x80 != 0 && p[4] == 0 { ((p[3] & 0x7f) as usize, p[5] as usize) }
                                     else { (p[3] as usize, ((p[4] & 0x7f) as usize) | ((p[5] as usize) << 7)) };
                    if f & 0xf0 == 0xf0 {
                        self.total = off; self.payload.clear(); self.payload.extend_from_slice(&p[6..6 + len]);
                        self.ack(p[2], len as u16, 512.min(self.total - len) as u16);
                    } else if len == 0 {
                        assert_eq!(self.payload.len(), self.total);
                        assert_eq!(self.total, 8 + 0x1000);
                        // Stages 4 and 3 share addresses. Only the last accepted write determines the next hash.
                        let addr = u32::from_le_bytes(self.payload[4..8].try_into().unwrap());
                        let status = {
                            let mut d = self.dev.borrow_mut(); d.written += 1;
                            if d.k.not_in_progress_at_block == Some(d.written) { d.k.not_in_progress_at_block = None; 9 }
                            else { if d.k.data == 0 { d.hashes.insert(addr, sha1_of(&self.payload[8..])); } d.k.data }
                        };
                        self.reply(&[0x04, status]);
                    } else {
                        assert_eq!(off, self.payload.len());
                        self.payload.extend_from_slice(&p[6..6 + len]);
                        if f & 0xf0 == 0xb0 {
                            let received = self.payload.len();
                            self.ack(p[2], received as u16, 512.min(self.total - received) as u16);
                        }
                    }
                }
                _ => panic!("host sent an unexpected packet {}", image::hex(p)),
            }
            Ok(())
        }
        fn recv(&mut self, _t: Duration) -> Result<Option<Vec<u8>>, String> { Ok(self.out.pop_front()) }
    }

    /// Two stages of two blocks each; the controller starts at 5.0.0 and the image is 5.23.6.
    fn synthetic() -> (Vec<u8>, Vec<u8>) {
        let a: Vec<u8> = (0..0x2000u32).map(|i| (i % 251) as u8).collect();
        let b: Vec<u8> = (0..0x2000u32).map(|i| (i % 241) as u8).collect();
        (a, b)
    }
    fn fplan<'a>(a: &'a [u8], b: &'a [u8]) -> Vec<PlanStage<'a>> {
        vec![PlanStage { stage: 2, addr: 0x1000_5000, len: 0x2000, ver: (5, 23, 6), data: a }, PlanStage { stage: 4, addr: 0x1002_7000, len: 0x2000, ver: (5, 23, 6), data: b }]
    }
    fn run(k: Knobs) -> (Result<Vec<Vec<Op>>, String>, std::rc::Rc<std::cell::RefCell<Dev>>) {
        let (a, b) = synthetic();
        let stages = fplan(&a, &b);
        let dev = fake_dev(&stages, (5, 0, 0), k);
        let d2 = dev.clone();
        let r = run_update(|_| Ok(Fake::open(&d2)), &stages, Some((0x045e, 0x0b12)), &mut |_| {});
        (r, dev)
    }

    #[test]
    fn a_healthy_controller_is_updated_and_no_fault_is_left_behind() {
        let _g = guard();
        let (r, dev) = run(Knobs::ok());
        assert!(r.is_ok(), "{r:?}");
        assert!(last_fault().is_none());
        assert_eq!(dev.borrow().written, 4);
        assert!(dev.borrow().ver.values().all(|v| *v == (5, 23, 6)));
    }

    #[test]
    fn stray_replies_to_other_commands_are_ignored_like_windows_does() {
        let _g = guard();
        let (r, dev) = run(Knobs { stray: true, ..Knobs::ok() });
        assert!(r.is_ok(), "{r:?}");
        assert!(dev.borrow().ver.values().all(|v| *v == (5, 23, 6)));
        assert!(trace_text().contains("ignored a message"));
    }

    #[test]
    fn begin_status_4_on_every_stage_stops_cleanly_before_anything_is_written() {
        let _g = guard();
        let (r, dev) = run(Knobs { begin: 4, ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.state, f.status, f.stage), ("component-in-use", State::Untouched, Some(4), Some(2)));
        assert_eq!(dev.borrow().written, 0);
        assert!(f.advice().contains("safe to unplug"));
    }

    #[test]
    fn begin_status_4_skips_the_stage_and_writes_it_after_the_others() {
        let _g = guard();
        let (r, dev) = run(Knobs { stage2_busy_until_others: true, ..Knobs::ok() });
        assert!(r.is_ok(), "{r:?}");
        assert!(last_fault().is_none());
        assert!(dev.borrow().ver.values().all(|v| *v == (5, 23, 6)), "all stages updated");
        assert_eq!(dev.borrow().written, 4, "each stage written exactly once");
        assert!(trace_text().contains("is in use (status 4): skipping"));
    }

    #[test]
    fn in_use_stage_2_is_written_last_in_the_real_2_4_3_order_with_a_shared_address() {
        let _g = guard();
        let a: Vec<u8> = (0..0x2000u32).map(|i| (i % 251) as u8).collect();
        let b: Vec<u8> = (0..0x2000u32).map(|i| (i % 241) as u8).collect();
        let c: Vec<u8> = (0..0x2000u32).map(|i| (i % 239) as u8).collect();
        let stages = vec![
            PlanStage { stage: 2, addr: 0x1000_5000, len: 0x2000, ver: (5, 23, 6), data: &a },
            PlanStage { stage: 4, addr: 0x1002_7000, len: 0x2000, ver: (5, 23, 330), data: &b },
            PlanStage { stage: 3, addr: 0x1002_7000, len: 0x2000, ver: (5, 23, 6), data: &c },
        ];
        let dev = fake_dev(&stages, (5, 0, 0), Knobs { stage2_busy_until_others: true, stage3_clobbers_4: true, ..Knobs::ok() });
        let d2 = dev.clone();
        let r = run_update(|_| Ok(Fake::open(&d2)), &stages, Some((0x045e, 0x0b12)), &mut |_| {});
        assert!(r.is_ok(), "{r:?} / {:?}", last_fault().map(|f| f.code));
        let d = dev.borrow();
        assert_eq!(d.ver[&2], (5, 23, 6));
        assert_eq!(d.ver[&3], (5, 23, 6));
        assert_eq!(d.written, 6, "each of the three stages written exactly once");
        for (i, block) in c.chunks_exact(0x1000).enumerate() {
            let addr = stages[1].addr + i as u32 * 0x1000;
            assert_eq!(d.hashes[&addr], sha1_of(block), "stage 3 must replace stage 4 at {addr:#x}");
        }
    }

    #[test]
    fn resuming_after_an_interrupted_stage_3_does_not_rewrite_stage_4() {
        let _g = guard();
        let a: Vec<u8> = (0..0x2000u32).map(|i| (i % 251) as u8).collect();
        let b: Vec<u8> = (0..0x2000u32).map(|i| (i % 241) as u8).collect();
        let c: Vec<u8> = (0..0x2000u32).map(|i| (i % 239) as u8).collect();
        let stages = vec![
            PlanStage { stage: 2, addr: 0x1000_5000, len: 0x2000, ver: (5, 23, 6), data: &a },
            PlanStage { stage: 4, addr: 0x1002_7000, len: 0x2000, ver: (5, 23, 330), data: &b },
            PlanStage { stage: 3, addr: 0x1002_7000, len: 0x2000, ver: (5, 23, 6), data: &c },
        ];
        let dev = fake_dev(&stages, (5, 0, 0), Knobs { stage2_busy_until_others: true, stage3_clobbers_4: true, ..Knobs::ok() });
        { let mut d = dev.borrow_mut(); d.ver.insert(4, (5, 23, 330)); d.ver.insert(3, (0, 0, 0)); }
        let d2 = dev.clone();
        let r = run_update(|_| Ok(Fake::open(&d2)), &stages, Some((0x045e, 0x0b12)), &mut |_| {});
        assert!(r.is_ok(), "{r:?} / {:?}", last_fault().map(|f| f.code));
        let d = dev.borrow();
        assert_eq!(d.ver[&2], (5, 23, 6));
        assert_eq!(d.ver[&3], (5, 23, 6));
        assert_eq!(d.written, 4, "only stages 3 and 2 written (two blocks each); stage 4 left alone");
    }

    #[test]
    fn a_stage_that_never_frees_up_stops_after_the_others_and_says_so() {
        let _g = guard();
        let (r, dev) = run(Knobs { stage2_always_busy: true, ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!(f.code, "component-in-use");
        assert_eq!(f.state, State::EarlierStagesDone, "the advice must not say nothing was written");
        let d = dev.borrow();
        assert_ne!(d.ver[&2], (5, 23, 6));
        assert!(d.ver.iter().filter(|(s, _)| **s != 2).all(|(_, v)| *v == (5, 23, 6)));
    }

    #[test]
    fn an_unknown_begin_status_stops_cleanly_and_is_named() {
        let _g = guard();
        let (r, dev) = run(Knobs { begin: 21, ..Knobs::ok() });
        assert!(r.unwrap_err().contains("status 21"));
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.status, f.state), ("begin-refused", Some(21), State::Untouched));
        assert_eq!(dev.borrow().written, 0);
        assert_eq!(f.json()["status"], 21);
    }

    #[test]
    fn begin_status_3_restarts_the_controller_and_goes_on() {
        let _g = guard();
        let (r, dev) = run(Knobs { unknown_begin_once: true, ..Knobs::ok() });
        assert!(r.is_ok(), "{r:?}");
        assert!(dev.borrow().resets >= 1);
        assert!(dev.borrow().ver.values().all(|v| *v == (5, 23, 6)));
    }

    #[test]
    fn status_9_in_the_middle_of_a_write_restarts_and_the_finished_blocks_are_not_sent_again() {
        let _g = guard();
        let (r, dev) = run(Knobs { not_in_progress_at_block: Some(2), ..Knobs::ok() });
        assert!(r.is_ok(), "{r:?}");
        assert!(dev.borrow().ver.values().all(|v| *v == (5, 23, 6)));
        // block 2 was refused with 9, so it is written again after the restart; block 1 of that stage is skipped by its hash
        assert_eq!(dev.borrow().written, 5);
    }

    #[test]
    fn a_refused_block_stops_and_says_the_write_is_partial() {
        let _g = guard();
        let (r, _dev) = run(Knobs { data: 5, ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.status, f.state, f.stage), ("block-rejected", Some(5), State::StagePartial, Some(2)));
        assert_eq!(f.block_addr, Some(0x1000_5000));
        assert!(f.advice().contains("Microsoft's Xbox Accessories app"));
    }

    #[test]
    fn a_hash_refusal_is_named_and_nothing_is_written() {
        let _g = guard();
        let (r, dev) = run(Knobs { hash: Some(21), ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.status, f.state), ("hash-refused", Some(21), State::StageBegun));
        assert_eq!(dev.borrow().written, 0);
    }

    #[test]
    fn an_unknown_commit_reply_is_a_fault_in_the_partial_state_after_the_data() {
        let _g = guard();
        let (r, _dev) = run(Knobs { commit: [0x05, 0x15], ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.status), ("commit-unexpected", Some(0x15)));
        assert_eq!(f.state, State::StagePartial);
    }

    #[test]
    fn a_controller_that_stops_answering_mid_write_is_reported_with_its_position() {
        let _g = guard();
        let (r, _dev) = run(Knobs { die_after_blocks: Some(1), ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.state, f.stage), ("no-answer", State::StagePartial, Some(2)));
        assert_eq!(f.block_addr, Some(0x1000_5000)); // the answer to the first block never came
    }

    #[test]
    fn a_controller_that_does_not_keep_the_write_is_not_written_twice() {
        let _g = guard();
        let (r, dev) = run(Knobs { keeps: false, ..Knobs::ok() });
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!(f.code, "not-kept");
        assert_eq!(dev.borrow().begins, 1, "the stage must not be started a second time");
    }

    #[test]
    fn a_controller_that_always_asks_for_a_restart_is_given_up_on() {
        let _g = guard();
        let (a, b) = synthetic();
        let stages = fplan(&a, &b);
        let dev = fake_dev(&stages, (5, 0, 0), Knobs::ok());
        dev.borrow_mut().k.begin = 3;
        let d2 = dev.clone();
        let r = run_update(|_| Ok(Fake::open(&d2)), &stages, None, &mut |_| {});
        assert!(r.is_err());
        assert_eq!(last_fault().unwrap().code, "restart-loop");
        assert_eq!(dev.borrow().written, 0);
    }

    #[test]
    fn a_different_model_is_refused_before_anything_else_happens() {
        let _g = guard();
        let (a, b) = synthetic();
        let stages = fplan(&a, &b);
        let dev = fake_dev(&stages, (5, 0, 0), Knobs::ok());
        let d2 = dev.clone();
        let r = run_update(|_| Ok(Fake::open(&d2)), &stages, Some((0x045e, 0x02ea)), &mut |_| {}); // fake says 0b12
        assert!(r.is_err());
        let f = last_fault().unwrap();
        assert_eq!((f.code, f.state), ("identity-mismatch", State::Untouched));
        assert_eq!(dev.borrow().begins, 0);
    }

    #[test]
    fn a_link_that_cannot_be_opened_is_a_fault_too() {
        let _g = guard();
        let (a, b) = synthetic();
        let stages = fplan(&a, &b);
        let r = run_update(|_| -> Result<Fake, String> { Err("no such device".into()) }, &stages, None, &mut |_| {});
        assert!(r.is_err());
        assert_eq!(last_fault().unwrap().code, "link-error");
    }

    #[test]
    fn every_fault_has_advice_that_matches_what_the_controller_holds() {
        for state in [State::Untouched, State::EarlierStagesDone, State::StageBegun, State::StagePartial, State::StageCommitted] {
            for code in ["no-answer", "data-stalled", "link-error", "bad-reply", "identity-mismatch", "begin-refused", "component-in-use", "hash-refused", "block-rejected", "commit-unexpected", "not-kept", "restart-loop", "too-many-sessions", "stopped"] {
                let f = Fault { code, detail: String::new(), stage: None, block_addr: None, status: None, state };
                let a = f.advice();
                assert!(a.len() > 40 && a.ends_with('.'), "{code}/{state:?}");
                if state == State::Untouched { assert!(a.contains("safe to unplug")); } else { assert!(a.contains("run it again") || a.contains("running the update again")); }
            }
        }
    }

    /// Every real firmware image on disk: the manifest checks must accept it, and the part Windows marks critical must be
    /// exactly the boot part (stage 1) that XPadZap has never written, so the new rule changes nothing for known models.
    #[test]
    fn the_critical_flag_is_the_boot_part_in_every_real_image() {
        let dir = match std::env::var("XPADZAP_FW_DIR") { Ok(d) => d, Err(_) => { eprintln!("XPADZAP_FW_DIR not set: skipping"); return; } };
        let mut n = 0;
        for e in std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".bin") { continue; }
            let data = std::fs::read(e.path()).unwrap();
            let img = image::parse(&data).unwrap_or_else(|er| panic!("{name}: {er}"));
            // (the Dura/Norl/Orre/Nico/Park images use another layout that XPadZap refuses anyway; one of them has a stage 1 that is NOT flagged)
            if image::layout_problems(&img, &name).is_empty() {
                for s in &img.stages { assert_eq!(s.critical(), s.stage == 1, "{name}: stage {}", s.stage); }
                let p = plan(&data).unwrap();
                assert!(p.iter().all(|s| s.stage != 1), "{name}");
                assert_eq!(p.len(), img.stages.iter().filter(|s| !s.critical()).count(), "{name}");
            }
            n += 1;
        }
        assert!(n > 0, "no firmware files found in XPADZAP_FW_DIR");
    }
}
