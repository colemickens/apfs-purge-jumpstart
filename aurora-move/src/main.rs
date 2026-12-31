//! Moves Aurora's partitions left into the free space after macOS.
//! See README.md. Changes are only made in Recovery and with --write.
mod engine;
mod guard;
#[cfg(test)]
mod tests;

use engine::*;
use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io::Write,
    os::{fd::AsRawFd, unix::fs::FileExt, unix::fs::FileTypeExt, unix::fs::OpenOptionsExt},
    process::Command,
};

// The partition UUIDs are placeholders, so this refuses every disk as published.
#[cfg(not(feature = "testlayout"))]
const LAYOUT: Layout = Layout {
    disk_blocks: 1_000_555_581_440 / 4096,
    parts: [
        Part { name: "stub", guid: "11111111-1111-4111-8111-111111111111", first: 198_945_204, blocks: 1_464_832 },
        Part { name: "EFI", guid: "22222222-2222-4222-8222-222222222222", first: 200_410_036, blocks: 131_072 },
        Part { name: "boot", guid: "33333333-3333-4333-8333-333333333333", first: 200_541_108, blocks: 262_144 },
        Part { name: "root", guid: "44444444-4444-4444-8444-444444444444", first: 200_803_252, blocks: 42_162_176 },
    ],
    target: 171_039_488,  // first 1 MiB boundary after macOS
    journal: 171_039_300, // between macOS and the target
    chunk: 2048,
};
#[cfg(any(feature = "testlayout", test))]
#[cfg_attr(test, allow(dead_code))]
const TEST_LAYOUT: Layout = Layout {
    disk_blocks: 4000,
    parts: [
        Part { name: "stub", guid: "00000000-0000-4000-8000-000000000003", first: 1500, blocks: 100 },
        Part { name: "EFI", guid: "00000000-0000-4000-8000-000000000004", first: 1600, blocks: 20 },
        Part { name: "boot", guid: "00000000-0000-4000-8000-000000000005", first: 1620, blocks: 30 },
        Part { name: "root", guid: "00000000-0000-4000-8000-000000000006", first: 1650, blocks: 1700 },
    ],
    target: 512,
    journal: 505,
    chunk: 64,
};
#[cfg(feature = "testlayout")]
const LAYOUT: Layout = TEST_LAYOUT;

unsafe extern "C" {
    fn CC_SHA256_Init(c: *mut c_void) -> i32;
    fn CC_SHA256_Update(c: *mut c_void, data: *const u8, len: u32) -> i32;
    fn CC_SHA256_Final(out: *mut u8, c: *mut c_void) -> i32;
    fn ioctl(fd: i32, request: u64, ...) -> i32;
    fn signal(sig: i32, handler: usize) -> usize;
}
pub(crate) struct Sha([u64; 32]); // larger than CC_SHA256_CTX (104 bytes)
impl Sha {
    pub fn new() -> Self {
        let mut s = Self([0; 32]);
        // SAFETY: the context is large enough and aligned.
        unsafe { CC_SHA256_Init(s.0.as_mut_ptr().cast()) };
        s
    }
    pub fn update(&mut self, b: &[u8]) {
        // SAFETY: b is valid for its length, which is at most one chunk.
        unsafe { CC_SHA256_Update(self.0.as_mut_ptr().cast(), b.as_ptr(), b.len() as u32) };
    }
    pub fn finish(mut self) -> [u8; 32] {
        let mut out = [0; 32];
        // SAFETY: out holds the 32-byte digest.
        unsafe { CC_SHA256_Final(out.as_mut_ptr(), self.0.as_mut_ptr().cast()) };
        out
    }
}

// The window may be closed while this runs, so output errors are ignored.
macro_rules! say { ($($t:tt)*) => {{ let _ = writeln!(std::io::stdout(), $($t)*); }} }

struct Raw {
    f: File,
    blocks: u64,
}
impl Raw {
    fn open(path: &str, write: bool) -> Result<Self> {
        // While another partition of the disk is in use, as macOS's always is in
        // Recovery, macOS allows writers only with a shared lock (EBUSY otherwise).
        // What this tool writes to is unmounted or outside every partition.
        const O_NONBLOCK: i32 = 0x4;
        const O_SHLOCK: i32 = 0x10;
        let f = OpenOptions::new()
            .read(true)
            .write(write)
            .custom_flags(if write { O_SHLOCK | O_NONBLOCK } else { 0 })
            .open(path)
            .map_err(|e| format!("cannot open {path}{}: {e}", if write { " for writing" } else { "" }))?;
        if !f.metadata().map_err(|e| e.to_string())?.file_type().is_char_device() {
            return Err(format!("{path} is not a raw disk (/dev/rdiskN)"));
        }
        let (mut size, mut count) = (0u32, 0u64);
        // SAFETY: DKIOCGETBLOCKSIZE and DKIOCGETBLOCKCOUNT fill a u32 and a u64.
        let ok = unsafe {
            ioctl(f.as_raw_fd(), 0x4004_6418, &mut size) == 0 && ioctl(f.as_raw_fd(), 0x4008_6419, &mut count) == 0
        };
        if !ok || (size as usize != BS && !cfg!(feature = "testlayout")) {
            return Err(format!("{path} does not have {BS}-byte blocks"));
        }
        Ok(Self { f, blocks: count * size as u64 / BS as u64 })
    }
}
impl Dev for Raw {
    fn blocks(&self) -> u64 {
        self.blocks
    }
    fn read(&mut self, lba: u64, b: &mut [u8]) -> Result<()> {
        self.f.read_exact_at(b, lba * BS as u64).map_err(|e| format!("reading block {lba}: {e}"))
    }
    fn write(&mut self, lba: u64, b: &[u8]) -> Result<()> {
        if !b.len().is_multiple_of(BS) || !LAYOUT.may_write(lba, (b.len() / BS) as u64) {
            return Err(format!("BUG: refused to write {} bytes at block {lba}", b.len()));
        }
        self.f.write_all_at(b, lba * BS as u64).map_err(|e| format!("writing block {lba}: {e}"))
    }
    fn sync(&mut self) -> Result<()> {
        // SAFETY: DKIOCSYNCHRONIZECACHE takes no argument.
        if unsafe { ioctl(self.f.as_raw_fd(), 0x2000_6416) } != 0 {
            return Err(format!("flushing the disk: {}", std::io::Error::last_os_error()));
        }
        Ok(())
    }
}

fn run(cmd: &str, args: &[&str]) -> Result<String> {
    let o = Command::new(cmd).args(args).output().map_err(|e| format!("{cmd}: {e}"))?;
    if !o.status.success() {
        return Err(format!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}
fn info(what: &str, key: &str) -> Result<String> {
    let plist = run("/usr/sbin/diskutil", &["info", "-plist", what])?;
    let mark = format!("<key>{key}</key>");
    let rest = plist.split_once(&mark).ok_or(format!("{what} has no {key}"))?.1;
    let v = rest.split_once("<string>").and_then(|r| r.1.split_once("</string>"));
    Ok(v.ok_or(format!("cannot read {key} of {what}"))?.0.to_string())
}
fn mounted(device: &str) -> Result<bool> {
    let sub = format!("{device}s");
    Ok(run("/sbin/mount", &[])?.lines().any(|l| {
        let dev = l.strip_prefix("/dev/").and_then(|l| l.split(' ').next()).unwrap_or("");
        dev == device || dev.starts_with(&sub)
    }))
}

/// Is the system in `container` (diskN) the one that is running? Recovery also
/// mounts something at / and /System/Volumes/Data, but from elsewhere.
fn running_from(mounts: &str, container: &str) -> Option<String> {
    let dev = format!("/dev/{container}s");
    let here = |l: &&str| l.contains(" on / (") || l.contains(" on /System/Volumes/Data (");
    mounts.lines().filter(here).find(|l| l.starts_with(&dev)).map(String::from)
}
/// Get everything out of the way before writing. `macos` is the partition UUID.
fn prepare(macos: &str) -> Result<()> {
    let container = info(macos, "APFSContainerReference")?;
    if let Some(l) = running_from(&run("/sbin/mount", &[])?, &container) {
        return Err(format!("--write only works in macOS Recovery, but macOS is running from its own volume:\n  {l}\nNothing was changed"));
    }
    match run("/usr/bin/pmset", &["-g", "batt"]) {
        Ok(s) if s.contains("'Battery Power'") => return Err("plug in the charger first".into()),
        Ok(s) if s.contains("'AC Power'") => {}
        _ => say!("Cannot tell whether the charger is connected. Make sure that it is."),
    }
    let pid = std::process::id().to_string();
    if Command::new("/usr/bin/caffeinate").args(["-dims", "-w", &pid]).spawn().is_err() {
        say!("Cannot prevent sleep. Press Shift now and then until this ends.");
    }
    // Refuse all new mounts, then unmount what is about to move.
    guard::hold()?;
    std::thread::sleep(std::time::Duration::from_secs(1));
    let container = info(LAYOUT.parts[0].guid, "APFSContainerReference")?;
    let esp = info(LAYOUT.parts[1].guid, "DeviceIdentifier")?;
    if mounted(&container)? {
        run("/usr/sbin/diskutil", &["unmountDisk", &container])?;
    }
    if mounted(&esp)? {
        run("/usr/sbin/diskutil", &["unmount", &esp])?;
    }
    if mounted(&container)? || mounted(&esp)? {
        return Err("the stub or EFI partition is still mounted".into());
    }
    Ok(())
}
fn confirm(word: &str) -> Result<()> {
    say!("\nType {word} to go ahead, or anything else to stop:");
    let mut s = String::new();
    std::io::stdin().read_line(&mut s).map_err(|e| e.to_string())?;
    if s.trim() == word { Ok(()) } else { Err("not confirmed; nothing was changed".into()) }
}
fn show(s: &State) {
    let mut used = s.table.used();
    used.sort_by_key(|e| e.first);
    let gb = |b: u64| b as f64 * BS as f64 / 1e9;
    let mut end = None;
    for e in used {
        if let Some(end) = end.filter(|x| e.first > x + 256) {
            say!("       {end:>10} {:>7.1} GB  (free)", gb(e.first - end));
        }
        let ours = LAYOUT.parts.iter().find(|p| p.guid == e.guid);
        say!("  {:>3}  {:>10} {:>7.1} GB  {}", e.index, e.first, gb(e.last + 1 - e.first), ours.map_or(e.name.as_str(), |p| p.name));
        end = Some(e.last + 1);
    }
    say!("Partitions: {:?}{}", s.place, if s.healthy { "" } else { " (the two table copies differ)" });
    match s.journal.as_ref().map(|j| j.state) {
        Some(1 | 2) => say!("Root: PARTLY MOVED. Do not start Aurora. Run: root --write"),
        Some(_) if s.place == Place::Front => say!("Root: copied, table not switched. Do not start Aurora. Run: root --write"),
        _ => {}
    }
}

fn main() {
    if let Err(e) = real_main() {
        say!("\nSTOPPED: {e}");
        std::process::exit(1);
    }
}
fn real_main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut write = false;
    args.retain(|a| {
        write |= a == "--write";
        a != "--write"
    });
    let path = args.get(1).map_or("/dev/rdisk0", String::as_str).to_string();
    let cmd = args.first().map_or("", String::as_str);
    if args.len() > 2 || !["status", "front", "undo-front", "root"].contains(&cmd) || (cmd == "status" && write) {
        return Err("use: aurora-move status | front | undo-front | root  [/dev/rdiskN] [--write]\n\
            Without --write nothing is changed."
            .into());
    }
    let mut dev = Raw::open(&path, false)?;
    let mut last = 0;
    let mut out = |s: &str| say!("{s}");
    let mut progress = |done: u64, total: u64| {
        let pct = done * 100 / total;
        if pct / 10 != last / 10 && pct > 0 {
            say!("  {pct}%");
        }
        last = pct % 100;
    };
    let mut m = Mover { d: &mut dev, l: &LAYOUT, say: &mut out, progress: &mut progress, touched_table: false };
    let s = m.state()?;
    show(&s);
    if cmd == "status" {
        return Ok(());
    }
    let busy = s.journal.is_some();
    if !write {
        if !s.healthy {
            return Err("the two copies of the partition table differ. If a --write command was interrupted, run that command again. If not, do NOT continue; get help".into());
        }
        if cmd == "root" && s.place == Place::Original {
            return Err("run front first".into());
        }
        if cmd != "root" && (busy || s.place == Place::Final) {
            return Err("root has started to move; this step is no longer possible".into());
        }
        if !busy {
            m.contents(s.place)?;
            let (_, dynamic) = m.luks(m.l.at(s.place)[3].0)?;
            say!("LUKS: {}", if dynamic { "grows with its partition" } else { "has a FIXED size; it will need cryptsetup resize" });
            let at = m.l.at(s.place);
            let (first, n) = if cmd == "root" { (at[3].0, at[3].1 + 1 - at[3].0) } else { (at[0].0, at[2].1 + 1 - at[0].0) };
            say!("Reading everything that would be copied");
            m.readable(first, n)?;
        }
        say!("\nDRY RUN PASSED. Nothing was changed.");
        return Ok(());
    }
    drop(dev);
    let used = s.table.used();
    let before = used.iter().filter(|e| e.last < LAYOUT.journal).max_by_key(|e| e.last);
    let macos = before.ok_or("cannot find the macOS partition")?.guid.clone();
    let (word, text) = match cmd {
        "front" => ("FRONT", "This moves the stub, EFI and boot. undo-front can move them back."),
        "undo-front" => ("UNDO", "This moves the stub, EFI and boot back."),
        _ => ("ROOT", "This moves root. There is NO UNDO. Once started, finish it before starting Aurora."),
    };
    say!("\n{text}");
    confirm(word)?;
    if !cfg!(feature = "testlayout") {
        prepare(&macos)?;
    }
    // Ctrl-C and a closed window are ignored. An interruption is survivable,
    // but there is no reason to invite one.
    for s in [1, 2, 15] {
        // SAFETY: 1 is SIG_IGN.
        unsafe { signal(s, 1) };
    }
    let mut dev = Raw::open(&path, true)?;
    let mut m = Mover { d: &mut dev, l: &LAYOUT, say: &mut out, progress: &mut progress, touched_table: false };
    let done = match cmd {
        "front" => m.front(false),
        "undo-front" => m.front(true),
        _ => m.root(),
    };
    let touched = m.touched_table;
    let after = m.state();
    match &after {
        Ok(s) => show(s),
        Err(e) => say!("Cannot read the state: {e}"),
    }
    if let Err(e) = done {
        let safe = !touched && after.is_ok_and(|s| s.healthy && s.journal.is_none());
        let next = if e.contains("GET HELP") {
            "Leave this Mac on, or start macOS. Change nothing on the disk."
        } else if safe {
            "Everything is still usable where the table says. It is safe to restart or to try again."
        } else {
            "Do NOT restart yet. Run the same command again to continue."
        };
        return Err(format!("{e}\n{next}"));
    }
    say!("\nDONE. Restart now.");
    Ok(())
}
