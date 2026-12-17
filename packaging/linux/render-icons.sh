#!/usr/bin/env bash
# Renders the SWftp icon (drawn by code in src/icon.rs) as PNGs in the sizes the Linux
# packages install: target/linux-icons/<size>x<size>/swftp.png. Used by build-deb.sh and
# build-rpm.sh.
set -euo pipefail
cd "$(dirname "$0")/../.."

cargo build --quiet --release --locked --example write_logo_png
for s in 16 24 32 48 64 128 256; do
    mkdir -p "target/linux-icons/${s}x${s}"
    target/release/examples/write_logo_png "target/linux-icons/${s}x${s}/swftp.png" "$s" >/dev/null
done
