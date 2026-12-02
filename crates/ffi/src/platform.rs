//! The calls that reach a game. A session reaches the in-game DLL of its own process (`in_game`) and the game's process
//! from outside (`outside`); other systems run no game (`unsupported`).

#[cfg(windows)]
mod in_game;
#[cfg(windows)]
mod outside;
#[cfg(windows)]
mod overlay;
mod signals;
#[cfg(not(windows))]
mod unsupported;

#[cfg(windows)]
pub(crate) use in_game::*;
#[cfg(windows)]
pub(crate) use outside::*;
#[cfg(windows)]
pub(crate) use overlay::{input_capture, input_poll, polled_text, render_wait, serve_outside};
pub(crate) use signals::*;
#[cfg(not(windows))]
pub(crate) use unsupported::*;
