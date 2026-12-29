#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

echo "=== Running Cliply V1 synthetic perf & memory verification (release) ==="
cargo test --release --locked --test memory_and_perf_bench -- --ignored --nocapture
