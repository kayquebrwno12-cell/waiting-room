#!/usr/bin/env bash
set -e
cd "$(dirname "$0")"
command -v cargo >/dev/null || { echo "Instale o Rust: https://rustup.rs"; exit 1; }
command -v cmake >/dev/null || { echo "Instale o cmake (sudo apt install cmake)"; exit 1; }
cargo build --release
echo; echo "Pronto: target/release/waiting-room"
