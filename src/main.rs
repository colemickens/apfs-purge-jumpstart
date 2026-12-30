use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::fd::AsRawFd,
    os::unix::fs::{FileExt, FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
macro_rules! ensure {
    ($ok:expr,$reason:expr) => {
        if !($ok) {
            return Err($reason.into());
        }
    };
}
mod apfs;
mod guard;
use apfs::{B, State};

unsafe extern "C" {
    fn CC_SHA256(data: *const u8, len: u32, out: *mut u8) -> *mut u8;
    fn ioctl(fd: i32, request: u64, ...) -> i32;
}
/// File::sync_all is F_FULLFSYNC, which raw devices reject with ENOTTY.
fn flush(f: &File) -> Result<()> {
    const DKIOCSYNCHRONIZECACHE: u64 = 0x2000_6416; // _IO('d', 22), sys/disk.h
    if f.metadata()?.file_type().is_char_device() {
        // SAFETY: the descriptor is open and this request takes no argument.
        ensure!(
            unsafe { ioctl(f.as_raw_fd(), DKIOCSYNCHRONIZECACHE) } == 0,
            format!("cannot flush device: {}", std::io::Error::last_os_error())
        );
        return Ok(());
    }
    Ok(f.sync_all()?)
}
fn sha(data: &[u8]) -> String {
    let mut out = [0u8; 32];
    // SAFETY: CommonCrypto reads the specified input length and writes 32 bytes.
    unsafe {
        CC_SHA256(
            data.as_ptr(),
            u32::try_from(data.len()).unwrap(),
            out.as_mut_ptr(),
        );
    }
    out.iter().map(|b| format!("{b:02x}")).collect()
}
const HELP: &str = "apfs-purge-jumpstart — experimental macOS APFS tool
  inspect [diskNsM | --image FILE]        Read the running store by default
  verify  [diskNsM | --image FILE]        Inspect, then run a read-only filesystem check
  remove   diskNsM | --image FILE         Dry run, offline only
    --backup NEW_FILE                     Dry run that also saves the backup
    --apply UUID --sha256 HASH --backup NEW_FILE   Required together to write
  resume   diskNsM | --image FILE --backup FILE [--apply UUID]
                                          Finish an interrupted remove. Without
                                          --apply, only reports how far it got
  hold     diskNsM                        Block mounts of its volumes until killed

Use a physical APFS partition or a detached raw APFS store file. No whole disks,
GPT files or mounted removal targets. Removal uses Apple's filesystem repair.
Experimental, non-atomic, can cause data loss or make a Mac unbootable.
Never operates on a disk by default in remove mode. Does not resize anything.";

struct Plist(Vec<u8>);
fn tool(path: &str) -> Command {
    let mut c = Command::new(path);
    c.env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LC_ALL", "C");
    c
}
fn disk(args: &[&str]) -> Result<Plist> {
    let out = tool("/usr/sbin/diskutil").args(args).output()?;
    ensure!(
        out.status.success(),
        format!(
            "diskutil {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    );
    Ok(Plist(out.stdout))
}
impl Plist {
    fn get(&self, key: &str) -> Result<String> {
        let mut proc = tool("/usr/bin/plutil")
            .args(["-extract", key, "raw", "-o", "-", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        proc.stdin.take().unwrap().write_all(&self.0)?;
        let out = proc.wait_with_output()?;
        ensure!(
            out.status.success(),
            format!("missing or unsupported diskutil field {key}")
        );
        Ok(String::from_utf8(out.stdout)?.trim().into())
    }
}
fn partition(d: &str) -> bool {
    d.strip_prefix("disk")
        .and_then(|s| s.split_once('s'))
        .is_some_and(|(a, b)| {
            [a, b]
                .iter()
                .all(|x| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit()))
        })
}
#[derive(PartialEq)]
struct Target {
    path: PathBuf,
    bytes: u64,
    id: Option<String>,
    container: Option<String>,
    device_id: u64,
    inode: u64,
}
impl Target {
    fn image(path: &str) -> Result<Self> {
        let p = Path::new(path);
        let meta = p.symlink_metadata()?;
        ensure!(
            meta.is_file(),
            "raw image must be a regular file, not a symlink or device"
        );
        Ok(Self {
            path: p.canonicalize()?,
            bytes: meta.len(),
            id: None,
            container: None,
            device_id: meta.dev(),
            inode: meta.ino(),
        })
    }
    fn device(name: &str, offline: bool) -> Result<Self> {
        let d = name
            .strip_prefix("/dev/rdisk")
            .map(|s| format!("disk{s}"))
            .unwrap_or_else(|| name.trim_start_matches("/dev/").to_string());
        ensure!(
            partition(&d),
            "expected an APFS physical partition (diskNsM)"
        );
        let info = disk(&["info", "-plist", &d])?;
        ensure!(
            info.get("DeviceIdentifier")? == d && info.get("Content")? == "Apple_APFS",
            "not a standard APFS physical store"
        );
        let ct = info.get("APFSContainerReference")?;
        let list = disk(&["apfs", "list", "-plist", &ct])?;
        let get = |k: &str| list.get(&format!("Containers.0.{k}"));
        let bytes = get("CapacityCeiling")?.parse::<u64>()?;
        ensure!(
            list.get("Containers")? == "1"
                && get("ContainerReference")? == ct
                && get("PhysicalStores")? == "1"
                && get("PhysicalStores.0.DeviceIdentifier")? == d
                && bytes == info.get("TotalSize")?.parse::<u64>()?,
            "single-store device identity check failed"
        );
        let id = get("APFSContainerUUID")?.to_lowercase();
        let count = get("Volumes")?.parse::<usize>()?;
        ensure!((1..=100).contains(&count), "unexpected volume count");
        let test_image = cfg!(feature = "failpoints") && info.get("BusProtocol")? == "Disk Image";
        if offline {
            ensure!(
                test_image
                    || info.get("Internal")? == "true"
                        && info.get("SolidState")? == "true"
                        && info.get("BusProtocol")? == "Apple Fabric"
                        && info.get("WritableMedia")? == "true"
                        && info.get("DeviceBlockSize")? == "4096",
                "device removal requires internal Apple silicon storage"
            );
            let root = disk(&["info", "-plist", "/"])?;
            ensure!(
                !root.get("DeviceIdentifier")?.starts_with(&format!("{ct}s")),
                "refusing running OS"
            );
        }
        let mut system = false;
        let mut data = false;
        for i in 0..count {
            let val = |k: &str| get(&format!("Volumes.{i}.{k}"));
            let name = val("DeviceIdentifier")?;
            let locked = val("Locked")?;
            let vault = val("FileVault")?;
            println!("{name}  FileVault {vault}  locked {locked}");
            if offline {
                ensure!(
                    partition(&name)
                        && name.starts_with(&format!("{ct}s"))
                        && locked == "false"
                        && val("CryptoMigrationOn")? == "false",
                    "locked or migrating volume"
                );
                let v = disk(&["info", "-plist", &name])?;
                ensure!(
                    v.get("MountPoint")?.is_empty() && v.get("APFSContainerReference")? == ct,
                    "all volumes must be offline"
                );
                let roles = val("Roles")?.parse::<usize>()?;
                ensure!(roles <= 16, "unexpected role count");
                for j in 0..roles {
                    match val(&format!("Roles.{j}"))?.as_str() {
                        "System" => system = true,
                        "Data" => data = true,
                        _ => {}
                    }
                }
            }
        }
        if offline {
            ensure!(
                test_image || (system && data),
                "no macOS System and Data roles"
            );
            let m = tool("/sbin/mount").output()?;
            ensure!(
                m.status.success()
                    && !String::from_utf8(m.stdout)?.lines().any(|l| l
                        .split(" on ")
                        .next()
                        .unwrap_or("")
                        .contains(&format!("/dev/{ct}s"))),
                "mounted volume or snapshot in target container"
            );
        }
        let path = PathBuf::from(format!("/dev/r{d}"));
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.file_type().is_char_device(),
            "expected raw character device"
        );
        Ok(Self {
            path,
            bytes,
            id: Some(id),
            container: Some(ct),
            device_id: meta.rdev(),
            inode: meta.ino(),
        })
    }
    fn open(&self, writable: bool) -> Result<File> {
        let f = OpenOptions::new()
            .read(true)
            .write(writable)
            .custom_flags(0x100 | 4)
            .open(&self.path)?; // Darwin O_NOFOLLOW | O_NONBLOCK
        let m = f.metadata()?;
        let ok = if self.id.is_some() {
            m.file_type().is_char_device() && m.rdev() == self.device_id
        } else {
            m.is_file()
                && m.len() == self.bytes
                && m.dev() == self.device_id
                && (!writable || m.nlink() == 1)
        };
        ensure!(
            ok && m.ino() == self.inode,
            "target changed or multiply linked"
        );
        if writable {
            f.try_lock()?;
        }
        Ok(f)
    }
    fn scan(&self, f: &dyn apfs::Blocks) -> Result<State> {
        apfs::scan(f, self.bytes, self.id.as_deref())
    }
}

fn fsck_log(t: &Target, repair: bool) -> Result<(bool, String)> {
    drop(t.open(false)?);
    let mut cmd = tool("/sbin/fsck_apfs");
    // No -F: it fails on unlocked FileVault volumes. Without it fsck warns if it
    // has to skip an encrypted volume, and check_diagnostics refuses that.
    cmd.arg(if repair { "-y" } else { "-n" });
    let out = cmd.arg(&t.path).stdin(Stdio::null()).output()?;
    let log = format!(
        "{}\n{}",
        String::from_utf8(out.stdout)?,
        String::from_utf8(out.stderr)?
    );
    print!("{log}");
    Ok((out.status.success(), log))
}
fn fsck(t: &Target, repair: bool, expected: &[(u64, u64)]) -> Result<()> {
    let (ok, log) = fsck_log(t, repair)?;
    judge(ok, &log, expected, t.id.is_none())
}
fn judge(ok: bool, log: &str, expected: &[(u64, u64)], image: bool) -> Result<()> {
    ensure!(
        ok && log.contains("Verifying allocated space") && log.contains("appears to be OK"),
        "fsck_apfs did not complete a clean allocation check"
    );
    check_diagnostics(log, expected, image)
}
fn check_diagnostics(log: &str, expected: &[(u64, u64)], image: bool) -> Result<()> {
    let mut found = Vec::new();
    for line in log.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some((_, rest)) =
            lower.split_once("warning: overallocation detected on main device:")
        {
            found.push(warned_range(rest).ok_or("unreadable overallocation warning")?);
            continue;
        }
        if image && lower.ends_with("not a valid disk name/path") {
            continue;
        }
        ensure!(
            ![
                "warning:",
                "error:",
                "skipping",
                "skipped",
                "could not be verified",
                "unable to check",
                "not checked",
                "is locked"
            ]
            .iter()
            .any(|v| lower.contains(v)),
            "unexpected filesystem diagnostic"
        );
    }
    // fsck may split or merge ranges. Compare the blocks covered, not the lines.
    ensure!(
        merged(found)? == merged(expected.to_vec())?,
        "overallocation warnings do not match the expected blocks"
    );
    Ok(())
}
fn warned_range(s: &str) -> Option<(u64, u64)> {
    let (p, n) = s.split_once("(0x")?.1.split_once(')')?.0.split_once('+')?;
    Some((u64::from_str_radix(p, 16).ok()?, n.parse().ok()?))
}
fn merged(mut ranges: Vec<(u64, u64)>) -> Result<Vec<(u64, u64)>> {
    ranges.sort();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (p, n) in ranges {
        let end = p.checked_add(n).ok_or("range overflow")?;
        match out.last_mut() {
            Some((a, k)) if *a + *k > p => return Err("overlapping ranges".into()),
            Some((a, k)) if *a + *k == p => *k = end - *a,
            _ => out.push((p, n)),
        }
    }
    Ok(out)
}

fn store_backup(path: &Path, s: &State) -> Result<()> {
    let mut data = Vec::from(b"APFSJUMP1".as_slice());
    data.extend_from_slice(&(s.saved.len() as u64).to_le_bytes());
    for (p, b) in &s.saved {
        data.extend_from_slice(&p.to_le_bytes());
        data.extend_from_slice(b);
    }
    let hash = sha(&data);
    data.extend_from_slice(hash.as_bytes());
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(&data)?;
    f.sync_all()?;
    drop(f);
    File::open(path.canonicalize()?.parent().ok_or("no backup directory")?)?.sync_all()?;
    let mut check = Vec::new();
    File::open(path)?
        .take(data.len() as u64 + 1)
        .read_to_end(&mut check)?;
    ensure!(check == data, "backup readback failed");
    println!(
        "Saved {} original blocks to {} (SHA-256 {})",
        s.saved.len(),
        path.display(),
        hash
    );
    Ok(())
}
/// Closing a device that was open for writing makes macOS probe it again.
/// Give that, and any remount it causes, time to finish.
fn settle(t: &Target) {
    if t.container.is_some() {
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}
/// Open the target for writing, lock it and flush it, without writing any data.
fn write_access(t: &Target) -> Result<()> {
    let f = t
        .open(true)
        .map_err(|e| format!("cannot open target for writing: {e}"))?;
    flush(&f)?;
    drop(f);
    settle(t);
    confirm_offline(t)?;
    println!("Write access and flush work. No data written.");
    Ok(())
}
fn load_backup(path: &Path) -> Result<BTreeMap<u64, Vec<u8>>> {
    const MAX: u64 = 64 * 1024 * 1024;
    let mut data = Vec::new();
    File::open(path)?.take(MAX + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 <= MAX && data.len() >= 17 + 64 && data.starts_with(b"APFSJUMP1"),
        "not a backup made by this tool"
    );
    let (body, digest) = data.split_at(data.len() - 64);
    ensure!(
        sha(body).as_bytes() == digest,
        "backup is damaged (SHA-256 mismatch)"
    );
    let count = u64::from_le_bytes(body[9..17].try_into().unwrap());
    let (records, rest) = body[17..].as_chunks::<{ 8 + B }>();
    ensure!(
        rest.is_empty() && records.len() as u64 == count,
        "backup record count mismatch"
    );
    let saved: BTreeMap<_, _> = records
        .iter()
        .map(|r| {
            (
                u64::from_le_bytes(r[..8].try_into().unwrap()),
                r[8..].to_vec(),
            )
        })
        .collect();
    ensure!(
        saved.len() as u64 == count && saved.contains_key(&0),
        "backup has duplicate or missing blocks"
    );
    Ok(saved)
}
/// Stops the process at a named point. Compiled in only for interruption tests.
fn failpoint(_name: &str) {
    #[cfg(feature = "failpoints")]
    if std::env::var("JUMPSTART_FAIL").is_ok_and(|v| v == _name) {
        eprintln!("failpoint {_name}");
        std::process::exit(99);
    }
}
fn clear(f: &File, s: &State, p: u64) -> Result<()> {
    let original = &s.saved[&p];
    ensure!(apfs::read(f, p)? == *original, "superblock changed");
    let out = apfs::cleared(original);
    flush(f)?; // prove flushing works before changing anything
    f.write_all_at(&out, p * B as u64)?;
    flush(f)?;
    ensure!(apfs::read(f, p)? == out, "superblock readback mismatch");
    Ok(())
}
fn rewrite(f: &File, s: &State) -> Result<()> {
    s.eligible()?;
    s.recheck(f)?;
    clear(f, s, s.cp)?;
    failpoint("checkpoint-cleared");
    clear(f, s, 0)
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Stage {
    Untouched,
    CheckpointCleared,
    BothCleared,
    PartlyRepaired,
    Repaired,
}
/// Rebuild the state remove() started from, validating the backup against this disk.
fn original(
    f: &File,
    bytes: u64,
    id: Option<&str>,
    saved: &BTreeMap<u64, Vec<u8>>,
) -> Result<State> {
    let s = apfs::scan(&apfs::Overlay { disk: f, saved }, bytes, id)
        .map_err(|e| format!("backup does not fit this disk as it is now: {e}"))?;
    ensure!(
        s.saved == *saved,
        "backup does not match: different disk, or a newer checkpoint was written since"
    );
    s.eligible()?;
    Ok(s)
}
fn stage(f: &File, bytes: u64, s: &State) -> Result<Stage> {
    let mut changed = Vec::new();
    let mut pointers = [None; 2]; // checkpoint, block zero: Some(cleared)
    for (&p, old) in &s.saved {
        let now = apfs::read(f, p)?;
        let slot = [s.cp, 0].iter().position(|x| *x == p);
        match slot {
            Some(i) if now == *old => pointers[i] = Some(false),
            Some(i) if now == apfs::cleared(old) => pointers[i] = Some(true),
            None if now == *old => {}
            _ => changed.push(p),
        }
    }
    if changed.is_empty() {
        match pointers {
            [Some(false), Some(false)] => return Ok(Stage::Untouched),
            [Some(true), Some(false)] => return Ok(Stage::CheckpointCleared),
            [Some(true), Some(true)] => return Ok(Stage::BothCleared),
            _ => {}
        }
    }
    let done = || -> Result<()> {
        let mut now = apfs::scan(f, bytes, Some(&s.id))?;
        ensure!(unreferenced(&now), "Jumpstart is still referenced");
        apfs::released(f, s, &mut now)
    };
    let Err(e) = done() else {
        return Ok(Stage::Repaired);
    };
    // Apple's repair was cut short: only allocation records differ. The same
    // checkpoint is still current, so running the repair again completes it.
    let ranges = &s.driver.as_ref().ok_or("absent driver")?.ranges;
    let driver = |p: u64| ranges.iter().any(|&(a, n)| (a..a + n).contains(&p));
    if pointers == [Some(true); 2] && !changed.iter().any(|&p| driver(p)) {
        return Ok(Stage::PartlyRepaired);
    }
    Err(format!("not a state this tool leaves behind; changed blocks {changed:?}, pointers cleared {pointers:?}: {e}").into())
}
fn unreferenced(s: &State) -> bool {
    s.driver.is_none() && s.block()[1272..1280] == [0; 8]
}
fn offline_image(t: &Target) -> Result<()> {
    let out = tool("/usr/bin/hdiutil").args(["info", "-plist"]).output()?;
    ensure!(out.status.success(), "cannot check attached disk images");
    let p = Plist(out.stdout);
    for i in 0..p.get("images")?.parse::<usize>()? {
        let path = p.get(&format!("images.{i}.image-path"))?;
        // RAM disks have no backing file to compare with our store.
        if path.starts_with("ram:") {
            continue;
        }
        {
            let m =
                std::fs::metadata(&path).map_err(|_| "cannot resolve an attached image path")?;
            ensure!(
                m.dev() != t.device_id || m.ino() != t.inode,
                "image is attached"
            );
        }
    }
    Ok(())
}
fn confirm_offline(t: &Target) -> Result<()> {
    if t.id.is_some() {
        ensure!(
            Target::device(t.path.to_str().ok_or("bad path")?, true)? == *t,
            "device identity changed"
        );
    } else {
        ensure!(
            Target::image(t.path.to_str().ok_or("invalid image path")?)? == *t,
            "image identity changed"
        );
        offline_image(t)?;
    }
    Ok(())
}
fn remove(t: &Target, s: &State, backup: &Path) -> Result<()> {
    confirm_offline(t)?;
    store_backup(backup, s)?;
    failpoint("backup-saved");
    confirm_offline(t)?;
    let f = t.open(true)?;
    ensure!(t.scan(&f)? == *s, "APFS state changed after backup");
    println!("Beginning non-atomic removal. Do not interrupt.");
    rewrite(&f, s)?;
    drop(f);
    failpoint("both-cleared");
    finish(t, s)
}
/// Both pointers are clear. Free the blocks with Apple's repair, then verify.
fn finish(t: &Target, s: &State) -> Result<()> {
    let ranges = &s.driver.as_ref().ok_or("absent driver")?.ranges;
    settle(t);
    confirm_offline(t)?;
    fsck(t, false, ranges)?;
    confirm_offline(t)?;
    let f = t.open(false)?;
    let detached = t.scan(&f)?;
    ensure!(
        detached.driver.is_none() && detached.xid == s.xid && detached.id == s.id,
        "unexpected change after removal"
    );
    for (&p, old) in &s.saved {
        let raw = apfs::read(&f, p)?;
        if p == 0 || p == s.cp {
            ensure!(
                raw == apfs::cleared(old),
                "superblock changed before repair"
            );
        } else {
            ensure!(raw == *old, "allocation metadata changed before repair");
        }
    }
    drop(f);
    fsck(t, true, ranges)?;
    failpoint("repaired");
    verify_removed(t, s)
}
fn verify_removed(t: &Target, s: &State) -> Result<()> {
    settle(t);
    fsck(t, false, &[])?;
    let final_file = t.open(false)?;
    let mut after = t.scan(&final_file)?;
    ensure!(
        after.id == s.id && unreferenced(&after),
        "Jumpstart still referenced or store changed"
    );
    apfs::released(&final_file, s, &mut after)?;
    println!(
        "Reclaimed exactly {} blocks.",
        after.free_blocks - s.free_blocks
    );
    println!("Removed Jumpstart and verified the filesystem. No resize performed.");
    Ok(())
}
/// macOS wrote a newer checkpoint after an interrupted removal, for example when
/// Recovery restarted. The backup no longer describes the disk, so rely on Apple's
/// check instead: repair only if it reports exactly the driver's blocks.
fn reclaim(t: &Target, now: &State, ranges: &[(u64, u64)], apply: Option<&str>) -> Result<()> {
    println!("Container {}   newer checkpoint {}", now.id, now.xid);
    ensure!(
        unreferenced(now),
        "a newer checkpoint still refers to the driver. Start again with remove"
    );
    if let Some(id) = apply {
        ensure!(id.eq_ignore_ascii_case(&now.id), "UUID does not match");
    }
    let (ok, log) = fsck_log(t, false)?;
    let image = t.id.is_none();
    if judge(ok, &log, &[], image).is_ok() {
        println!("Blocks already freed and the filesystem is clean. Nothing left to do.");
        return Ok(());
    }
    judge(ok, &log, ranges, image)?;
    println!("Both pointers cleared, blocks not freed. Left: repair, verify.");
    if apply.is_none() {
        println!("No changes made. Add --apply {} to continue.", now.id);
        return Ok(());
    }
    confirm_offline(t)?;
    ensure!(
        t.scan(&t.open(false)?)? == *now,
        "disk changed during inspection"
    );
    fsck(t, true, ranges)?;
    settle(t);
    confirm_offline(t)?;
    fsck(t, false, &[])?;
    let after = t.scan(&t.open(false)?)?;
    ensure!(
        after.id == now.id && unreferenced(&after),
        "Jumpstart still referenced or store changed"
    );
    let freed = after.free_blocks.checked_sub(now.free_blocks);
    ensure!(
        freed == Some(ranges.iter().map(|r| r.1).sum()),
        "free space did not grow by exactly the driver's blocks"
    );
    println!("Reclaimed exactly {} blocks.", freed.unwrap_or(0));
    println!("Removed Jumpstart and verified the filesystem. No resize performed.");
    Ok(())
}
fn resume(t: &Target, backup: &Path, apply: Option<&str>) -> Result<()> {
    let saved = load_backup(backup)?;
    confirm_offline(t)?;
    let f = t.open(false)?;
    let (id, xid, ranges) = apfs::recorded(&saved)?;
    // A repair that was cut short may not scan. original() and stage() handle that.
    if let Ok(now) = t.scan(&f)
        && now.id == id
        && now.xid > xid
    {
        drop(f);
        return reclaim(t, &now, &ranges, apply);
    }
    let s = original(&f, t.bytes, t.id.as_deref(), &saved)?;
    let at = stage(&f, t.bytes, &s)?;
    drop(f);
    println!("Container {}   checkpoint {}", s.id, s.xid);
    println!(
        "{}",
        match at {
            Stage::Untouched => "Nothing was cleared. Start again with remove.",
            Stage::CheckpointCleared =>
                "Checkpoint cleared, block zero not. Left: clear block zero, repair, verify.",
            Stage::BothCleared => "Both pointers cleared, blocks not freed. Left: repair, verify.",
            Stage::PartlyRepaired => "Repair was cut short. Left: repair again, verify.",
            Stage::Repaired => "Blocks already freed. Left: verify.",
        }
    );
    if at == Stage::Untouched {
        // Never let a caller mistake this for a finished removal.
        ensure!(
            apply.is_none(),
            "nothing to resume; the driver is still there"
        );
        return Ok(());
    }
    let Some(id) = apply else {
        println!("No changes made. Add --apply {} to continue.", s.id);
        return Ok(());
    };
    ensure!(id.eq_ignore_ascii_case(&s.id), "UUID does not match");
    if at == Stage::Repaired {
        return verify_removed(t, &s);
    }
    confirm_offline(t)?;
    let f = t.open(true)?;
    ensure!(
        stage(&f, t.bytes, &s)? == at,
        "disk changed during inspection"
    );
    if at == Stage::CheckpointCleared {
        clear(&f, &s, 0)?;
    }
    drop(f);
    if at == Stage::PartlyRepaired {
        // Its complaints are expected here. The strict checks follow.
        fsck_log(t, true)?;
        return verify_removed(t, &s);
    }
    finish(t, &s)
}
fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut it = args.iter().map(String::as_str);
    let Some(action) = it.next() else {
        println!("{HELP}");
        return Ok(());
    };
    if matches!(action, "-h" | "--help") {
        println!("{HELP}");
        return Ok(());
    }
    ensure!(
        matches!(action, "inspect" | "verify" | "remove" | "resume" | "hold"),
        HELP
    );
    let target = match it.next() {
        Some("--image") => Target::image(it.next().ok_or(HELP)?)?,
        Some(name) => Target::device(name, false)?,
        None if matches!(action, "inspect" | "verify") => {
            let info = disk(&["info", "-plist", "/"])?;
            ensure!(
                info.get("APFSPhysicalStores")? == "1",
                "root isn't single-store APFS"
            );
            Target::device(&info.get("APFSPhysicalStores.0.APFSPhysicalStore")?, false)?
        }
        None => return Err(HELP.into()),
    };
    let options = it.collect::<Vec<_>>();
    if action == "hold" {
        ensure!(options.is_empty(), HELP);
        guard::hold(target.container.as_deref().ok_or("hold needs a device")?)?;
        println!("Blocking mounts until stopped.");
        loop {
            std::thread::park();
        }
    }
    if let ("remove" | "resume", Some(ct)) = (action, &target.container) {
        guard::hold(ct)?;
    }
    if action == "resume" {
        return match options.as_slice() {
            ["--backup", b] => resume(&target, Path::new(b), None),
            ["--backup", b, "--apply", id] => resume(&target, Path::new(b), Some(id)),
            _ => Err(HELP.into()),
        };
    }
    let save = match options.as_slice() {
        ["--backup", b] if action == "remove" => Some(Path::new(*b)),
        _ => None,
    };
    let write = match options.as_slice() {
        [] => None,
        _ if save.is_some() => None,
        ["--apply", uuid, "--sha256", digest, "--backup", backup] if action == "remove" => {
            Some((*uuid, *digest, Path::new(backup)))
        }
        _ => return Err(HELP.into()),
    };
    println!("Reading {}", target.path.display());
    let file = target.open(false).map_err(|e| {
        if target.id.is_some()
            && e.downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::PermissionDenied)
        {
            format!("{e}. Raw reads require root and a terminal with Full Disk Access.")
        } else {
            e.to_string()
        }
    })?;
    let s = target.scan(&file)?;
    s.show();
    drop(file);
    if action == "inspect" {
        return Ok(());
    }
    if action == "verify" {
        if target.id.is_some() {
            let out = tool("/usr/sbin/diskutil")
                .arg("verifyVolume")
                .arg(&target.path)
                .output()?;
            let log = format!(
                "{}{}",
                String::from_utf8(out.stdout)?,
                String::from_utf8(out.stderr)?
            );
            print!("{log}");
            ensure!(
                out.status.success()
                    && !log.to_lowercase().contains("warning:")
                    && log.contains("Verifying allocated space"),
                "verifyVolume incomplete or reported problems"
            );
        } else {
            fsck(&target, false, &[])?
        }
        return Ok(());
    }
    ensure!(
        cfg!(all(target_os = "macos", target_arch = "aarch64")),
        "remove requires a native Apple silicon build"
    );
    let d = s.eligible()?;
    if let Some((id, digest, _)) = write {
        ensure!(
            id.eq_ignore_ascii_case(&s.id) && digest.eq_ignore_ascii_case(&d.hash),
            "UUID or SHA-256 does not match"
        );
    }
    confirm_offline(&target)?;
    fsck(&target, false, &[])?;
    write_access(&target)?;
    let Some((_, _, backup)) = write else {
        if let Some(path) = save {
            ensure!(
                target.scan(&target.open(false)?)? == s,
                "APFS state changed during the dry run"
            );
            store_backup(path, &s)?;
        }
        println!(
            "Dry run passed. No changes made to the target. Review the UUID, SHA-256 and backup location."
        );
        return Ok(());
    };
    remove(&target,&s,backup).inspect_err(|_|{
        eprintln!("Apply did not complete. If writes began, keep the target offline, do not boot from it, and run resume with the backup. Do not restore old blocks.");
    })?;
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("Stopped: {e}");
        std::process::exit(1)
    }
}

#[cfg(test)]
mod tests;
