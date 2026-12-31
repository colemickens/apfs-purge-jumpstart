// Closing a disk that was open for writing makes macOS probe it again and mount
// its volumes. Veto every new mount while this process lives.
use crate::engine::Result;
use std::{
    ffi::{c_char, c_void},
    ptr::null,
};
type Ref = *const c_void;
type Approval = extern "C" fn(Ref, *mut c_void) -> Ref;
#[link(name = "DiskArbitration", kind = "framework")]
unsafe extern "C" {
    fn DASessionCreate(allocator: Ref) -> Ref;
    fn DASessionSetDispatchQueue(session: Ref, queue: Ref);
    fn DARegisterDiskMountApprovalCallback(s: Ref, matching: Ref, f: Approval, ctx: *mut c_void);
    fn DADissenterCreate(allocator: Ref, status: i32, message: Ref) -> Ref;
}
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: Ref) -> Ref;
}
const NOT_PERMITTED: i32 = 0xF8DA_0008_u32 as i32; // kDAReturnNotPermitted

extern "C" fn refuse(_: Ref, _: *mut c_void) -> Ref {
    // SAFETY: Disk Arbitration releases the dissenter.
    unsafe { DADissenterCreate(null(), NOT_PERMITTED, null()) }
}
pub fn hold() -> Result<()> {
    // SAFETY: plain creation and registration calls. The session and queue are
    // deliberately kept for the life of the process.
    unsafe {
        let session = DASessionCreate(null());
        let queue = dispatch_queue_create(c"aurora-move.mounts".as_ptr(), null());
        if session.is_null() || queue.is_null() {
            return Err("cannot reach Disk Arbitration to block mounts".into());
        }
        DARegisterDiskMountApprovalCallback(session, null(), refuse, std::ptr::null_mut());
        DASessionSetDispatchQueue(session, queue);
    }
    Ok(())
}
