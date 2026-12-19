//! Workspace-scoped session discovery, without opening an empty conversation.
use crate::Error;
use std::{collections::HashSet, path::Path};

/// A session the provider lists in this workspace. Titles can be sensitive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    /// Persistent identifier. Use RestoreOnly to resume it.
    pub id: String,
    /// Provider-supplied title, without history or preview text.
    pub title: Option<String>,
}
/// One page, with an opaque continuation scoped to this query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPage {
    /// Entries in provider order.
    pub sessions: Vec<SessionSummary>,
    /// Pass back unchanged with the same provider, workspace and archive filter.
    pub next_cursor: Option<String>,
}
// Invalid request, unsupported method and invalid parameters are explicit rejections.
// A timeout or internal error leaves the result of a destructive operation unknown.
pub(super) fn refused<T>(result: &Result<T, Error>) -> bool {
    matches!(
        result,
        Err(Error::MethodNotFound | Error::Rpc(-32600 | -32602))
    )
}

pub(super) fn validate(cwd: &Path, cursor: Option<&str>) -> Result<(), Error> {
    if !cwd.is_absolute() {
        return Err(Error::RelativeDirectory);
    }
    if cursor.is_some_and(|s| s.trim().is_empty()) {
        return Err(Error::Configuration);
    }
    Ok(())
}
impl SessionPage {
    pub(super) fn checked(self, cursor: Option<&str>) -> Result<Self, Error> {
        let mut ids = HashSet::new();
        if self
            .next_cursor
            .as_deref()
            .is_some_and(|s| s.trim().is_empty() || Some(s) == cursor)
            || self
                .sessions
                .iter()
                .any(|s| s.id.trim().is_empty() || !ids.insert(&s.id))
        {
            return Err(Error::InvalidResponse);
        }
        Ok(self)
    }
}
