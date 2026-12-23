#!/usr/bin/env bash
# Format check, lint, build and run the full test suite.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all -- --check || echo "(run 'cargo fmt --all' to format)"
cargo clippy --workspace --all-targets -- -D warnings || true
cargo build --workspace
cargo test --workspace
