//! Own Radio adds stations for local music to the GTA VI radio wheel.

#![allow(non_snake_case, static_mut_refs, clippy::missing_safety_doc)]

mod exports;
mod hook;
mod logo;
mod logo_png;
mod media;
mod mem;

use media::{Command, Player};
use std::ffi::c_void;
use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HMODULE, SYSTEMTIME, TRUE};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::LibraryLoader::{DisableThreadLibraryCalls, GetModuleFileNameW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_GUARD, PAGE_NOACCESS};
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetSystemDirectoryW, GetTickCount64};
use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows_sys::Win32::System::Threading::{CreateMutexW, CreateThread, GetCurrentProcess, GetCurrentProcessId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The game this is for: game_scarlett_master.exe of the Xbox version 1.0.2.1, by its PE header.
const GAME_MACHINE: u16 = 0x8664;
const GAME_TIMESTAMP: u32 = 0x6AF7_83D4;
const GAME_SIZE_OF_IMAGE: u32 = 0x0B06_D000;

/// The entry of the game's script interpreter: run for each script thread, each frame, on the
/// thread the game runs scripts on (VISE's profiles/1.0.2.1.json `script_tick`).
const SCRIPT_TICK: usize = 0x03DE_2550;
const SCRIPT_TICK_PROLOGUE: [u8; 19] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0xD8, 0x04, 0x00, 0x00];

/// The natives called: (hash, the handler's RVA), from VISE's profiles/natives.1.0.2.1.json.
/// Each handler holds its own hash in its first bytes, which is checked before it is used.
const PLAYER_PED_ID: (u64, usize) = (0x6471_F11F_F69D_8A77, 0x0450_4480); // () -> handle (2 cells)
const IS_PED_IN_ANY_VEHICLE: (u64, usize) = (0xE2DA_35F4_6685_4298, 0x04BF_5E90); // (handle, bool, bool, bool) -> bool
const GET_VEHICLE_PED_IS_IN: (u64, usize) = (0xE5D1_5782_9F6B_52FE, 0x04BF_5050); // (handle, bool) -> handle
const GET_PLAYER_RADIO_STATION_HASH: (u64, usize) = (0x0329_D4DB_2FC4_C2D5, 0x04BF_48C0); // () -> u32 (0: off)
const SET_ENTITY_RADIO_VOLUME: (u64, usize) = (0x3ABE_57D5_95F9_AD3F, 0x04BF_8A10); // (handle, f32, bool) -> bool
const GET_ENTITY_RADIO_IS_ON: (u64, usize) = (0x2D6C_7D8A_7350_6B74, 0x04BF_3FF0); // (handle, bool) -> bool
const FIND_ENTITY_RADIO_SONG_TEXT: (u64, usize) = (0x2698_153D_BC2B_0B9A, 0x04BF_3A10); // (handle) -> i32 key
const FIND_ENTITY_RADIO_ARTIST_TEXT: (u64, usize) = (0x4561_E0BA_4D1C_E9CA, 0x04BF_39B0); // (handle) -> i32 key
const NATIVES: [(u64, usize); 8] = [
    GET_ENTITY_RADIO_IS_ON,
    PLAYER_PED_ID,
    IS_PED_IN_ANY_VEHICLE,
    GET_VEHICLE_PED_IS_IN,
    GET_PLAYER_RADIO_STATION_HASH,
    SET_ENTITY_RADIO_VOLUME,
    FIND_ENTITY_RADIO_SONG_TEXT,
    FIND_ENTITY_RADIO_ARTIST_TEXT,
];

static SELF_PATH: OnceLock<PathBuf> = OnceLock::new();
static mut AS_PROXY: bool = false;
static BASE: AtomicUsize = AtomicUsize::new(0);
static STATE: Mutex<Option<State>> = Mutex::new(None);
static IN_HOOK: AtomicBool = AtomicBool::new(false);
static LAST_CHECK: AtomicU64 = AtomicU64::new(0);

/// Keep a Rust panic from crossing a native callback boundary.
pub(crate) fn guard_callback<T>(label: &str, body: impl FnOnce() -> T) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(value) => Some(value),
        Err(payload) => {
            // Do not run a user-supplied panic payload destructor at the FFI boundary.
            std::mem::forget(payload);
            let _ = catch_unwind(AssertUnwindSafe(|| log(&format!("{label}: internal error; callback skipped"))));
            None
        }
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllMain(module: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    guard_callback("loader", || attach(module, reason)).unwrap_or(TRUE)
}

unsafe fn attach(module: HMODULE, reason: u32) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        DisableThreadLibraryCalls(module);
        let path = module_path(module);
        let as_proxy = path.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("xinput1_4.dll"));
        let _ = SELF_PATH.set(path);
        AS_PROXY = as_proxy;
        if as_proxy {
            // The host may call XInput before any thread of ours runs: the real functions first.
            bind_real();
        }
        let name: Vec<u16> = format!("Local\\OwnRadio-{}", GetCurrentProcessId()).encode_utf16().chain([0]).collect();
        let mutex = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if !mutex.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
            log("another copy of Own Radio is already running in this game: this one stays off");
            return TRUE;
        }
        // The thread starts once the loader lock is released.
        CreateThread(std::ptr::null(), 0, Some(worker), std::ptr::null(), 0, std::ptr::null_mut());
    }
    TRUE
}

/// Fills `exports::SLOTS` from Windows' own xinput1_4.dll, by full path (so not this DLL again).
unsafe fn bind_real() {
    let mut dir = [0u16; 260];
    let n = GetSystemDirectoryW(dir.as_mut_ptr(), dir.len() as u32) as usize;
    if n == 0 || n >= dir.len() {
        return;
    }
    let mut path: Vec<u16> = dir[..n].to_vec();
    path.extend("\\xinput1_4.dll".encode_utf16());
    path.push(0);
    let real = LoadLibraryW(path.as_ptr());
    if real.is_null() {
        return;
    }
    for (i, (name, ordinal)) in exports::EXPORTS.iter().enumerate() {
        let proc = if name.is_empty() {
            GetProcAddress(real, *ordinal as usize as *const u8)
        } else {
            let z: Vec<u8> = name.bytes().chain([0]).collect();
            GetProcAddress(real, z.as_ptr())
        };
        exports::SLOTS[i] = proc.map_or(0, |f| f as usize);
    }
}

fn module_path(module: HMODULE) -> PathBuf {
    let mut buf = [0u16; 1024];
    // SAFETY: a buffer of ours.
    let n = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    PathBuf::from(String::from_utf16_lossy(&buf[..n.min(buf.len())]))
}

static LOG_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn log(line: &str) {
    let Some(path) = SELF_PATH.get() else { return };
    let _held = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut t: SYSTEMTIME = unsafe { std::mem::zeroed() };
    // SAFETY: a struct of ours.
    unsafe { GetLocalTime(&mut t) };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path.with_file_name("own_radio.log")) {
        let _ = writeln!(f, "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}  {line}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds);
    }
}

// ---------------------------------------------------------------------------------------------
// Settings

struct Settings {
    stations: Vec<StationSettings>,
    keys: [(i32, Command); 2],
}

struct StationSettings {
    library: media::Library,
    name: String,
    logo_file: PathBuf,
}

impl Default for StationSettings {
    fn default() -> Self {
        Self {
            library: media::Library { folder: music_folder(), shuffle: true, volume: 0.7 },
            name: "CLAUDE RADIO FM".into(),
            logo_file: "logo.png".into(),
        }
    }
}

const DEFAULT_INI: &str = include_str!("../release/own_radio.ini");
/// The user's Music folder (%USERPROFILE%\Music).
fn music_folder() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join("Music")
}

fn key_code(name: &str) -> Option<i32> {
    let lower = name.trim().to_ascii_lowercase();
    let named = match lower.as_str() {
        "pageup" => Some(0x21),
        "pagedown" => Some(0x22),
        "end" => Some(0x23),
        "home" => Some(0x24),
        "insert" => Some(0x2D),
        "delete" => Some(0x2E),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<i32>().ok()).filter(|n| (1..=12).contains(n)) {
        return Some(0x6F + n);
    }
    match lower.strip_prefix("0x") {
        Some(hex) => i32::from_str_radix(hex, 16).ok(),
        None => lower.parse().ok(),
    }
}

fn load_settings() -> Settings {
    let Some(path) = SELF_PATH.get().map(|p| p.with_file_name("own_radio.ini")) else {
        return parse_settings(DEFAULT_INI);
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_settings(&text),
        Err(error) => {
            if error.kind() == std::io::ErrorKind::NotFound {
                let _ = std::fs::write(&path, DEFAULT_INI);
            } else {
                log(&format!("settings: could not read own_radio.ini ({error}); using defaults"));
            }
            parse_settings(DEFAULT_INI)
        }
    }
}

fn parse_settings(text: &str) -> Settings {
    enum Section {
        Flat,
        General,
        Station(u32),
        Other,
    }

    let mut keys = [(0x21, Command::Next), (0x22, Command::Previous)];
    let mut flat = StationSettings::default();
    let mut stations = std::collections::BTreeMap::new();
    let mut section = Section::Flat;
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.split(';').next().unwrap_or("").trim();
        if line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
            let header = header.trim().to_ascii_lowercase();
            section = match header.as_str() {
                "general" => Section::General,
                _ => match header.strip_prefix("station.").and_then(|n| n.parse::<u32>().ok()) {
                    Some(n) if n != 0 => {
                        stations.entry(n).or_insert_with(|| StationSettings {
                            name: if n == 1 { "CLAUDE RADIO FM".into() } else { format!("Own Radio {n}") },
                            ..StationSettings::default()
                        });
                        Section::Station(n)
                    }
                    _ => Section::Other,
                },
            };
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim(), value.trim());
        if matches!(section, Section::Flat | Section::General) {
            let slot = match key {
                "key_next" => Some(0),
                "key_previous" => Some(1),
                _ => None,
            };
            if let Some(slot) = slot {
                match key_code(value) {
                    Some(code) => keys[slot].0 = code,
                    None => log(&format!("settings: {key} = {value} is not a key")),
                }
                continue;
            }
        }
        let station = match section {
            Section::Flat => &mut flat,
            Section::Station(n) => stations.get_mut(&n).unwrap(),
            _ => continue,
        };
        match key {
            "folder" if !value.is_empty() => station.library.folder = PathBuf::from(value.trim_matches('"')),
            "shuffle" => station.library.shuffle = matches!(value.to_ascii_lowercase().as_str(), "on" | "yes" | "true" | "1"),
            "station_name" | "name" => {
                if let Some(name) = station_label(value) {
                    station.name = name;
                }
            }
            "logo_file" if !value.trim_matches('"').trim().is_empty() => {
                station.logo_file = PathBuf::from(value.trim_matches('"'));
            }
            "volume" => match value.parse::<f64>() {
                Ok(v) if v.is_finite() => station.library.volume = v.clamp(0.0, 100.0) / 100.0,
                _ => log(&format!("settings: volume = {value} is not a number (0 to 100)")),
            },
            _ => {}
        }
    }
    let stations = if stations.is_empty() { vec![flat] } else { stations.into_values().collect() };
    Settings { stations, keys }
}

// ---------------------------------------------------------------------------------------------
// The game

/// The handler's argument block, as the game's natives take it (VISE's Gta6NativeCallCtx).
#[repr(C)]
struct NativeCall {
    args: *mut u64,
    result: *mut u64,
    arg_count: i32,
    reserved: i32,
}

#[repr(C, align(32))]
struct Cells([u64; 16]);

/// Calls a native's handler with these argument cells; its first result cells. On the thread
/// the game runs scripts on only.
fn native((_, rva): (u64, usize), args: &[u64]) -> [u64; 4] {
    let base = BASE.load(Relaxed);
    let mut a = Cells([0; 16]);
    let mut r = Cells([0; 16]);
    a.0[..args.len()].copy_from_slice(args);
    let mut call = NativeCall { args: a.0.as_mut_ptr(), result: r.0.as_mut_ptr(), arg_count: args.len() as i32, reserved: 0 };
    // SAFETY: the game's handler (checked to hold its hash at install), with the block it takes,
    // on the script thread; result room of 128 bytes, as VISE gives it.
    unsafe {
        let handler: extern "C" fn(*mut NativeCall) = std::mem::transmute(base + rva);
        handler(&mut call);
    }
    [r.0[0], r.0[1], r.0[2], r.0[3]]
}

/// Whether the handler at `rva` holds `hash` in its first 0x100 bytes (its stub compares it).
fn handler_holds(base: usize, (hash, rva): (u64, usize)) -> bool {
    let mut code = [0u8; 0x100];
    mem::bytes(base + rva, &mut code) && code.windows(8).any(|w| w == hash.to_le_bytes())
}

/// Check the script hook, direct calls and native handlers before enabling the station.
fn code_ready(base: usize) -> bool {
    let code_matches = |rva, expected: &[u8]| {
        let mut found = [0u8; SCRIPT_TICK_PROLOGUE.len()];
        let bytes = &mut found[..expected.len()];
        mem::bytes(base + rva, bytes) && bytes == expected
    };
    code_matches(SCRIPT_TICK, &SCRIPT_TICK_PROLOGUE)
        && code_matches(TEXT_CORE, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55])
        && code_matches(STATION_ALLOC, &[0xBA, 0x10, 0, 0, 0, 0xE9, 0x36, 0x50, 0xE0, 0xFF])
        && code_matches(STATION_CTOR, &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x38])
        && code_matches(STATION_POST_INIT, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53])
        && [(NAME_CALL_SITE, TEXT_CORE), SONG_CALL, ARTIST_CALL].into_iter().all(|(site, target)| {
            let mut call = [0; 5];
            mem::bytes(base + site, &mut call) && hook::is_call_to(&call, base + site, base + target)
        })
        && NATIVES.iter().all(|&native| handler_holds(base, native))
}

struct ActiveStation {
    hash: u32,
    library: Option<media::Library>,
    player: Option<Player>,
    added: bool,
}

struct State {
    keys: [(i32, Command); 2],
    stations: Vec<ActiveStation>,
    tuned: Option<usize>,
    initialized: bool,
    /// The car whose radio we muted, to give its sound back.
    muted: Option<(u64, u64)>,
    keys_down: [bool; 2],
}

/// The player's car (its handle, 2 cells), if in one.
fn car() -> Option<(u64, u64)> {
    let ped = native(PLAYER_PED_ID, &[]);
    if (ped[0] == 0 && ped[1] == 0) || native(IS_PED_IN_ANY_VEHICLE, &[ped[0], ped[1], 0, 0, 0])[0] as u32 == 0 {
        return None;
    }
    let car = native(GET_VEHICLE_PED_IS_IN, &[ped[0], ped[1], 0]);
    (car[0] != 0 || car[1] != 0).then_some((car[0], car[1]))
}

fn set_radio_volume(car: (u64, u64), volume: f32) -> bool {
    native(SET_ENTITY_RADIO_VOLUME, &[car.0, car.1, volume.to_bits() as u64, 0])[0] & 0xFF != 0
}

static PATCH_LAST_TRY: AtomicU64 = AtomicU64::new(0);
fn game_in_front() -> bool {
    let mut pid = 0u32;
    // SAFETY: plain Win32 queries; `pid` is ours.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
    pid == std::process::id()
}

/// The script interpreter's entry: each script thread, each frame. Ten times a second at most,
/// the car is looked at and the keys read.
unsafe extern "C" fn script_entered(_regs: *mut hook::Regs) {
    let _ = guard_callback("script", || update_radio());
}

fn update_radio() {
    let now = unsafe { GetTickCount64() };
    if now.saturating_sub(LAST_CHECK.load(Relaxed)) < 100 || IN_HOOK.swap(true, Relaxed) {
        return;
    }
    struct ResetHook;
    impl Drop for ResetHook {
        fn drop(&mut self) {
            IN_HOOK.store(false, Relaxed);
        }
    }
    let _reset = ResetHook;
    LAST_CHECK.store(now, Relaxed);
    if let Ok(mut guard) = STATE.try_lock() {
        if let Some(s) = guard.as_mut() {
            tick(s, now);
        }
    }
}

/// `.data` pointer to audRadioAudioEntity: stations inline at +0x40, count +0x840.
const RADIO_ENTITY: usize = 0x0AB5_CDF8;
const STATION_HASH: u32 = 0x3473_2615;
const STATION_PLACE: u32 = 24000;
// The wheel enumerates the visible prefix of the 256-entry inline station table.
const STATION_CAPACITY: usize = (0x840 - 0x40) / 8;
const INFO_LIMIT: usize = 256;
/// The station whose name hash is `hash` in entity `e`: its index, object and settings.
fn find_station(e: usize, hash: u32) -> Option<(usize, usize, usize)> {
    let n = mem::u32(e + 0x840)?.min(STATION_CAPACITY as u32) as usize;
    (0..n).find_map(|i| {
        let st = mem::u64(e + 0x40 + i * 8)? as usize;
        let s = mem::u64(st + 0x360)? as usize;
        (s != 0 && mem::u32(s + 0x08)? == hash).then_some((i, st, s))
    })
}

const STATION_ALLOC: usize = 0x04F9_7130; // (size) -> rage block, 16-aligned (jmp 0x04D9C170)
const STATION_CTOR: usize = 0x0198_4410; // (st, settings): [st+0x360] = settings, +0x3A8..+0x3E3 zeroed, [+0x61C] = -1
const STATION_POST_INIT: usize = 0x0242_ECB0; // (st): genre [st+0x380] from settings +0x14, walks settings +0x3C lists
const STATION_SIZE: usize = 0x660;
/// Settings copy: 0x40 bytes of header (06-verifs V3: lists at +0x40 + 0xC*i, count at +0x3C); the rest of
/// the block stays zero so any reader past the header sees no entry.
const CLONE_SETTINGS_SIZE: usize = 0x200;

fn create_clone(base: usize, e: usize, index: usize, hash: u32, remaining: usize) -> bool {
    let Some(n) = mem::u32(e + 0x840).map(|n| n as usize) else { return false };
    if n >= STATION_CAPACITY {
        log(&format!("clone: station 0x{hash:08X} ignored (station table full)"));
        return false;
    }
    if let Some((i, st, _)) = find_station(e, hash) {
        log(&format!("clone: 0x{hash:08X} already there (index {i}, st 0x{st:X}), nothing made"));
        return false;
    }
    let Some((_, _, src)) = find_station(e, WKTT_HASH) else {
        log("clone: WKTT 0x8AA15692 not found, nothing made");
        return false;
    };
    let mut c = vec![0u8; CLONE_SETTINGS_SIZE];
    if !mem::bytes(src, &mut c[..0x40]) {
        log("clone: WKTT settings unreadable, nothing made");
        return false;
    }
    let flags = u32::from_le_bytes(c[1..5].try_into().unwrap());
    c[1..5].copy_from_slice(&(flags & !0x3C).to_le_bytes()); // neither locked (bits 2-3) nor hidden (4-5)
    c[8..12].copy_from_slice(&hash.to_le_bytes());
    c[0x0C..0x10].copy_from_slice(&(STATION_PLACE + index as u32).to_le_bytes());
    // Clear the track-list count at +0x3C and its adjacent field at +0x38.
    c[0x38..0x40].fill(0);
    // shortcut: leaked on purpose; the station keeps a pointer to it ([st+0x360]) for the whole process.
    let c = Box::leak(c.into_boxed_slice()).as_mut_ptr() as usize;
    // SAFETY: the game's own allocator, constructor and post-init, on the script thread (as the natives
    // that change stations), with a block of the size the game frees (0x660).
    unsafe {
        let alloc: extern "C" fn(usize) -> usize = std::mem::transmute(base + STATION_ALLOC);
        let ctor: extern "C" fn(usize, usize) -> usize = std::mem::transmute(base + STATION_CTOR);
        let post: extern "C" fn(usize) = std::mem::transmute(base + STATION_POST_INIT);
        let st = alloc(STATION_SIZE);
        if st == 0 {
            log("clone: the game's allocator gave nothing, nothing made");
            return false;
        }
        ctor(st, c);
        let Some(info_count) = add_info_entry(e, hash, NAME_KEY + index as u32, remaining) else {
            return false;
        };
        // The slot first, then the count (an index is only read below the count).
        let ok = mem::write(e + 0x40 + n * 8, &(st as u64).to_le_bytes()) && mem::write(e + 0x840, &(n as u32 + 1).to_le_bytes());
        if !ok {
            let _ = mem::write(e + 0x10, &info_count.to_le_bytes());
            log("clone: writing the station array FAILED");
            return false;
        }
        post(st);
        // Re-sort and recount at the next radio update (0x0245DA9E), gate opened as for the reveal.
        let ok = mem::write(e + 0x978, &[1]) && mem::write(e + 0x97A, &[1]);
        log(&format!("station: 0x{hash:08X} {}", if ok { "added to radio wheel" } else { "failed to mark radio wheel dirty" }));
        true
    }
}

const TEXT_CORE: usize = 0x0375_80D0;
const NAME_KEY: u32 = 0x383C_205E;
const NAME_CALL_SITE: usize = 0x00C3_F5FB;
static STATION_NAMES: OnceLock<Vec<StationName>> = OnceLock::new();
struct StationName {
    label: Box<[u8]>,
    // The game can keep this pointer after the hook returns.
    object: OnceLock<usize>,
    collision: OnceLock<bool>,
    no_tracker_logged: AtomicBool,
}
/// Bytes of the template object copied (the vtable at +0, the string at +0x08; the rest unknown).
const TEXT_OBJECT_SIZE: usize = 0x40;

/// Car HUD title/artist: keys from the game's natives while Own Radio is tuned in; text from the file name.
struct TrackTextHook {
    station_hash: u32,
    song_key: u32,
    artist_key: u32,
    artist: String,
    title: String,
    /// N10: game text objects whose string pointer [+0x08] is ours: (object, old pointer, our pointer).
    patched: Vec<(usize, u64, u64)>,
    /// N11: name_call passes tried (max 10) and keys done (bit 1 title, bit 2 artist).
    patch_attempts: u8,
    done_keys: u8,
}
static TRACK_TEXT: Mutex<Option<TrackTextHook>> = Mutex::new(None);
/// Title/artist substitution at the localization path (0x0375D28C) only while a local track is shown.
static TRACK_SUBSTITUTE: AtomicBool = AtomicBool::new(false);
fn sync_track_text(station_hash: u32, song_key: u32, artist_key: u32, artist: String, title: String) {
    let mut guard = TRACK_TEXT.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_some_and(|t| {
        t.station_hash == station_hash && t.song_key == song_key && t.artist_key == artist_key && t.artist == artist && t.title == title
    }) {
        TRACK_SUBSTITUTE.store(true, Relaxed);
        return;
    }
    if let Some(old) = guard.as_mut() {
        restore_track_patches(old);
    }
    *guard = Some(TrackTextHook {
        station_hash,
        song_key,
        artist_key,
        artist,
        title,
        patched: Vec::new(),
        patch_attempts: 0,
        done_keys: 0,
    });
    TRACK_SUBSTITUTE.store(true, Relaxed);
}

fn clear_track_text() {
    // Restore the borrowed strings when the track changes.
    TRACK_SUBSTITUTE.store(false, Relaxed);
}

fn station_label(value: &str) -> Option<String> {
    const MAX_BYTES: usize = 96;
    let mut name = display_text(value);
    if name.len() > MAX_BYTES {
        let mut end = MAX_BYTES;
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
    }
    (!name.is_empty()).then_some(name)
}

pub(crate) fn display_text(value: &str) -> String {
    value.replace(['\u{2019}', '\u{2018}', '\u{02bc}'], "'").replace('\0', "")
}

/// The NUL-ended printable ASCII string at `at` (1..=96 bytes), if there is one.
fn ascii_at(at: usize) -> Option<String> {
    let mut b = [0u8; 97];
    if !mem::bytes(at, &mut b) {
        return None;
    }
    let len = b.iter().position(|&c| c == 0)?;
    (len > 0 && b[..len].iter().all(|&c| (0x20..0x7F).contains(&c))).then(|| String::from_utf8_lossy(&b[..len]).into_owned())
}

/// Worker or game thread: gives each patched object its own string back, if [+0x08] is still ours.
fn restore_track_patches(t: &mut TrackTextHook) {
    for (obj, old, ours) in t.patched.drain(..) {
        if mem::u64(obj + 8) == Some(ours) && mem::write(obj + 8, &old.to_le_bytes()) {
        }
    }
}

/// N10, game thread (from `name_call`): the game's own text objects for the track title and
/// artist get our strings at [+0x08], if they look like WKTT's object (same vtable, ASCII string).
/// N12: also from the script tick (game thread), with `ctx` 0 (no wheel context) and `wktt` 0.
unsafe fn patch_track_text(ctx: u64, wktt: usize) {
    if !TRACK_SUBSTITUTE.load(Relaxed) {
        return;
    }
    let core: extern "C" fn(u64, u32, u32, u64) -> usize = std::mem::transmute(BASE.load(Relaxed) + TEXT_CORE);
    // The reference vtable: WKTT's text object, else our name object (a copy of it), else a lookup.
    let reference = match (wktt, STATION_NAMES.get().and_then(|names| names.iter().find_map(|name| name.object.get().copied())).unwrap_or(0)) {
        (0, 0) => {
            let mut local = [0xFFFF_FFFF_0000_0000u64, 0];
            core(local.as_mut_ptr() as u64, WKTT_HASH, 1, 0)
        }
        (0, name) => name,
        (w, _) => w,
    };
    let Some(vtable) = mem::u64(reference) else { return };
    let mut guard = TRACK_TEXT.lock().unwrap_or_else(|e| e.into_inner());
    let Some(t) = guard.as_mut() else { return };
    if t.done_keys == 0b11 || t.patch_attempts >= 10 || (t.title.is_empty() && t.artist.is_empty()) {
        return;
    }
    t.patch_attempts += 1;
    let artist = t.artist.clone();
    for (bit, key, text) in [(1u8, t.song_key, t.title.clone()), (2u8, t.artist_key, artist)] {
        if t.done_keys & bit != 0 {
            continue;
        }
        // N11: the title path (0x0375D280) is called with r8b = 1 and, at 0x01CD529F, a fresh local
        // context {0xFFFFFFFF00000000}; the name call's (wheel context, r8 = 0) misses track keys.
        let mut local = [0xFFFF_FFFF_0000_0000u64, 0];
        let mut obj = core(local.as_mut_ptr() as u64, key, 1, 0);
        if obj == 0 && ctx != 0 {
            obj = core(ctx, key, 1, 0);
        }
        if obj == 0 || obj % 8 != 0 {
            continue;
        }
        // Found: whatever happens next, this key is not tried again for this track.
        t.done_keys |= bit;
        let vt = mem::u64(obj);
        let old = mem::u64(obj + 8).unwrap_or(0);
        if vt != Some(vtable) || ascii_at(old as usize).is_none() {
            continue;
        }
        let mut owned = text.clone().into_bytes();
        owned.push(0);
        // shortcut: leaked, the UI may still read it after a restore; a few bytes per track.
        let ours = Box::leak(owned.into_boxed_slice()).as_ptr() as u64;
        if mem::write(obj + 8, &ours.to_le_bytes()) {
            t.patched.push((obj, old, ours));
        }
    }
}

unsafe extern "C" fn name_call(r: *mut hook::Regs) {
    if guard_callback("station name", || resolve_name(r)).is_none() {
        (*r).rax = 0;
    }
}

unsafe fn resolve_name(r: *mut hook::Regs) {
    let r = &mut *r;
    r.rax = 0;
    let key = r.rdx as u32;
    let base = BASE.load(Relaxed);
    let core: extern "C" fn(u64, u32, u32, u64) -> usize = std::mem::transmute(base + TEXT_CORE);
    let Some(name) = STATION_NAMES.get()
        .and_then(|names| names.get(key.wrapping_sub(NAME_KEY) as usize))
    else { return };
    // r9 is the widget's text tracker: the core resets it (0x009B31B0) and fills it on a hit only
    // (0x009B30D0); the widget checks it each frame (0x00C3F40B). So the collision check is made
    // once with no tracker, and the tracker is filled by a real hit (WKTT's) before our object goes back.
    if *name.collision.get_or_init(|| {
        let collision = core(r.rcx, key, r.r8 as u32, 0) != 0;
        if collision {
            log(&format!("name: key 0x{key:08X} already exists in the game's text: left to the game"));
        }
        collision
    }) {
        return;
    }
    let wktt = core(r.rcx, WKTT_HASH, r.r8 as u32, r.r9);
    if name.object.get().is_none() {
        // The template: WKTT's own text object.
        let mut bytes = [0u8; TEXT_OBJECT_SIZE];
        if wktt == 0 || !mem::bytes(wktt, &mut bytes) {
            if !name.no_tracker_logged.swap(true, Relaxed) {
                log("name: no WKTT text object to copy, the name stays empty");
            }
            return;
        }
        bytes[8..16].copy_from_slice(&(name.label.as_ptr() as u64).to_le_bytes());
        // shortcut: leaked, 8-aligned and never freed; if the game refcounts or frees text objects this must change.
        name.object.get_or_init(|| {
            Box::leak(Box::new(std::mem::transmute::<[u8; TEXT_OBJECT_SIZE], [u64; TEXT_OBJECT_SIZE / 8]>(bytes))).as_ptr() as usize
        });
    }
    if wktt == 0 && !name.no_tracker_logged.swap(true, Relaxed) {
        log("name: WKTT lookup missed on this call, the tracker stays empty");
    }
    if wktt != 0 {
        patch_track_text(r.rcx, wktt);
    }
    r.rax = name.object.get().copied().unwrap_or(0) as u64;
}

const LOGO_KEY: u64 = 0x4565_E746_0CD7_1E92; // station 39's f8
fn place_name_hook(game: usize) {
    let what = "name call 0x00C3F5FB";
    log(&format!("hook: placing {what}"));
    match hook::redirect_call(game + NAME_CALL_SITE, game + TEXT_CORE, name_call, true, what).and_then(|p| hook::write_live(&[p])) {
        Ok(()) => log(&format!("hook: {what} placed")),
        Err(e) => log(&format!("hook: {what} NOT placed: {e}")),
    }
}

const WKTT_HASH: u32 = 0x8AA1_5692;
fn add_info_entry(e: usize, hash: u32, name_key: u32, remaining: usize) -> Option<u16> {
    let (Some(table), Some(header)) = (mem::u64(e + 0x08), mem::u32(e + 0x10)) else {
        log("station info: info table unreadable, nothing written");
        return None;
    };
    let (table, n, cap) = (table as usize, (header & 0xFFFF) as usize, (header >> 16) as usize);
    if n >= INFO_LIMIT {
        log("station info: table full, station ignored");
        return None;
    }
    let mut old = vec![0u8; n * 0x18];
    if table == 0 || n == 0 || !mem::bytes(table, &mut old) {
        log("station info: info table empty or unreadable, nothing written");
        return None;
    }
    let hash_at = |j: usize| u32::from_le_bytes(old[j * 0x18..j * 0x18 + 4].try_into().unwrap());
    if (0..n).any(|j| hash_at(j) == hash) {
        log(&format!("station info: 0x{hash:08X} already in the info table, nothing written"));
        return None;
    }
    let Some(w) = (0..n).find(|&j| hash_at(j) == WKTT_HASH) else {
        log("station info: WKTT 0x8AA15692 not in the info table, nothing written");
        return None;
    };
    let mut entry = old[w * 0x18..(w + 1) * 0x18].to_vec();
    entry[..4].copy_from_slice(&hash.to_le_bytes());
    // f4: the wheel's text key for the name; ours, answered by `name_call`.
    entry[4..8].copy_from_slice(&name_key.to_le_bytes());
    // N3 logo 1: the logo key of station 39 (hidden, never on the wheel), in place of WKTT's.
    entry[8..16].copy_from_slice(&LOGO_KEY.to_le_bytes());
    let count = ((n + 1) as u16).to_le_bytes();
    let ok = if cap > n && cap <= 0x1000 {
        mem::write(table + n * 0x18, &entry) && mem::write(e + 0x10, &count)
    } else {
        // u64 cells: 8-aligned, like the game's own buffer. Leave room for the rest of this batch.
        let capacity = (n + remaining).min(INFO_LIMIT);
        let buf = vec![0u64; capacity * 3].leak();
        let new = buf.as_mut_ptr() as usize;
        let new_header = ((capacity as u32) << 16) | (n + 1) as u32;
        let prepared = mem::write(new, &old) && mem::write(new + n * 0x18, &entry);
        if prepared && mem::write(e + 0x08, &(new as u64).to_le_bytes()) {
            let committed = if (n..=0x1000).contains(&cap) {
                mem::write(e + 0x10, &new_header.to_le_bytes())
            } else {
                // Preserve adjacent data if the field does not look like a capacity.
                mem::write(e + 0x10, &count)
            };
            if !committed {
                let _ = mem::write(e + 0x08, &(table as u64).to_le_bytes());
            }
            committed
        } else {
            false
        }
    };
    if !ok {
        log("station info: a write FAILED");
    }
    ok.then_some(n as u16)
}

const SONG_CALL: (usize, usize) = (0x04BF_3A3E, 0x04C0_BBD0);
const ARTIST_CALL: (usize, usize) = (0x04BF_39DE, 0x04C0_BD00);
const CLONE_SONG_KEY: u32 = 0xF0D6_9BC9; // "Jump Into The Fire" (N8)
const CLONE_ARTIST_KEY: u32 = 0x4879_4B15; // "HARRY NILSSON" (N8)
static OURS_NOW: AtomicBool = AtomicBool::new(false);
static CAR_NOW: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
unsafe fn track_key_call(r: *mut hook::Regs, song: bool) {
    let r = &mut *r;
    r.rax = 0;
    let handle = [mem::u64(r.rcx as usize).unwrap_or(0), mem::u64(r.rcx as usize + 8).unwrap_or(0)];
    let ours = OURS_NOW.load(Relaxed) && handle[0] == CAR_NOW[0].load(Relaxed) && handle[1] == CAR_NOW[1].load(Relaxed) && handle[0] != 0;
    let key = if song { CLONE_SONG_KEY } else { CLONE_ARTIST_KEY };
    if ours {
        r.rax = key as u64;
    }

}
unsafe extern "C" fn song_key_call(r: *mut hook::Regs) {
    if guard_callback("track label", || track_key_call(r, true)).is_none() {
        (*r).rax = 0;
    }
}
unsafe extern "C" fn artist_key_call(r: *mut hook::Regs) {
    if guard_callback("track label", || track_key_call(r, false)).is_none() {
        (*r).rax = 0;
    }
}

fn place_track_key_hooks(game: usize) {
    let mut patches = Vec::new();
    for ((site, target), before, what) in [(SONG_CALL, song_key_call as hook::Before, "song key call 0x04BF3A3E"), (ARTIST_CALL, artist_key_call as hook::Before, "artist key call 0x04BF39DE")] {
        match hook::redirect_call(game + site, game + target, before, true, what) {
            Ok(p) => patches.push(p),
            Err(e) => {
                log(&format!("hook: {what} NOT placed: {e}"));
                return;
            }
        }
    }
    match hook::write_live(&patches) {
        Ok(()) => log("hook: song/artist key calls 0x04BF3A3E / 0x04BF39DE placed"),
        Err(e) => log(&format!("hook: song/artist key calls NOT placed: {e}")),
    }
}

fn tick(s: &mut State, now: u64) {
    if !s.initialized {
        let base = BASE.load(Relaxed);
        if let Some(e) = mem::u64(base + RADIO_ENTITY).filter(|&e| e != 0) {
            let e = e as usize;
            if let (Some(visible), Some(total)) = (mem::u32(e + 0x964), mem::u32(e + 0x840)) {
                if visible != 0 && visible <= total && total as usize <= STATION_CAPACITY {
                    s.initialized = true;
                    // The visible prefix plus all existing hidden stations must fit in the inline table.
                    let free = STATION_CAPACITY - total as usize;
                    let info_free = mem::u32(e + 0x10)
                        .map_or(0, |header| INFO_LIMIT.saturating_sub((header & 0xFFFF) as usize));
                    let limit = free.min(info_free).min(s.stations.len());
                    for (index, station) in s.stations.iter_mut().enumerate() {
                        if index >= limit {
                            log(&format!("clone: station 0x{:08X} ignored (radio wheel or info table has no free entry)", station.hash));
                            continue;
                        }
                        station.added = create_clone(base, e, index, station.hash, limit - index);
                    }
                }
            }
        }
    }
    let car = car();
    let radio_on = car.is_some_and(|c| native(GET_ENTITY_RADIO_IS_ON, &[c.0, c.1, 0])[0] as u8 != 0);
    let hash = if radio_on { native(GET_PLAYER_RADIO_STATION_HASH, &[])[0] as u32 } else { 0 };
    let tuned = s.stations.iter().position(|station| station.added && station.hash == hash);
    let ours = tuned.is_some();
    let c = car.unwrap_or((0, 0));
    CAR_NOW[0].store(c.0, Relaxed);
    CAR_NOW[1].store(c.1, Relaxed);
    OURS_NOW.store(ours, Relaxed);
    if tuned != s.tuned {
        media::TUNED.store(tuned.map_or(0, |index| index + 1), Relaxed);
        if let Some(previous) = s.tuned {
            if let Some(player) = &s.stations[previous].player {
                player.send(Command::Pause);
            }
        }
        clear_track_text();
        s.tuned = tuned;
        if let Some(index) = tuned {
            let station = &mut s.stations[index];
            if let Some(library) = station.library.take() {
                station.player = Some(Player::start(index + 1, library, move |message| {
                    log(&format!("station 0x{hash:08X}: {message}"));
                }));
            }
            if let Some(player) = &station.player {
                player.send(Command::Play);
            }
            log(&format!("tuned to Own Radio 0x{hash:08X}: your music on"));
        } else {
            log("off Own Radio: your music paused");
        }
    }
    let player = tuned.and_then(|index| s.stations[index].player.as_ref());
    if let Some(player) = player {
        if let Some(c) = car {
            let song_key = native(FIND_ENTITY_RADIO_SONG_TEXT, &[c.0, c.1])[0] as u32;
            let artist_key = native(FIND_ENTITY_RADIO_ARTIST_TEXT, &[c.0, c.1])[0] as u32;
            if song_key != 0 && artist_key != 0 {
                let (artist, title) = player.now_playing();
                if artist.is_empty() && title.is_empty() {
                    clear_track_text();
                } else {
                    sync_track_text(hash, song_key, artist_key, artist, title);
                    // N12: patched from here (game thread) before the wheel reads the title; every 0.5 s, 10 tries.
                    if now.saturating_sub(PATCH_LAST_TRY.load(Relaxed)) >= 500 {
                        PATCH_LAST_TRY.store(now, Relaxed);
                        // SAFETY: the script tick runs on the game's thread, as the wheel's own text calls.
                        unsafe { patch_track_text(0, 0) };
                    }
                }
            }
        }
    }
    let to_mute = car.filter(|_| ours);
    if s.muted != to_mute {
        if let Some(old) = s.muted.take() {
            set_radio_volume(old, 1.0);
        }
    }
    if let Some(car) = to_mute {
        set_radio_volume(car, 0.0);
        s.muted = Some(car);
    }
    let front = ours && game_in_front();
    for i in 0..2 {
        let (code, command) = s.keys[i];
        // SAFETY: a plain Win32 query.
        let down = unsafe { GetAsyncKeyState(code) } as u16 & 0x8000 != 0;
        if down && !s.keys_down[i] && front {
            if let Some(player) = player {
                player.send(command);
            }
        }
        s.keys_down[i] = down;
    }
}
unsafe extern "system" fn worker(_: *mut c_void) -> u32 {
    guard_callback("startup", || run_worker()).unwrap_or(0)
}

unsafe fn run_worker() -> u32 {
    if let Some(path) = SELF_PATH.get().map(|p| p.with_file_name("own_radio.log")) {
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1024 * 1024) {
            let _ = std::fs::remove_file(&path);
        }
    }
    let how = if AS_PROXY {
        let bound = exports::SLOTS.iter().filter(|&&s| s != 0).count();
        format!("as xinput1_4.dll ({bound} of {} XInput functions passed on)", exports::COUNT)
    } else {
        "under another name".to_string()
    };
    log(&format!("Own Radio {VERSION} loaded {how}; host {} (pid {})", module_path(std::ptr::null_mut()).display(), GetCurrentProcessId()));

    if AS_PROXY {
        let missing = exports::SLOTS.iter().filter(|&&slot| slot == 0).count();
        if missing != 0 {
            log(&format!("XInput: {missing} unresolved exports; missing calls return ERROR_DEVICE_NOT_CONNECTED"));
        }
        if missing == exports::COUNT {
            log("XInput: System32 xinput1_4.dll unavailable; Own Radio stays off");
            return 0;
        }
    }

    let Settings { mut stations, keys } = load_settings();
    if stations.len() > STATION_CAPACITY {
        log(&format!("settings: ignoring {} stations beyond the radio table limit", stations.len() - STATION_CAPACITY));
        stations.truncate(STATION_CAPACITY);
    }
    let _ = STATION_NAMES.set(stations.iter().map(|station| StationName {
        label: station.name.bytes().chain([0]).collect(),
        object: OnceLock::new(),
        collision: OnceLock::new(),
        no_tracker_logged: AtomicBool::new(false),
    }).collect());
    let logo_file = SELF_PATH.get().and_then(|path| path.parent()).unwrap_or_else(|| std::path::Path::new(".")).join(&stations[0].logo_file);
    if stations.iter().skip(1).any(|station| station.logo_file != stations[0].logo_file) {
        log("logo: only one wheel texture is supported; additional logo files are ignored");
    }

    // The game's image: looked for every 0.25 s for up to five minutes, then its code for 3 s
    // steady (the runtime may still be setting it up).
    let mut game = 0usize;
    for _ in 0..1200 {
        if let Some(base) = find_game() {
            game = base;
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if game != 0 {
        // N24: at once, before the code check: the game asks for its DirectStorage factory early (N23: < 3.7 s).
        logo::install(game, Some(&logo_file));
    }
    if game == 0 {
        log("game NOT found within five minutes (another game version?): Own Radio stays off");
        return 0;
    }
    let mut steady = 0;
    for _ in 0..1200 {
        steady = if code_ready(game) { steady + 1 } else { 0 };
        if steady >= 12 {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if steady < 12 {
        log("the game's code never looked as this build has it: Own Radio stays off");
        return 0;
    }
    BASE.store(game, Relaxed);
    place_track_key_hooks(game);
    place_name_hook(game);
    let stations = stations.into_iter().enumerate().map(|(index, station)| ActiveStation {
        hash: STATION_HASH + index as u32,
        library: Some(station.library),
        player: None,
        added: false,
    }).collect();
    if let Ok(mut state) = STATE.lock() {
        *state = Some(State { keys, stations, tuned: None, initialized: false, muted: None, keys_down: [false; 2] });
    }
    match hook::hook_entry(game + SCRIPT_TICK, &SCRIPT_TICK_PROLOGUE, script_entered, "script hook").and_then(|p| hook::write_live(&[p])) {
        Ok(()) => log(&format!("game found at 0x{game:X} (game_scarlett_master.exe 1.0.2.1): hook placed, natives checked")),
        Err(e) => log(&format!("the hook was NOT placed, Own Radio stays off: {e}")),
    }
    0
}

/// Walks this process's memory for a mapped image whose PE header is the game's (as Mandy Love).
unsafe fn find_game() -> Option<usize> {
    let process = GetCurrentProcess();
    let mut addr = 0x10000usize;
    let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
    while addr < 0x7FFF_FFFF_0000 {
        if VirtualQuery(addr as *const c_void, &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) == 0 {
            break;
        }
        let base = info.BaseAddress as usize;
        let size = info.RegionSize;
        if info.State == MEM_COMMIT && info.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0 && size >= 0x1000 && is_game_header(process, base) {
            let mut found = [0u8; 19];
            // A copy of the file has the same header: only the mapped image has the code in place.
            if mem::bytes(base + SCRIPT_TICK, &mut found) && found == SCRIPT_TICK_PROLOGUE {
                return Some(base);
            }
        }
        let next = base.saturating_add(size);
        if next <= addr {
            break;
        }
        addr = next;
    }
    None
}

unsafe fn is_game_header(process: *mut c_void, base: usize) -> bool {
    let mut h = [0u8; 0x400];
    let mut read = 0usize;
    if ReadProcessMemory(process, base as *const c_void, h.as_mut_ptr().cast(), h.len(), &mut read) == 0 || read != h.len() || &h[..2] != b"MZ" {
        return false;
    }
    let pe = u32::from_le_bytes([h[0x3c], h[0x3d], h[0x3e], h[0x3f]]) as usize;
    if pe + 24 + 60 > h.len() || &h[pe..pe + 4] != b"PE\0\0" {
        return false;
    }
    let u16_at = |o: usize| u16::from_le_bytes([h[o], h[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes([h[o], h[o + 1], h[o + 2], h[o + 3]]);
    u16_at(pe + 4) == GAME_MACHINE && u32_at(pe + 8) == GAME_TIMESTAMP && u32_at(pe + 24 + 56) == GAME_SIZE_OF_IMAGE
}

#[cfg(test)]
mod release_tests {
    use super::*;

    #[test]
    fn station_label_is_bounded_without_splitting_utf8() {
        let input = format!("{}\u{00e9}", "a".repeat(95));
        assert_eq!(station_label(&input).as_deref(), Some(&input[..95]));
        assert_eq!(station_label("L\u{2019}onde").as_deref(), Some("L'onde"));
        assert_eq!(station_label("\0"), None);
    }

    #[test]
    fn callback_returns_to_its_caller_after_a_panic() {
        assert_eq!(guard_callback("test", || 42), Some(42));
        assert_eq!(guard_callback("test", || -> i32 { panic!("test panic") }), None);
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[test]
    fn parses_station_sections_in_numeric_order_with_independent_defaults() {
        let settings = parse_settings("\u{feff}[general]\nkey_next = F4\n[station.10]\nname = Jazz\nvolume = 110\n[station.2]\nname = Rock\nfolder = \"D:\\Rock\"\nlogo_file = rock.png\nshuffle = off\n[station.2]\nvolume = 25\n[unknown]\nname = ignored");
        assert_eq!(settings.keys[0].0, 0x73);
        assert_eq!(settings.stations.len(), 2);
        let rock = &settings.stations[0];
        assert_eq!(rock.name, "Rock");
        assert_eq!(rock.library.folder, PathBuf::from("D:\\Rock"));
        assert_eq!(rock.logo_file, PathBuf::from("rock.png"));
        assert!(!rock.library.shuffle);
        assert_eq!(rock.library.volume, 0.25);
        let jazz = &settings.stations[1];
        assert_eq!(jazz.name, "Jazz");
        assert_eq!(jazz.library.volume, 1.0);
        assert!(jazz.library.shuffle);
    }

    #[test]
    fn parses_legacy_flat_keys() {
        let settings = parse_settings("station_name = Legacy FM\nfolder = \nlogo_file = \nshuffle = no\nvolume = 35 ; percent\nkey_previous = 0x23");
        assert_eq!(settings.keys[1].0, 0x23);
        assert_eq!(settings.stations.len(), 1);
        let legacy = &settings.stations[0];
        assert_eq!(legacy.name, "Legacy FM");
        assert_eq!(legacy.library.folder, music_folder());
        assert_eq!(legacy.logo_file, PathBuf::from("logo.png"));
        assert!(!legacy.library.shuffle);
        assert_eq!(legacy.library.volume, 0.35);
    }
}
