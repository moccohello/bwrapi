//! The producer side of the game's command lanes.

use std::mem::size_of;

use bwrapi_engine::command::{Refusal, UnitCommand};
use bwrapi_engine::CommandBasis;
use bwrapi_protocol::commands::{
    claim_lane, head_of, prune, publish_result, read_result, release_lane, try_push, CommandHead, CommandsBlock, Outcome, COMMANDS_VERSION,
};
use bwrapi_protocol::mapping::{open_view, View};
use bwrapi_protocol::names::commands_name;
use bwrapi_protocol::owner::{gone, this_process};
use bwrapi_protocol::Lookup;

/// What a submit does when its lane is full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhenFull {
    /// The calling thread just drained the lanes (the game thread inside a frame callback): push again.
    Retry,
    /// Nothing drains for the calling thread (the game thread outside a callback): the command ends `LaneFull`.
    Refuse,
    /// The game thread drains the lane: wait for it.
    Wait,
}

const PUSH_WAIT: std::time::Duration = std::time::Duration::from_millis(250);
const PUSH_POLL: std::time::Duration = std::time::Duration::from_micros(500);

fn push_waiting(block: &CommandsBlock, lane: usize, head: &CommandHead, text: &[u8]) -> bool {
    let deadline = std::time::Instant::now() + PUSH_WAIT;
    while !try_push(block, lane, head, text) {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(PUSH_POLL);
    }
    true
}

pub struct GameCommands {
    view: View,
    lane: std::cell::Cell<Option<usize>>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct NoLane;

impl GameCommands {
    /// `None` when the game has no commands block or its in-game DLL is of another build (see [`Self::other_build`]).
    pub fn open(pid: u32) -> Option<Self> {
        Self::map(pid).filter(|ring| ring.version() == COMMANDS_VERSION)
    }

    /// The game's commands block exists but its in-game DLL is of another build than this program.
    pub fn other_build(pid: u32) -> bool {
        Self::map(pid).is_some_and(|ring| ring.version() != COMMANDS_VERSION)
    }

    fn block(&self) -> &CommandsBlock {
        unsafe { &*self.view.view.Value.cast::<CommandsBlock>() }
    }

    fn version(&self) -> u32 {
        self.block().version.load(std::sync::atomic::Ordering::Acquire)
    }

    fn map(pid: u32) -> Option<Self> {
        use windows_sys::Win32::System::Memory::FILE_MAP_ALL_ACCESS;

        let name = commands_name(pid);
        Some(Self { view: open_view(&name, FILE_MAP_ALL_ACCESS, size_of::<CommandsBlock>())?, lane: std::cell::Cell::new(None) })
    }

    fn lane(&self) -> Result<usize, NoLane> {
        if let Some(lane) = self.lane.get() {
            return Ok(lane);
        }
        let block = self.block();
        let owner = this_process();
        let lane = claim_lane(block, owner)
            .or_else(|| {
                prune(block, gone);
                claim_lane(block, owner)
            })
            .ok_or(NoLane)?;
        self.lane.set(Some(lane));
        Ok(lane)
    }

    /// `when_full` says what the calling thread does with a full lane.
    pub fn submit(&self, basis: Option<CommandBasis>, command: &UnitCommand, when_full: impl FnOnce() -> WhenFull) -> Result<u64, NoLane> {
        use std::sync::atomic::Ordering;

        let lane = self.lane()?;
        let block = self.block();
        let id = block.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let head = match head_of(id, basis, command) {
            Ok(head) => head,
            Err(refusal) => {
                publish_result(block, id, Err(refusal), 0);
                return Ok(id);
            }
        };
        let text = command.text;
        let pushed = try_push(block, lane, &head, text)
            || match when_full() {
                WhenFull::Retry => try_push(block, lane, &head, text),
                WhenFull::Refuse => false,
                WhenFull::Wait => push_waiting(block, lane, &head, text),
            };
        if !pushed {
            publish_result(block, id, Err(Refusal::LaneFull), 0);
        }
        Ok(id)
    }

    pub fn match_serial(&self) -> u32 {
        self.block().match_serial.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn result(&self, id: u64) -> Lookup<Outcome> {
        read_result(self.block(), id)
    }
}

impl Drop for GameCommands {
    fn drop(&mut self) {
        if let Some(lane) = self.lane.get() {
            release_lane(self.block(), lane);
        }
    }
}
