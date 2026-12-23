//! Standard ACP v1 server descriptors. The host supplies trusted configuration.
//! Do not log descriptors: environment variables and headers may contain credentials.

use crate::Error;
use agent_client_protocol::v1::schema::McpCapabilities;
pub use agent_client_protocol::v1::schema::{
    EnvVariable, HttpHeader, McpServer, McpServerHttp, McpServerSse, McpServerStdio,
};
use http::{HeaderName, HeaderValue, Uri};
use std::collections::HashSet;

pub(super) fn name(server: &McpServer) -> Result<&str, Error> {
    match server {
        McpServer::Stdio(s) => Ok(&s.name),
        McpServer::Http(s) => Ok(&s.name),
        McpServer::Sse(s) => Ok(&s.name),
        _ => Err(Error::UnsupportedMcp),
    }
}

#[cfg(any(feature = "codex", feature = "stdio"))]
pub(super) fn valid_tool_name(t: &str) -> bool {
    !t.is_empty() && !t.contains(char::is_whitespace) && !t.contains(char::is_control) && t != "*"
}

#[cfg(any(feature = "codex", feature = "stdio"))]
pub(super) fn validate_rules(
    servers: &[McpServer],
    trusted: &HashSet<(String, String)>,
) -> Result<Vec<String>, Error> {
    let servers = servers
        .iter()
        .map(|s| name(s).map(str::to_owned))
        .collect::<Result<Vec<_>, _>>()?;
    if trusted
        .iter()
        .any(|(s, t)| !servers.contains(s) || !valid_tool_name(t))
    {
        return Err(Error::InvalidMcp);
    }
    Ok(servers)
}

pub(super) fn validate(servers: &[McpServer], caps: &McpCapabilities) -> Result<(), Error> {
    let mut names = HashSet::new();
    for server in servers {
        let id = name(server)?;
        if id.is_empty()
            || id.contains(char::is_whitespace)
            || id.contains(char::is_control)
            || !names.insert(id)
        {
            return Err(Error::InvalidMcp);
        }
        match server {
            McpServer::Stdio(s) => {
                let command = s.command.to_str().ok_or(Error::InvalidMcp)?;
                let mut keys = HashSet::new();
                if command.trim().is_empty()
                    || command.contains('\0')
                    || s.args.iter().any(|a| a.contains('\0'))
                    || s.env.iter().any(|e| {
                        e.name.trim().is_empty()
                            || e.name.contains(['=', '\0'])
                            || e.value.contains('\0')
                            || !keys.insert(&e.name)
                    })
                {
                    return Err(Error::InvalidMcp);
                }
            }
            McpServer::Http(s) if caps.http => endpoint(&s.url, &s.headers)?,
            McpServer::Sse(s) if caps.sse => endpoint(&s.url, &s.headers)?,
            _ => return Err(Error::UnsupportedMcp),
        }
    }
    Ok(())
}

fn endpoint(url: &str, headers: &[HttpHeader]) -> Result<(), Error> {
    let uri: Uri = url.parse().map_err(|_| Error::InvalidMcp)?;
    if !matches!(uri.scheme_str(), Some("http" | "https"))
        || uri.host().is_none_or(str::is_empty)
        || uri.authority().is_some_and(|a| a.as_str().contains('@'))
        || url.contains('#')
    {
        return Err(Error::InvalidMcp);
    }
    let mut names = HashSet::new();
    for header in headers {
        let name = HeaderName::from_bytes(header.name.as_bytes()).map_err(|_| Error::InvalidMcp)?;
        if !names.insert(name) || HeaderValue::from_str(&header.value).is_err() {
            return Err(Error::InvalidMcp);
        }
    }
    Ok(())
}

/// Explicit health check for a trusted local server. Does not enumerate or invoke tools.
/// Only handshake success is exposed to the host, never arbitrary server text.
#[cfg(feature = "runtimes")]
pub async fn probe_stdio(
    server: &McpServerStdio,
    cwd: &std::path::Path,
    environment: &std::collections::BTreeMap<String, String>,
) -> Result<(), Error> {
    use super::jsonl::Process;
    use serde_json::json;
    use tokio::time::{Duration, timeout};
    if !server.command.is_absolute() || !cwd.is_absolute() {
        return Err(Error::Configuration);
    }
    validate(&[McpServer::Stdio(server.clone())], &McpCapabilities::new())?;
    let args: Vec<_> = server.args.iter().map(String::as_str).collect();
    let env: Vec<_> = environment
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .chain(
            server
                .env
                .iter()
                .map(|e| (e.name.as_str(), e.value.as_str())),
        )
        .collect();
    let mut process = Process::spawn_with_env(&server.command, cwd, &args, &env)?;
    let handshake = timeout(Duration::from_secs(8), async {
        process
            .send(json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-06-18","capabilities":{},
                "clientInfo":{"name":"acp-client","version":env!("CARGO_PKG_VERSION")}}}))
            .await?;
        loop {
            let frame = process.read().await?;
            if frame["jsonrpc"] != "2.0" {
                return Err(Error::InvalidResponse);
            }
            if frame["method"].is_string() && frame.get("id").is_none() {
                continue;
            }
            let result = &frame["result"];
            if frame["id"] != 1
                || frame.get("error").is_some()
                || !result["capabilities"].is_object()
                || !result["serverInfo"]["name"].is_string()
                || !result["serverInfo"]["version"].is_string()
                || !matches!(
                    result["protocolVersion"].as_str(),
                    Some("2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25")
                )
            {
                return Err(Error::InvalidResponse);
            }
            return process
                .send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
                .await;
        }
    })
    .await;
    let _ = process.close().await;
    handshake.map_err(|_| Error::TimedOut)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_malformed_and_ambiguous_endpoint_configuration() {
        for url in [
            "relative",
            "ftp://example.test",
            "https://token@example.test/mcp",
            "https://example.test/#fragment",
        ] {
            assert_eq!(endpoint(url, &[]), Err(Error::InvalidMcp));
        }
        for headers in [
            vec![HttpHeader::new("bad key", "test")],
            vec![HttpHeader::new("X-Value", "test\r\nAnother: invalid")],
            vec![
                HttpHeader::new("X-Key", "one"),
                HttpHeader::new("x-key", "two"),
            ],
        ] {
            assert_eq!(
                endpoint("https://example.test/mcp", &headers),
                Err(Error::InvalidMcp)
            );
        }
    }
}
