"""Run the optional Rust consumer test against a trusted TurnForge source checkout."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

if len(sys.argv) != 2:
    sys.exit("Usage: python3 scripts/check-downstream.py PATH_TO_TURNFORGE")

root = Path(__file__).resolve().parents[1]
turnforge = Path(sys.argv[1]).resolve(strict=True)
agent = (turnforge / "tests/fixtures/agent.mjs").resolve(strict=True)

# Keep downstream source paths and dependency resolution out of the shipped crate.
with tempfile.TemporaryDirectory(prefix="acp-interop-") as tmp:
    manifest = Path(tmp) / "Cargo.toml"
    manifest.write_text(f"""
[package]
name = "acp-consumer-test"
version = "0.0.0"
edition = "2024"
publish = false

[[test]]
name = "downstream"
path = {json.dumps(str(root / 'scripts/downstream.rs'))}

[[bin]]
name = "policy-peer"
path = {json.dumps(str(root / 'tests/fixtures/agent.rs'))}

[[bin]]
name = "native-peer"
path = {json.dumps(str(root / 'tests/fixtures/codex.rs'))}

[dependencies]
serde_json = "1"

[dev-dependencies]
acp-client = {{ path = {json.dumps(str(root))}, features = ["stdio", "codex"] }}
turnforge = {{ path = {json.dumps(str(turnforge))}, version = "=0.1.4" }}
agentpools = "=0.2.0"
tokio = {{ version = "1", features = ["rt", "sync", "time", "macros"] }}
tempfile = "3"
""", encoding="utf-8")
    subprocess.run(
        ["cargo", "test", "--offline", "--manifest-path", str(manifest),
         "--target-dir", str(root / "target/downstream"), "--test", "downstream"],
        env={**os.environ, "TURNFORGE_TEST_AGENT": str(agent)}, check=True,
    )
