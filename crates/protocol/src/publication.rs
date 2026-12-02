//! The reader slots of the game's frame publication.

use bwrapi_engine::publish::Control;
use std::sync::atomic::Ordering::Release;

/// Frees the slots of readers whose process is gone, which would keep the game copying.
pub fn prune_readers(control: &Control) {
    for reader in &control.readers {
        if crate::owner::reclaim(&reader.owner, crate::owner::gone) {
            control.change.fetch_add(1, Release);
        }
    }
}
