//! Agent client session setup. The host owns the connection and its deadline.
//! See the in-process example for a complete ACP v1 exchange.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod adapters;
mod application;
mod domain;
pub mod ports;

pub use application::open_session;
pub use domain::{Capabilities, Error, Method, OpenMode, OpenedSession};
