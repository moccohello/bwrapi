//! State of the earliest load: the boot export sets it from the game thread before any code patch can exist.

use std::sync::atomic::Ordering::{Acquire, Release};
use std::sync::atomic::{AtomicBool, AtomicUsize};

/// Whether this DLL ran before the game's own code: from the game's first TLS callback on x64, from this DLL's own on x86.
pub(crate) static EARLY_BOOT: AtomicBool = AtomicBool::new(false);
/// Base of the writable copy of the game image, 0 while there is none.
pub(crate) static ALIAS_BASE: AtomicUsize = AtomicUsize::new(0);

/// The address a write to the game code at `execute` goes to: its writable copy once there is one, else `execute`
/// itself, which takes a protection change around the write.
pub(crate) fn writable(execute: usize, module: usize) -> usize {
    match ALIAS_BASE.load(Acquire) {
        0 => execute,
        alias => alias + execute.wrapping_sub(module),
    }
}

/// Runs on the game thread inside the game's first TLS callback (x64) or before it (x86), under the loader lock: it may
/// wait for no other thread, as a thread that starts or ends needs that lock.
pub fn boot() -> u32 {
    EARLY_BOOT.store(true, Release);
    crate::sections::install_detour();
    0
}

/// The 32-bit game gets this DLL in front of its imports, so its TLS callback is the first code of this DLL to run: the
/// loader calls the callbacks in the order it loaded the modules, the game's own last, and the game remaps its image in
/// the first of them. A program that only loads this DLL gets the callback too, and so does a DLL loaded into a game that
/// is past that moment: neither has anything to watch.
#[cfg(target_pointer_width = "32")]
mod tls {
    use std::ffi::c_void;

    use bwrapi_layout::Layout;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_IMAGE};

    const PROCESS_ATTACH: u32 = 1;

    /// The size of the image and its build time, as its mapped headers state them and the layout names a build by.
    fn build(headers: &[u8]) -> Option<(usize, u32)> {
        let u32_in = |at: usize| headers.get(at..at + 4).map(|raw| u32::from_le_bytes(raw.try_into().unwrap()));
        headers.starts_with(b"MZ").then_some(())?;
        let header = u32_in(0x3c)? as usize;
        if headers.get(header..header + 4)? != b"PE\0\0".as_slice() {
            return None;
        }
        // SizeOfImage is 56 bytes into the optional header in PE32 and PE32+ alike.
        Some((u32_in(header + 24 + 56)? as usize, u32_in(header + 8)?))
    }

    /// Whether the game's image is still the one the loader mapped: the copy the game lays over it covers its first page too.
    fn image_mapped() -> bool {
        let mut region: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let main = unsafe { GetModuleHandleW(std::ptr::null()) };
        let read = unsafe { VirtualQuery(main as *const c_void, &mut region, size_of::<MEMORY_BASIC_INFORMATION>()) };
        read == size_of::<MEMORY_BASIC_INFORMATION>() && region.Type == MEM_IMAGE
    }

    /// Whether the main image is a game build the layout names, still the one the loader mapped.
    fn main_image_waits() -> bool {
        let main = unsafe { GetModuleHandleW(std::ptr::null()) };
        let Some((size, stamp)) = (main != 0).then(|| build(unsafe { std::slice::from_raw_parts(main as *const u8, 0x400) })).flatten() else {
            return false;
        };
        Layout::detect(size, stamp).is_some() && image_mapped()
    }

    unsafe extern "system" fn attach(_: *mut c_void, reason: u32, _: *mut c_void) {
        if reason == PROCESS_ATTACH && main_image_waits() {
            super::boot();
        }
    }

    #[used]
    #[unsafe(link_section = ".CRT$XLB")]
    static CALLBACK: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) = attach;

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_size_and_build_time_are_read_where_both_header_kinds_keep_them() {
            for (machine, magic) in [(0x8664u16, 0x20bu16), (0x14c, 0x10b)] {
                let mut headers = vec![0u8; 0x200];
                headers[..2].copy_from_slice(b"MZ");
                headers[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
                headers[0x80..0x84].copy_from_slice(b"PE\0\0");
                headers[0x84..0x86].copy_from_slice(&machine.to_le_bytes());
                headers[0x88..0x8c].copy_from_slice(&0x1234_5678u32.to_le_bytes());
                headers[0x94..0x96].copy_from_slice(&magic.to_le_bytes());
                headers[0x80 + 24 + 56..0x80 + 24 + 60].copy_from_slice(&0x10ce_0000u32.to_le_bytes());
                assert_eq!(build(&headers), Some((0x10ce_0000, 0x1234_5678)));
            }
            assert_eq!(build(&[0u8; 0x200]), None);
            assert_eq!(build(b"MZ"), None);
        }

        #[test]
        fn the_main_image_of_this_process_is_still_the_one_the_loader_mapped() {
            assert!(image_mapped());
        }

        #[test]
        fn a_program_that_is_no_game_build_waits_for_nothing() {
            assert!(!main_image_waits());
        }
    }
}
