// Closing a device that was open for writing makes macOS probe it again and
// remount its volumes. Veto mounts in one container while this process lives.
use crate::Result;
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::null,
    sync::OnceLock,
};
type Ref = *const c_void;
type Approval = extern "C" fn(Ref, *mut c_void) -> Ref;
#[link(name = "DiskArbitration", kind = "framework")]
unsafe extern "C" {
    fn DASessionCreate(allocator: Ref) -> Ref;
    fn DASessionSetDispatchQueue(session: Ref, queue: Ref);
    fn DARegisterDiskMountApprovalCallback(s: Ref, matching: Ref, f: Approval, ctx: *mut c_void);
    fn DADiskGetBSDName(disk: Ref) -> *const c_char;
    fn DADissenterCreate(allocator: Ref, status: i32, message: Ref) -> Ref;
}
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: Ref) -> Ref;
}
const NOT_PERMITTED: i32 = 0xF8DA_0008_u32 as i32; // kDAReturnNotPermitted
static VOLUMES: OnceLock<String> = OnceLock::new();

pub fn covers(prefix: &str, name: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
}
extern "C" fn decide(disk: Ref, _: *mut c_void) -> Ref {
    // SAFETY: Disk Arbitration passes a valid disk. It releases the dissenter.
    unsafe {
        let name = DADiskGetBSDName(disk);
        if name.is_null() {
            return null();
        }
        let name = CStr::from_ptr(name).to_string_lossy();
        if VOLUMES.get().is_some_and(|p| covers(p, &name)) {
            return DADissenterCreate(null(), NOT_PERMITTED, null());
        }
    }
    null()
}
/// Block mounts of every volume in `container` (diskN) until the process exits.
pub fn hold(container: &str) -> Result<()> {
    if VOLUMES.set(format!("{container}s")).is_err() {
        return Err("mounts are already being blocked".into());
    }
    // SAFETY: plain creation and registration calls. The session and queue are
    // deliberately kept for the life of the process.
    unsafe {
        let session = DASessionCreate(null());
        let queue = dispatch_queue_create(c"apfs-purge-jumpstart.mounts".as_ptr(), null());
        if session.is_null() || queue.is_null() {
            return Err("cannot reach Disk Arbitration to block mounts".into());
        }
        DARegisterDiskMountApprovalCallback(session, null(), decide, std::ptr::null_mut());
        DASessionSetDispatchQueue(session, queue);
    }
    Ok(())
}
