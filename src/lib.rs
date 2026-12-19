//! ACP session setup on host connections and supervised text turns with the `stdio` feature.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod adapters;
mod application;
mod domain;
pub mod ports;

pub use application::open_session;
pub use domain::{Capabilities, Error, Method, OpenMode, OpenedSession};
