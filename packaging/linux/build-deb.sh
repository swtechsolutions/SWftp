#!/usr/bin/env bash
# Builds the Debian/Ubuntu package: target/debian/swftp_<version>-1_<arch>.deb
# Run on Linux (or in WSL) from anywhere in the project. Needs the build libraries listed
# in the README and cargo-deb (installed on first use with `cargo install cargo-deb`).
set -euo pipefail
cd "$(dirname "$0")/../.."

command -v cargo-deb >/dev/null || cargo install --locked cargo-deb
bash packaging/linux/render-icons.sh
cargo deb "$@"
