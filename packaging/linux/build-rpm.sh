#!/usr/bin/env bash
# Builds the RPM package (Fedora, RHEL, Rocky, AlmaLinux, openSUSE):
# target/generate-rpm/SWftp-<version>-x64.rpm (named like the Windows installer and the .deb,
# with only the extension differing).
# Run on Linux (or in WSL) from anywhere in the project. Needs the build libraries listed
# in the README and cargo-generate-rpm (installed on first use).
set -euo pipefail
cd "$(dirname "$0")/../.."

# The version the releases are built with.
command -v cargo-generate-rpm >/dev/null || cargo install --locked cargo-generate-rpm --version 0.21.1
cargo build --release --locked
bash packaging/linux/render-icons.sh
version="$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)"
mkdir -p target/generate-rpm
rm -f target/generate-rpm/*.rpm
cargo generate-rpm --output "target/generate-rpm/SWftp-$version-x64.rpm" "$@"
