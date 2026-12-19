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
/// Shared pagination checks for native summaries and full ACP session metadata.
pub(super) fn validate_page<'a>(
    mut entries: impl Iterator<Item = &'a str>,
    next: Option<&str>,
    cursor: Option<&str>,
) -> Result<(), Error> {
    let mut ids = HashSet::new();
    if next.is_some_and(|s| s.trim().is_empty() || Some(s) == cursor)
        || entries.any(|id| id.trim().is_empty() || !ids.insert(id))
    {
        return Err(Error::InvalidResponse);
    }
    Ok(())
}

/// Only mutate an archived ID after a matching workspace-filtered listing.
#[cfg(feature = "codex")]
pub(super) async fn require_archived(
    mut page: impl AsyncFnMut(Option<String>) -> Result<(bool, Option<String>), Error>,
) -> Result<(), Error> {
    let mut cursor = None;
    let mut seen = HashSet::new();
    loop {
        let (found, next) = page(cursor).await?;
        if found {
            return Ok(());
        }
        let next = next.ok_or(Error::ResourceNotFound)?;
        if !seen.insert(next.clone()) {
            return Err(Error::InvalidResponse);
        }
        cursor = Some(next);
    }
}
