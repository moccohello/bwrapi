//! The poster side of the game's request mailbox.

use std::mem::size_of;

use bwrapi_protocol::mapping::{open_view, View};
use bwrapi_protocol::names::requests_name as name;
use bwrapi_protocol::owner::{gone, this_process};
use bwrapi_protocol::requests::{Request, RequestsBlock, REQUESTS_VERSION};
use windows_sys::Win32::System::Memory::FILE_MAP_ALL_ACCESS;

pub struct Mailbox {
    _view: View,
    block: *const RequestsBlock,
    lane: std::cell::Cell<Option<usize>>,
}

// The block is shared memory reached only through its atomics and the lane this handle holds.
unsafe impl Send for Mailbox {}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    Busy,
    NoLane,
}

impl Mailbox {
    /// `None` when the game has no mailbox or its in-game DLL is of another build (see [`Self::other_build`]).
    pub fn open(pid: u32) -> Option<Self> {
        Self::map(pid).filter(|mailbox| mailbox.version() == REQUESTS_VERSION)
    }

    /// The game's mailbox exists but its in-game DLL is of another build than this program.
    pub fn other_build(pid: u32) -> bool {
        Self::map(pid).is_some_and(|mailbox| mailbox.version() != REQUESTS_VERSION)
    }

    fn version(&self) -> u32 {
        self.block().version.load(std::sync::atomic::Ordering::Acquire)
    }

    fn map(pid: u32) -> Option<Self> {
        let view = open_view(&name(pid), FILE_MAP_ALL_ACCESS, size_of::<RequestsBlock>())?;
        let block = view.view.Value.cast::<RequestsBlock>().cast_const();
        Some(Self { _view: view, block, lane: std::cell::Cell::new(None) })
    }

    pub fn block(&self) -> &RequestsBlock {
        unsafe { &*self.block }
    }

    pub fn post(&self, request: &Request) -> Result<u64, Refused> {
        let block = self.block();
        let lane = match self.lane.get() {
            Some(lane) => lane,
            None => {
                let owner = this_process();
                let lane = block
                    .claim(owner)
                    .or_else(|| {
                        block.prune(gone);
                        block.claim(owner)
                    })
                    .ok_or(Refused::NoLane)?;
                self.lane.set(Some(lane));
                lane
            }
        };
        block.post(lane, request).ok_or(Refused::Busy)
    }
}

impl Drop for Mailbox {
    fn drop(&mut self) {
        if let Some(lane) = self.lane.get() {
            self.block().release(lane);
        }
    }
}
