//! Reads of the game's memory that fail instead of faulting (as in the Vicky mod's playermodel.rs).

use std::ffi::c_void;

use windows_sys::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub fn bytes(address: usize, out: &mut [u8]) -> bool {
    if address < 0x1_0000 {
        return false;
    }
    let mut read = 0;
    // SAFETY: our own process and a buffer of ours of that size; an unreadable address makes
    // the call fail.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), address as *const c_void, out.as_mut_ptr().cast(), out.len(), &mut read)
    };
    ok != 0 && read == out.len()
}

/// Writes into the game's memory; an unwritable address makes the call fail instead of faulting.
pub fn write(address: usize, data: &[u8]) -> bool {
    if address < 0x1_0000 {
        return false;
    }
    let mut done = 0;
    // SAFETY: our own process; a bad address makes the call fail.
    let ok = unsafe { WriteProcessMemory(GetCurrentProcess(), address as *const c_void, data.as_ptr().cast(), data.len(), &mut done) };
    ok != 0 && done == data.len()
}

pub fn u8(address: usize) -> Option<u8> {
    let mut b = [0; 1];
    bytes(address, &mut b).then(|| b[0])
}

pub fn u32(address: usize) -> Option<u32> {
    let mut b = [0; 4];
    bytes(address, &mut b).then(|| u32::from_le_bytes(b))
}

pub fn u64(address: usize) -> Option<u64> {
    let mut b = [0; 8];
    bytes(address, &mut b).then(|| u64::from_le_bytes(b))
}
