//! Runtime extension point. Implementations issue exactly one operation per call.

use crate::{Capabilities, Error};
use std::path::Path;

/// Single request to a runtime. Only restoration carries an identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request<'a> {
    /// Create a session.
    New,
    /// Resume the given session.
    Resume(&'a str),
    /// Load the given session.
    Load(&'a str),
}

/// An initialized agent connection. Its owner controls teardown and deadlines.
pub trait SessionBackend {
    /// Return the capabilities of this connection, not a global runtime preset.
    fn capabilities(&self) -> Capabilities;

    /// Send one request and return its effective session ID. Do not retry here.
    fn execute(
        &mut self,
        cwd: &Path,
        request: Request<'_>,
    ) -> impl Future<Output = Result<String, Error>> + Send;
}
