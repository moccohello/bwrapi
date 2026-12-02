//! The reader side of the game's frame publication.

use std::mem::size_of;
use std::sync::atomic::Ordering::Acquire;
use std::time::Duration;

use bwrapi_engine::publish::{Control, Publication, Region, VERSION};
use bwrapi_protocol::mapping::{open_view, View};
use bwrapi_protocol::names::{publish_data_name, publish_event_name, publish_name};
use bwrapi_protocol::owner::this_process;
use bwrapi_protocol::publication::prune_readers;
use bwrapi_protocol::status::{hook_state, GameStatus};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Memory::{VirtualQuery, FILE_MAP_ALL_ACCESS, FILE_MAP_READ, MEMORY_BASIC_INFORMATION};
use windows_sys::Win32::System::Threading::{OpenEventW, WaitForSingleObject, SYNCHRONIZATION_SYNCHRONIZE};

/// Holds a reader slot until dropped; the game publishes only while some reader is attached.
pub struct GamePublication {
    control: View,
    slot: usize,
    event: HANDLE,
    game: u32,
    data: Option<(u32, View, Region)>,
}

// The views are shared memory; the publication protocol orders every access.
unsafe impl Send for GamePublication {}

impl GamePublication {
    /// `None` when the game runs no in-game DLL or every reader slot is taken.
    pub fn open(pid: u32) -> Option<Self> {
        if GameStatus::open(pid).is_none_or(|status| status.hook_state != hook_state::INSTALLED) {
            return None;
        }
        Self::attach(pid)
    }

    /// The game publishes, but its in-game DLL is of another build than this program.
    pub fn other_build(pid: u32) -> bool {
        open_view(&publish_name(pid), FILE_MAP_READ, size_of::<Control>())
            .is_some_and(|view| unsafe { &*view.view.Value.cast::<Control>() }.version.load(Acquire) != VERSION)
    }

    fn attach(pid: u32) -> Option<Self> {
        let name = publish_name(pid);
        let control = open_view(&name, FILE_MAP_ALL_ACCESS, size_of::<Control>())?;
        let block = unsafe { &*control.view.Value.cast::<Control>() };
        if block.version.load(Acquire) != VERSION {
            return None;
        }
        let process = this_process();
        let slot = block.attach(process).or_else(|| {
            prune_readers(block);
            block.attach(process)
        })?;
        let event = unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, publish_event_name(pid, slot).as_ptr()) };
        if event == 0 {
            block.detach(slot);
            return None;
        }
        Some(Self { control, slot, event, game: pid, data: None })
    }
}

impl Publication for GamePublication {
    fn control(&self) -> &Control {
        unsafe { &*self.control.view.Value.cast::<Control>() }
    }

    fn data(&mut self, generation: u32) -> Option<Region> {
        if let Some((held, _, region)) = &self.data {
            if *held == generation {
                return Some(*region);
            }
        }
        let name = publish_data_name(self.game, generation);
        let view = open_view(&name, FILE_MAP_READ, 0)?;
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let queried = unsafe { VirtualQuery(view.view.Value, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if queried == 0 {
            return None;
        }
        let region = unsafe { Region::new(view.view.Value.cast(), info.RegionSize) };
        self.data = Some((generation, view, region));
        Some(region)
    }

    fn wait(&self, timeout: Duration) {
        let ms = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        unsafe { WaitForSingleObject(self.event, ms) };
    }

    fn slot(&self) -> usize {
        self.slot
    }
}

impl Drop for GamePublication {
    fn drop(&mut self) {
        self.control().detach(self.slot);
        unsafe { CloseHandle(self.event) };
    }
}
