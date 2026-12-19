use crate::ports::{Request, SessionBackend};
use crate::{Error, Method, OpenMode, OpenedSession};
use std::path::Path;

/// Open one session. A failed restore may fall through only on a definitive
/// unsupported method or missing resource. Never retry a creation implicitly.
///
/// The host should put a deadline around the whole connection scope. If that
/// deadline expires, the outcome of a sent creation request is unknown.
pub async fn open_session(
    backend: &mut impl SessionBackend,
    cwd: &Path,
    mode: OpenMode<'_>,
) -> Result<OpenedSession, Error> {
    if !cwd.is_absolute() {
        return Err(Error::RelativeDirectory);
    }

    if let OpenMode::RestoreOnly(id) | OpenMode::RestoreOrCreate(id) = mode {
        let id = id.trim();
        if id.is_empty() {
            return Err(Error::EmptySessionId);
        }
        let caps = backend.capabilities();
        let mut last = Error::RestoreUnsupported;
        for (enabled, request, method) in [
            (caps.resume, Request::Resume(id), Method::Resume),
            (caps.load, Request::Load(id), Method::Load),
        ] {
            if !enabled {
                continue;
            }
            match backend.execute(cwd, request).await {
                Ok(actual) if actual == id => return Ok(OpenedSession { id: actual, method }),
                Ok(_) => return Err(Error::SessionMismatch),
                Err(e @ (Error::MethodNotFound | Error::ResourceNotFound)) => last = e,
                Err(e) => return Err(e),
            }
        }
        if matches!(mode, OpenMode::RestoreOnly(_)) {
            return Err(last);
        }
    }

    let id = backend.execute(cwd, Request::New).await?;
    if id.trim().is_empty() {
        return Err(Error::EmptySessionId);
    }
    Ok(OpenedSession {
        id,
        method: Method::New,
    })
}
