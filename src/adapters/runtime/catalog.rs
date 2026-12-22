use std::path::PathBuf;

/// Only a host-selected dialect can reinterpret standard text as a provider notice.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// No vendor-specific transformations.
    #[default]
    Standard,
    /// OpenCode retry, compaction and shell metadata.
    OpenCode,
    /// Cursor billing and question fallback.
    Cursor,
    /// GitHub Copilot shell completion records.
    Copilot,
    /// Antigravity quota, interaction and shell metadata.
    Antigravity,
    /// DeepSeek Shell authentication failures.
    DeepSeek,
}

/// Protocol exposed directly by a local CLI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    /// Standard ACP v1 over stdio.
    Acp,
    /// Codex App Server.
    Codex,
    /// Claude Code stream-json.
    Claude,
    /// Pi JSONL RPC.
    Pi,
}

/// A launch recipe. Discovery never installs a package or reads credentials.
#[derive(Debug)]
#[non_exhaustive]
pub struct Runtime {
    /// Canonical runtime ID.
    pub id: &'static str,
    /// Alternative names, distinct from executable names.
    pub aliases: &'static [&'static str],
    /// Local executable. None requires the host to select an explicit path.
    pub program: Option<&'static str>,
    /// Transport to use with this program.
    pub protocol: Protocol,
    /// Vendor rules for this ACP CLI. Direct native protocols do not use ACP dialects.
    pub dialect: Option<Dialect>,
    /// Fixed ACP arguments. Native transports own their arguments.
    pub acp_args: &'static [&'static str],
}

const fn acp(
    id: &'static str,
    program: Option<&'static str>,
    args: &'static [&'static str],
    dialect: Dialect,
) -> Runtime {
    Runtime {
        id,
        program,
        acp_args: args,
        dialect: Some(dialect),
        protocol: Protocol::Acp,
        aliases: &[],
    }
}

const fn native(
    id: &'static str,
    program: &'static str,
    protocol: Protocol,
    aliases: &'static [&'static str],
) -> Runtime {
    Runtime {
        id,
        program: Some(program),
        acp_args: &[],
        dialect: None,
        protocol,
        aliases,
    }
}

/// Direct CLI protocols only. Never launch a package runner or a protocol bridge.
pub static BUILTINS: &[Runtime] = &[
    native(
        "codex-native",
        "codex",
        Protocol::Codex,
        &["codex", "codex-app-server"],
    ),
    native(
        "claude-native",
        "claude",
        Protocol::Claude,
        &["claude", "claude-stream-json"],
    ),
    native("pi-native", "pi", Protocol::Pi, &["pi"]),
    Runtime {
        aliases: &["agy"],
        ..acp(
            "antigravity-cli",
            Some("agy"),
            &["acp"],
            Dialect::Antigravity,
        )
    },
    acp(
        "copilot",
        Some("copilot"),
        &["--acp", "--stdio"],
        Dialect::Copilot,
    ),
    // V1 and V2 both expose "opencode acp". The selected executable determines the version.
    acp("opencode", Some("opencode"), &["acp"], Dialect::OpenCode),
    Runtime {
        aliases: &["cursor"],
        ..acp("cursor-cli", Some("agent"), &["acp"], Dialect::Cursor)
    },
    acp(
        "deepseek",
        Some("dsh"),
        &["--profile", "acp"],
        Dialect::DeepSeek,
    ),
];

/// Compatibility recipes for hosts with existing standard ACP profiles.
/// Never part of built-in discovery or alias resolution. In particular an
/// existing ACP conversation must not be reopened with native Claude.
pub static LEGACY_ACP: &[Runtime] = &[
    acp("gemini", Some("gemini"), &["--acp"], Dialect::Standard),
    acp(
        "claude-acp",
        Some("claude-agent-acp"),
        &[],
        Dialect::Standard,
    ),
];

/// Resolve a known ID or alias. Unknown IDs are never interpreted as commands.
pub fn lookup(id: &str) -> Option<&'static Runtime> {
    let id = id.trim();
    BUILTINS
        .iter()
        .find(|r| r.id == id || r.aliases.contains(&id))
}

impl Runtime {
    /// Define a standard ACP CLI recipe in static storage. No vendor dialect or auto-install.
    pub const fn standard_acp(id: &'static str, args: &'static [&'static str]) -> Self {
        acp(id, None, args, Dialect::Standard)
    }
    /// Find a candidate only. The host still needs to verify its identity and dependencies.
    pub fn discover(&self) -> Option<PathBuf> {
        super::find_program(self.program?)
    }

    /// Configure a preinstalled ACP executable, retaining access to all stdio options.
    #[cfg(feature = "stdio")]
    pub fn acp_config(
        &self,
        program: &std::path::Path,
    ) -> Result<crate::adapters::stdio::AcpAgentConfig, crate::Error> {
        if self.protocol != Protocol::Acp || !program.is_absolute() {
            return Err(crate::Error::Configuration);
        }
        Ok(
            crate::adapters::stdio::AcpAgentConfig::new(program)
                .args(self.acp_args.iter().copied()),
        )
    }
}
