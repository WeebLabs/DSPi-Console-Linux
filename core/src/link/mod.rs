//! DSPi Link: the protocol that lets other DSPi Consoles and apps reach a
//! board through this one (spec `third_party/dspi-link/spec`, version 1.3).
//!
//! - [`frames`], [`messages`], [`status`], [`policy`]: the wire protocol, a
//!   port of the macOS Console's `LinkFrames`, `LinkMessages`, `LinkStatus`
//!   and `LinkPolicy`.
//! - [`hub`]: the hub core (device registry, command router, polls,
//!   notification relay, snapshot cache, locks, auth), with no sockets and no
//!   async runtime; a server drives it.

pub mod frames;
pub mod hub;
pub mod messages;
pub mod policy;
pub mod status;

#[cfg(test)]
mod fixture_tests;

pub use frames::{CmdRequest, CmdResponse, Direction, Frame, FrameError, FrameErrorKind, SessionId};
pub use messages::Message;
pub use policy::{CommandClass, Policy, Role};
pub use status::LinkStatus;
