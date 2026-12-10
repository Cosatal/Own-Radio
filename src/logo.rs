//! N24: the clone's logo served from memory. The game's DirectStorage factory comes from the import
//! XCRDAPI.dll!DStorageGetFactory (IAT 0x06793FB8, single call 0x01D8E4F0, factory kept in 0x078F5E78).
//! The import is pointed at ours before that call: the factory and every queue it makes are wrapped in
//! objects of ours (the host's own vtables are read only, N23). Factory slots used by the game (checked
//! with gdis): OpenFile +0x20 (0x028C8C1E), CreateQueue +0x50 (0x028C95C7); queue EnqueueRequest +0x18
//! (0x028C9A0B). A request on ttdb_ui.ttpf at the logo's offset is rewritten into a memory request
//! holding our BC7 mip 0, tiled as the console's texture.
//!
//! Request layout, from the game's own builder 0x028C9960 (probable): +0x00 options (0x400000 memory
//! source, bit 0 compressed), +0x08 destination, +0x18 destination size, +0x20 source (file object or
//! memory pointer), +0x28 file offset, +0x30 source size.

use crate::{guard_callback, log, mem};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use windows_sys::Win32::System::Memory::{VirtualAlloc, VirtualProtect, MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE};

const IAT_GET_FACTORY: usize = 0x0679_3FB8;
const FACTORY_GLOBAL: usize = 0x078F_5E78;
const SLOT_OPEN_FILE: usize = 4;
const SLOT_CREATE_QUEUE: usize = 10;
const SLOT_ENQUEUE: usize = 3;
/// Slots forwarded by each wrapper (more than either interface has; unused ones are never called).
const SLOTS: usize = 32;
/// The logo's entry in ttdb_ui.ttpf (the zlib-compressed mip of the donor texture).
/// Wheel key, file offset and compressed size for each donor texture.
const DONORS: [(u64, u64, u32); 3] = [
    (0x4565_E746_0CD7_1E92, 0x0DE2_B600, 55_167),
    (0xA9F0_C7E3_951A_62E2, 0x211D_E700, 22_242), // AfroBank FM, marker 9.
    (0x2C53_5709_27DD_EFFB, 0x08E5_E900, 36_224), // Gloriana Blues Radio, marker 10, inferred wheel index 8.
];

pub const INDEPENDENT_LOGOS: usize = DONORS.len();

pub fn wheel_key(index: usize) -> u64 {
    DONORS.get(index).unwrap_or(&DONORS[0]).0
}
const LOGO_SIZE: usize = 65_536;
const OPTION_MEMORY_SOURCE: u64 = 0x40_0000;

static OUR_LOGO_DDS: &[u8] = include_bytes!("../assets/own_radio_logo.dds");
const DDS_HEADER: usize = 148; // "DDS " + 124-byte header + 20-byte DX10 header

static ORIG_GET_FACTORY: AtomicUsize = AtomicUsize::new(0);
static FACTORY_VTABLE: AtomicUsize = AtomicUsize::new(0);
static QUEUE_VTABLE: AtomicUsize = AtomicUsize::new(0);
/// N25: every file object of ttdb_ui.ttpf (it is opened several times; N24 kept only the last one).
static UI_FILES: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
static LOGO_DATA: [AtomicUsize; INDEPENDENT_LOGOS] = [const { AtomicUsize::new(0) }; INDEPENDENT_LOGOS];
static REPLACED: [AtomicU64; INDEPENDENT_LOGOS] = [const { AtomicU64::new(0) }; INDEPENDENT_LOGOS];

#[repr(C)]
struct Wrapper {
    vtable: usize,
    inner: usize,
}

/// Slot `slot` of the inner object's vtable.
unsafe fn inner_fn(inner: usize, slot: usize) -> usize {
    *((*(inner as *const usize)) as *const usize).add(slot)
}

/// GFX10 4 KiB standard layout for a 256x256 BC7 texture: 16x16-block tiles in row order.
/// Inside a tile, block address bits (low to high) are y0, y1, x0, x1, y2, x2, y3, x3.
pub fn tile_s4k(linear: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; linear.len()];
    for by in 0..64usize {
        for bx in 0..64usize {
            let tile = (by / 16) * 4 + bx / 16;
            let (x, y) = (bx % 16, by % 16);
            let block = (y & 3) | ((x & 3) << 2)
                | ((y & 4) << 2) | ((x & 4) << 3)
                | ((y & 8) << 3) | ((x & 8) << 4);
            let (src, dst) = ((by * 64 + bx) * 16, tile * 4096 + block * 16);
            out[dst..dst + 16].copy_from_slice(&linear[src..src + 16]);
        }
    }
    out
}

/// Our DDS checked (256x256, DXGI 98 BC7_UNORM, 1 mip, 65 536 bytes), its payload laid out as asked.
fn logo_payload() -> Result<Vec<u8>, String> {
    let d = OUR_LOGO_DDS;
    let u = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap());
    if d.len() != DDS_HEADER + LOGO_SIZE || &d[0..4] != b"DDS " || &d[84..88] != b"DX10" {
        return Err(format!("not a 256x256 BC7 DX10 DDS (len {})", d.len()));
    }
    let (h, w, mips, dxgi) = (u(12), u(16), u(28).max(1), u(128));
    if (w, h, mips, dxgi) != (256, 256, 1, 98) {
        return Err(format!("{w}x{h}, {mips} mips, DXGI {dxgi}"));
    }
    let p = &d[DDS_HEADER..];
    Ok(tile_s4k(p))
}

/// Executable thunks forwarding slot i to the inner object: mov rcx,[rcx+8]; mov rax,[rcx]; jmp [rax+8*i].
unsafe fn forwarders() -> Option<[usize; SLOTS]> {
    let page = VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as usize;
    if page == 0 {
        return None;
    }
    let mut out = [0usize; SLOTS];
    for (i, slot) in out.iter_mut().enumerate() {
        let mut code = vec![0x48, 0x8B, 0x49, 0x08, 0x48, 0x8B, 0x01, 0xFF, 0xA0];
        code.extend(((i * 8) as u32).to_le_bytes());
        code.resize(16, 0xCC);
        std::ptr::copy_nonoverlapping(code.as_ptr(), (page + i * 16) as *mut u8, 16);
        *slot = page + i * 16;
    }
    let mut old = 0;
    (VirtualProtect(page as *const c_void, 4096, PAGE_EXECUTE_READ, &mut old) != 0).then_some(out)
}

fn make_vtable(base: &[usize; SLOTS], overrides: &[(usize, usize)]) -> usize {
    let mut v = base.to_vec();
    for &(slot, f) in overrides {
        v[slot] = f;
    }
    Box::leak(v.into_boxed_slice()).as_ptr() as usize
}

fn wrap(vtable: usize, inner: usize) -> usize {
    Box::leak(Box::new(Wrapper { vtable, inner })) as *mut Wrapper as usize
}

/// NUL-ended UTF-16 path at `at`, if readable.
fn wide_at(at: usize) -> Option<String> {
    let mut b = [0u8; 520];
    if at < 0x10000 || !mem::bytes(at, &mut b) {
        return None;
    }
    let w: Vec<u16> = b.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    (w.len() > 3 && w.iter().all(|&c| c >= 0x20)).then(|| String::from_utf16_lossy(&w))
}

unsafe extern "system" fn get_factory(riid: usize, out: *mut usize) -> i32 {
    let orig: extern "system" fn(usize, *mut usize) -> i32 = std::mem::transmute(ORIG_GET_FACTORY.load(Relaxed));
    let hr = orig(riid, out);
    let _ = guard_callback("logo factory", || {
        if hr >= 0 && !out.is_null() && *out != 0 && FACTORY_VTABLE.load(Relaxed) != 0 {
            let inner = *out;
            *out = wrap(FACTORY_VTABLE.load(Relaxed), inner);
        } else {
            log(&format!("logo: factory unavailable (0x{hr:08X})"));
        }
    });
    hr
}

unsafe extern "system" fn open_file(this: *const Wrapper, path: usize, riid: usize, out: *mut usize) -> i32 {
    let inner = (*this).inner;
    let f: extern "system" fn(usize, usize, usize, *mut usize) -> i32 = std::mem::transmute(inner_fn(inner, SLOT_OPEN_FILE));
    let hr = f(inner, path, riid, out);
    let _ = guard_callback("logo file", || {
        if hr >= 0 && wide_at(path).is_some_and(|name| name.to_ascii_lowercase().ends_with("ttdb_ui.ttpf")) {
            if let Some(file) = mem::u64(out as usize).filter(|&file| file != 0) {
                if let Ok(mut files) = UI_FILES.lock() {
                    if files.len() < 16 && !files.contains(&(file as usize)) {
                        files.push(file as usize);
                    }
                }
            }
        }
    });
    hr
}

unsafe extern "system" fn create_queue(this: *const Wrapper, desc: usize, riid: usize, out: *mut usize) -> i32 {
    let inner = (*this).inner;
    let f: extern "system" fn(usize, usize, usize, *mut usize) -> i32 = std::mem::transmute(inner_fn(inner, SLOT_CREATE_QUEUE));
    let hr = f(inner, desc, riid, out);
    let _ = guard_callback("logo queue", || {
        if hr >= 0 && !out.is_null() && *out != 0 {
            let q = *out;
            *out = wrap(QUEUE_VTABLE.load(Relaxed), q);
        }
    });
    hr
}

unsafe extern "system" fn enqueue(this: *const Wrapper, req: *const u8) {
    let inner = (*this).inner;
    let f: extern "system" fn(usize, *const u8) = std::mem::transmute(inner_fn(inner, SLOT_ENQUEUE));
    let replacement = guard_callback("logo request", || replacement_request(req as usize)).flatten();
    let source = replacement.as_ref().map_or(req, |copy| copy.as_ptr());
    f(inner, source);
}

fn replacement_request(request: usize) -> Option<[u8; 0x80]> {
    // Match the source file pointer before reading a full request.
    let file = request.checked_add(0x20).and_then(mem::u64)?;
    if !UI_FILES.lock().unwrap_or_else(|error| error.into_inner()).contains(&(file as usize)) {
        return None;
    }
    let mut raw = [0u8; 0x38];
    if !mem::bytes(request, &mut raw) {
        return None;
    }
    let q = |o: usize| u64::from_le_bytes(raw[o..o + 8].try_into().unwrap());
    let offset = q(0x28);
    let packed = q(0x30) as u32;
    let unpacked = q(0x18) as u32;
    let options = q(0);
    let index = donor_for_request(offset, packed, unpacked, options)?;
    let data = LOGO_DATA[index].load(Relaxed);
    if data == 0 {
        return None;
    }
    let mut copy = [0u8; 0x80];
    if !mem::bytes(request, &mut copy) {
        return None;
    }
    copy[..8].copy_from_slice(&OPTION_MEMORY_SOURCE.to_le_bytes());
    copy[0x20..0x28].copy_from_slice(&(data as u64).to_le_bytes());
    copy[0x28..0x30].fill(0);
    copy[0x18..0x1C].copy_from_slice(&(LOGO_SIZE as u32).to_le_bytes());
    copy[0x30..0x34].copy_from_slice(&(LOGO_SIZE as u32).to_le_bytes());
    if REPLACED[index].fetch_add(1, Relaxed) == 0 {
        log(&format!("logo: station {} texture replaced at 0x{:X}", index + 1, DONORS[index].1));
    }
    Some(copy)
}

fn donor_for_request(offset: u64, packed: u32, unpacked: u32, options: u64) -> Option<usize> {
    if unpacked != LOGO_SIZE as u32 || options != 1 {
        return None;
    }
    DONORS.iter().position(|&(_, source, size)| (source, size) == (offset, packed))
}

fn prepare_logo(index: usize, path: &std::path::Path) {
    let station = index + 1;
    log(&format!("logo probe: station {station} PNG path={}", path.display()));
    if index >= DONORS.len() {
        log(&format!("logo probe: station {station} PNG skipped (no independent wheel texture)"));
        return;
    }
    let decoded = guard_callback("PNG decoder", || crate::logo_png::encode_png(path).map(|linear| tile_s4k(&linear)));
    let payload = match decoded {
        Some(Ok(tiled)) => {
            log(&format!("logo probe: station {station} PNG loaded OK"));
            Some(tiled)
        }
        Some(Err(error)) => {
            log(&format!("logo probe: station {station} PNG rejected ({error})"));
            None
        }
        None => {
            log(&format!("logo probe: station {station} PNG rejected (decoder panicked)"));
            None
        }
    };
    let payload = payload.or_else(|| {
        if index != 0 {
            return None;
        }
        match logo_payload() {
            Ok(embedded) => {
                log("logo probe: station 1 using embedded logo");
                Some(embedded)
            }
            Err(error) => {
                log(&format!("logo: embedded DDS rejected ({error})"));
                None
            }
        }
    });
    if let Some(payload) = payload {
        LOGO_DATA[index].store(Box::leak(payload.into_boxed_slice()).as_ptr() as usize, Relaxed);
    }
}

/// Points the game's import at ours. Must run before the game asks for the factory (0x01D8E4F0).
pub fn install(game: usize, paths: &[std::path::PathBuf]) {
    for (index, path) in paths.iter().enumerate() {
        if index != 0 && path == &paths[0] {
            log(&format!("logo: station {} uses the original donor image (no distinct PNG path)", index + 1));
        } else {
            prepare_logo(index, path);
        }
    }
    if mem::u64(game + FACTORY_GLOBAL).is_some_and(|f| f != 0) {
        log("logo: the game already has its DirectStorage factory: too late to wrap it, nothing replaced");
        return;
    }
    // SAFETY: executable page of ours; vtables leaked for the whole process.
    let Some(fwd) = (unsafe { forwarders() }) else {
        log("logo: no executable page for the wrappers, nothing replaced");
        return;
    };
    FACTORY_VTABLE.store(make_vtable(&fwd, &[(SLOT_OPEN_FILE, open_file as *const () as usize), (SLOT_CREATE_QUEUE, create_queue as *const () as usize)]), Relaxed);
    QUEUE_VTABLE.store(make_vtable(&fwd, &[(SLOT_ENQUEUE, enqueue as *const () as usize)]), Relaxed);
    let slot = game + IAT_GET_FACTORY;
    // The import must be bound (a readable address outside the game's image) before it is swapped:
    // waited for up to 3 s, as long as the game has not made its factory.
    let bound = |v: usize| v > 0x10000 && !(game..game + 0x0A00_0000).contains(&v) && mem::u8(v).is_some();
    let mut orig = 0;
    for _ in 0..600 {
        orig = mem::u64(slot).unwrap_or(0) as usize;
        if bound(orig) || mem::u64(game + FACTORY_GLOBAL).is_some_and(|f| f != 0) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if !bound(orig) || mem::u64(game + FACTORY_GLOBAL).is_some_and(|f| f != 0) {
        log(&format!("logo: import slot 0x06793FB8 not usable (0x{orig:X}) or factory already made, nothing replaced"));
        return;
    }
    ORIG_GET_FACTORY.store(orig, Relaxed);
    let mut old = 0;
    // SAFETY: the game's own import slot, made writable for the 8-byte swap, then put back.
    let ok = unsafe {
        VirtualProtect(slot as *const c_void, 8, PAGE_READWRITE, &mut old) != 0 && {
            std::ptr::write_volatile(slot as *mut usize, get_factory as *const () as usize);
            VirtualProtect(slot as *const c_void, 8, old, &mut old);
            true
        }
    };
    log(if ok { "logo: DirectStorage hook installed" } else { "logo: could not install DirectStorage hook" });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_exact_file_texture_signatures() {
        for (index, &(key, offset, packed)) in DONORS.iter().enumerate() {
            assert_eq!(wheel_key(index), key);
            assert_eq!(donor_for_request(offset, packed, 65_536, 1), Some(index));
            assert_eq!(donor_for_request(offset, packed + 1, 65_536, 1), None);
            assert_eq!(donor_for_request(offset, packed, 65_535, 1), None);
            assert_eq!(donor_for_request(offset, packed, 65_536, OPTION_MEMORY_SOURCE), None);
        }
        assert_eq!(wheel_key(3), wheel_key(0));
    }

    #[test]
    fn s4k_is_a_permutation() {
        let lin: Vec<u8> = (0..65536usize).map(|i| (i / 16) as u8 ^ (i / 4096) as u8).collect();
        let mut idx: Vec<u32> = (0..4096u32).collect();
        let lin_idx: Vec<u8> = idx.iter().flat_map(|&b| { let mut v = b.to_le_bytes().to_vec(); v.resize(16, 0); v }).collect();
        let t = super::tile_s4k(&lin_idx);
        // Coordinates (0,1), (1,0), (0,4), (4,0), (16,0), (0,16).
        for (src, dst) in [(64, 1), (1, 4), (256, 16), (4, 32), (16, 256), (1024, 1024)] {
            assert_eq!(t[dst * 16..dst * 16 + 4], (src as u32).to_le_bytes());
        }
        let mut seen: Vec<u32> = t.chunks(16).map(|c| u32::from_le_bytes(c[0..4].try_into().unwrap())).collect();
        seen.sort();
        idx.sort();
        assert_eq!(seen, idx);
        assert_eq!(&t[0..16], &lin_idx[0..16]); // block 0 stays first
        let _ = lin;
    }
}
