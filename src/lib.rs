//! Agent sessions over ACP v1 and optional native Codex App Server connections.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod adapters;
mod application;
mod domain;
pub mod ports;

pub use application::open_session;
pub use domain::{Capabilities, Error, Method, OpenMode, OpenedSession};
