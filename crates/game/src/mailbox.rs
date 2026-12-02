//! The game's side of the request mailbox: the block it creates and runs requests from.

use std::mem::size_of;

pub(crate) use bwrapi_protocol::requests::*;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;

use bwrapi_protocol::mapping::create_view;
use bwrapi_protocol::names::requests_name as name;

/// The mapping lives as long as the game, so its handle stays open.
pub fn create() -> Option<&'static RequestsBlock> {
    let view = create_view(&name(unsafe { GetCurrentProcessId() }), size_of::<RequestsBlock>())?;
    let block = unsafe { &*view.view.Value.cast::<RequestsBlock>() };
    std::mem::forget(view);
    block.init();
    Some(block)
}
