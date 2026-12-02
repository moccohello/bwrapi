use std::cell::Cell;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex;

use windows_sys::core::HRESULT;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    VirtualProtect, VirtualQuery, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY,
    PAGE_PROTECTION_FLAGS, PAGE_READWRITE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DefWindowProcW, DestroyWindow, GetClassNameW, RegisterClassW, WNDCLASSW};

use super::d3d::{self, Com, Device, Raw, TextureDesc, PRESENT_TEST};
use super::lock;

const PRESENT: usize = 8;
const CREATE_TEXTURE_2D: usize = 5;

/// One vtable entry this module points at its own function once, and the function it held then. The entry is never
/// written again: another program may have hooked it after this module, holding this module's function as its own
/// original, and writing over its hook would drop it or make the two call each other.
pub(super) struct Entry {
    slot: AtomicUsize,
    original: AtomicUsize,
    installing: Mutex<()>,
}

impl Entry {
    pub(super) const fn new() -> Self {
        Self { slot: AtomicUsize::new(0), original: AtomicUsize::new(0), installing: Mutex::new(()) }
    }

    /// Points `slot` at `hook` the first time; later calls write nothing. False when `slot` is another entry than the
    /// one first given, or the entry could not be written.
    ///
    /// # Safety
    /// `slot` is a vtable entry that stays mapped.
    pub(super) unsafe fn install(&self, slot: *mut usize, hook: usize) -> bool {
        let _installing = lock(&self.installing);
        let installed = self.slot.load(SeqCst);
        if installed != 0 {
            return installed == slot as usize;
        }
        self.original.store(unsafe { slot.read_volatile() }, SeqCst);
        if !unsafe { write_entry(slot, hook) } {
            return false;
        }
        self.slot.store(slot as usize, SeqCst);
        true
    }

    pub(super) fn slot(&self) -> usize {
        self.slot.load(SeqCst)
    }

    pub(super) fn original(&self) -> usize {
        self.original.load(SeqCst)
    }
}

// The vtables lie in the read-only data of dxgi.dll and d3d11.dll; an entry on an executable page keeps it executable.
unsafe fn write_entry(slot: *mut usize, value: usize) -> bool {
    const EXECUTABLE: PAGE_PROTECTION_FLAGS = PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY;
    let size = std::mem::size_of::<usize>();
    unsafe {
        let mut region: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        if VirtualQuery(slot.cast(), &mut region, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) == 0 {
            return false;
        }
        let writable = if region.Protect & EXECUTABLE != 0 { PAGE_EXECUTE_READWRITE } else { PAGE_READWRITE };
        let mut previous: PAGE_PROTECTION_FLAGS = 0;
        if VirtualProtect(slot.cast(), size, writable, &mut previous) == 0 {
            return false;
        }
        slot.write_volatile(value);
        VirtualProtect(slot.cast(), size, previous, &mut previous);
    }
    true
}

pub(super) static PRESENT_ENTRY: Entry = Entry::new();
/// While set, the `Present` of a chain on a window of the wanted class gives its device.
static ARMED: AtomicBool = AtomicBool::new(false);
/// The chain of the wanted window has no Direct3D 11 device.
static NOT_D3D11: AtomicBool = AtomicBool::new(false);
static WANTED_CLASS: Mutex<Vec<u16>> = Mutex::new(Vec::new());
static OTHER_CHAINS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Every swap chain of the process shares the vtable of dxgi.dll, so a throwaway chain shows the entry the next
/// `Present` of the chain on a window of `class` comes through.
pub(super) fn watch_presents(class: &str) -> bool {
    *lock(&WANTED_CLASS) = class.encode_utf16().collect();
    lock(&OTHER_CHAINS).clear();
    let slot = PRESENT_ENTRY.slot();
    let slot = if slot != 0 { slot } else { throwaway_present_slot() };
    if slot == 0 || !unsafe { PRESENT_ENTRY.install(slot as *mut usize, present as *const () as usize) } {
        return false;
    }
    NOT_D3D11.store(false, SeqCst);
    ARMED.store(true, SeqCst);
    true
}

/// Takes the device of the wanted window's chain again at its next `Present`, once [`watch_presents`] ran.
pub(super) fn rewatch_presents() {
    if PRESENT_ENTRY.slot() != 0 {
        lock(&OTHER_CHAINS).clear();
        NOT_D3D11.store(false, SeqCst);
        ARMED.store(true, SeqCst);
    }
}

pub(super) fn not_d3d11() -> bool {
    NOT_D3D11.load(SeqCst)
}

fn throwaway_present_slot() -> usize {
    let class: Vec<u16> = "bwrapi_gpu_vtable\0".encode_utf16().collect();
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let window_class = WNDCLASSW { lpfnWndProc: Some(DefWindowProcW), hInstance: instance, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&window_class);
        let window = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 64, 64, 0, 0, instance, std::ptr::null());
        if window == 0 {
            return 0;
        }
        let slot = d3d::create_swap_chain(window).map_or(0, |(chain, _device)| (*(chain.raw() as *const *const usize)).add(PRESENT) as usize);
        DestroyWindow(window);
        slot
    }
}

type Present = unsafe extern "system" fn(Raw, u32, u32) -> HRESULT;

unsafe extern "system" fn present(chain: Raw, interval: u32, flags: u32) -> HRESULT {
    if flags & PRESENT_TEST == 0 && ARMED.load(SeqCst) {
        let _ = panic::catch_unwind(AssertUnwindSafe(|| adopt_if_wanted(chain)));
    }
    unsafe { std::mem::transmute::<usize, Present>(PRESENT_ENTRY.original())(chain, interval, flags) }
}

fn adopt_if_wanted(chain: Raw) {
    if lock(&OTHER_CHAINS).contains(&(chain as usize)) {
        return;
    }
    let Some(desc) = d3d::chain_desc(chain) else { return };
    let mut name = [0u16; 64];
    let length = unsafe { GetClassNameW(desc.window, name.as_mut_ptr(), name.len() as i32) }.max(0) as usize;
    if name[..length] != lock(&WANTED_CLASS)[..] {
        lock(&OTHER_CHAINS).push(chain as usize);
        return;
    }
    if !ARMED.swap(false, SeqCst) {
        return;
    }
    match d3d::chain_device(chain) {
        Some(device) => super::adopt(device),
        None => NOT_D3D11.store(true, SeqCst),
    }
}

pub(super) static CREATE_ENTRY: Entry = Entry::new();

thread_local! {
    static CAPTURE_DEVICE: Cell<usize> = const { Cell::new(0) };
    static CAPTURED: Cell<usize> = const { Cell::new(0) };
}

/// While alive, the first texture this thread makes on the device is kept.
pub(super) struct Capture;

impl Capture {
    /// `None` when the device's `CreateTexture2D` entry cannot be pointed at this module.
    pub(super) fn begin(device: &Device) -> Option<Self> {
        let slot = unsafe { (*(device.raw() as *const *mut usize)).add(CREATE_TEXTURE_2D) };
        if !unsafe { CREATE_ENTRY.install(slot, create_texture as *const () as usize) } {
            return None;
        }
        CAPTURE_DEVICE.set(device.raw() as usize);
        CAPTURED.set(0);
        Some(Self)
    }

    pub(super) fn finish(self) -> Option<Com> {
        unsafe { Com::take(CAPTURED.replace(0) as Raw) }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        CAPTURE_DEVICE.set(0);
        drop(unsafe { Com::take(CAPTURED.replace(0) as Raw) });
    }
}

type CreateTexture = unsafe extern "system" fn(Raw, *const TextureDesc, *const d3d::SubresourceData, *mut Raw) -> HRESULT;

unsafe extern "system" fn create_texture(device: Raw, desc: *const TextureDesc, initial: *const d3d::SubresourceData, texture: *mut Raw) -> HRESULT {
    let result = unsafe { std::mem::transmute::<usize, CreateTexture>(CREATE_ENTRY.original())(device, desc, initial, texture) };
    if result >= 0 && !texture.is_null() && CAPTURE_DEVICE.get() == device as usize && CAPTURED.get() == 0 {
        let created = unsafe { *texture };
        if let Some(kept) = unsafe { Com::borrowed(created) } {
            CAPTURED.set(kept.raw() as usize);
            std::mem::forget(kept);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_is_written_once_and_left_to_a_hook_put_over_it() {
        static ENTRY: Entry = Entry::new();
        let mut table = vec![0x1111usize, 0x2222, 0x3333];
        let base = table.as_mut_ptr();
        let (slot, other_slot) = unsafe { (base.add(1), base.add(2)) };
        unsafe {
            assert!(ENTRY.install(slot, 0xaaaa));
            assert_eq!((slot.read(), ENTRY.original()), (0xaaaa, 0x2222));
            slot.write(0xbbbb);
            assert!(ENTRY.install(slot, 0xaaaa), "armed again after another hook went over it");
            assert_eq!((slot.read(), ENTRY.original()), (0xbbbb, 0x2222));
            assert!(!ENTRY.install(other_slot, 0xaaaa));
            assert_eq!(other_slot.read(), 0x3333);
        }
    }
}
