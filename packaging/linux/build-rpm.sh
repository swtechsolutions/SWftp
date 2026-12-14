#!/usr/bin/env bash
# Builds the RPM package (Fedora, RHEL, Rocky, AlmaLinux, openSUSE):
# target/generate-rpm/swftp-<version>-1.x86_64.rpm
# Run on Linux (or in WSL) from anywhere in the project. Needs the build libraries listed
# in the README and cargo-generate-rpm (installed on first use).
set -euo pipefail
cd "$(dirname "$0")/../.."

command -v cargo-generate-rpm >/dev/null || cargo install --locked cargo-generate-rpm
cargo build --release
bash packaging/linux/render-icons.sh
cargo generate-rpm "$@"
