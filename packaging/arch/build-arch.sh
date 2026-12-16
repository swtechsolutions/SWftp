#!/usr/bin/env bash
# Builds the Arch Linux package from a .deb made by packaging/linux/build-deb.sh:
#   bash packaging/arch/build-arch.sh path/to/SWftp-<version>-x64.deb
# Writes target/arch/SWftp-<version>-x64.pkg.tar.zst (named like the other downloads) and the
# filled-in PKGBUILD and .SRCINFO beside it, ready for the AUR.
# Run on Arch as a normal user (makepkg refuses root), with base-devel and pacman-contrib.
set -euo pipefail
deb="$(realpath "$1")"
cd "$(dirname "$0")/../.."

version="$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)"
case "$(basename "$deb")" in
  "SWftp-$version-x64.deb") ;;
  *) echo "Expected SWftp-$version-x64.deb (the version in Cargo.toml), got $(basename "$deb")" >&2; exit 1 ;;
esac

out=target/arch
rm -rf "$out"
mkdir -p "$out"
sed "s/^pkgver=.*/pkgver=$version/" packaging/arch/PKGBUILD > "$out/PKGBUILD"
# makepkg uses a source file that's already beside the PKGBUILD instead of downloading it.
cp "$deb" "$out/"
cd "$out"
updpkgsums
makepkg --printsrcinfo > .SRCINFO
# --nodeps: nothing is compiled, so the run-time dependencies aren't needed to build.
makepkg --force --nodeps --cleanbuild
mv swftp-bin-"$version"-*-x86_64.pkg.tar.zst "SWftp-$version-x64.pkg.tar.zst"
ls -l "SWftp-$version-x64.pkg.tar.zst"
