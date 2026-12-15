#!/usr/bin/env bash
# Builds the Debian/Ubuntu package: target/debian/SWftp-<version>-x64.deb (named like the
# Windows installer and the .rpm, with only the extension differing).
# Run on Linux (or in WSL) from anywhere in the project. Needs the build libraries listed
# in the README and cargo-deb (installed on first use with `cargo install cargo-deb`).
set -euo pipefail
cd "$(dirname "$0")/../.."

command -v cargo-deb >/dev/null || cargo install --locked cargo-deb
bash packaging/linux/render-icons.sh
version="$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)"
mkdir -p target/debian
rm -f target/debian/*.deb
cargo deb --output "target/debian/SWftp-$version-x64.deb" "$@"
