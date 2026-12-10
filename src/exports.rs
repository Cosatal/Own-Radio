//! One trampoline per export of Windows' own xinput1_4.dll, each a jump through `SLOTS`, which
//! `bind_real` fills from the real DLL in System32.

pub const COUNT: usize = 14;

/// (name, ordinal) of each export, in slot order; an empty name is an export by ordinal only.
pub static EXPORTS: [(&str, u16); COUNT] = [
    ("XInputGetState", 2),
    ("XInputSetState", 3),
    ("XInputGetCapabilities", 4),
    ("XInputEnable", 5),
    ("XInputGetBatteryInformation", 7),
    ("XInputGetKeystroke", 8),
    ("XInputGetAudioDeviceIds", 10),
    ("", 100),
    ("", 101),
    ("", 102),
    ("", 103),
    ("", 104),
    ("", 108),
    ("", 109),
];

#[no_mangle]
pub static mut SLOTS: [usize; COUNT] = [0; COUNT];

core::arch::global_asm!(
    ".macro own_radio_forward index",
    ".globl own_radio_export_\\index",
    "own_radio_export_\\index:",
    "mov rax, qword ptr [rip + {slots} + 8 * \\index]",
    "test rax, rax",
    "jz 1f",
    "jmp rax",
    "1: mov eax, {disconnected}",
    "ret",
    ".endm",
    "own_radio_forward 0",
    "own_radio_forward 1",
    "own_radio_forward 2",
    "own_radio_forward 3",
    "own_radio_forward 4",
    "own_radio_forward 5",
    "own_radio_forward 6",
    "own_radio_forward 7",
    "own_radio_forward 8",
    "own_radio_forward 9",
    "own_radio_forward 10",
    "own_radio_forward 11",
    "own_radio_forward 12",
    "own_radio_forward 13",
    slots = sym SLOTS,
    disconnected = const windows_sys::Win32::Foundation::ERROR_DEVICE_NOT_CONNECTED,
);

#[cfg(test)]
mod tests {
    #[test]
    fn missing_exports_return_without_jumping_to_null() {
        extern "system" {
            fn own_radio_export_0(user: u32, state: *mut std::ffi::c_void) -> u32;
            fn own_radio_export_3(enable: i32);
            fn own_radio_export_13() -> u32;
        }
        let disconnected = windows_sys::Win32::Foundation::ERROR_DEVICE_NOT_CONNECTED;
        // The test executable never binds System32 XInput.
        unsafe {
            assert_eq!(own_radio_export_0(0, std::ptr::null_mut()), disconnected);
            own_radio_export_3(0);
            assert_eq!(own_radio_export_13(), disconnected);
        }
    }
}
