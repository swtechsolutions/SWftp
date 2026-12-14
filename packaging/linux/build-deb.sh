#!/usr/bin/env bash
# Builds the Debian/Ubuntu package: target/debian/swftp_<version>-1_<arch>.deb
# Run on Linux (or in WSL) from anywhere in the project. Needs the build libraries listed
# in the README and cargo-deb (installed on first use with `cargo install cargo-deb`).
set -euo pipefail
cd "$(dirname "$0")/../.."

command -v cargo-deb >/dev/null || cargo install --locked cargo-deb

# The icon is drawn by code (src/icon.rs); render it in the sizes the package installs.
cargo build --quiet --release --example write_logo_png
for s in 16 24 32 48 64 128 256; do
    mkdir -p "target/deb-icons/${s}x${s}"
    target/release/examples/write_logo_png "target/deb-icons/${s}x${s}/swftp.png" "$s" >/dev/null
done

cargo deb "$@"
