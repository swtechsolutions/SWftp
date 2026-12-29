#!/usr/bin/env bash
# Builds the macOS download: a universal (Apple Silicon + Intel) SWftp.app, ad-hoc signed,
# in target/macos/SWftp-<version>-mac.dmg next to an Applications shortcut. Runs on macOS
# with Xcode's command-line tools and both Rust targets:
#   rustup target add aarch64-apple-darwin x86_64-apple-darwin
# The app isn't signed by Apple, so macOS asks the user to allow it the first time
# (System Settings > Privacy & Security > Open Anyway).
set -euo pipefail
cd "$(dirname "$0")/../.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[ -n "$version" ] || { echo "no version in Cargo.toml" >&2; exit 1; }
export MACOSX_DEPLOYMENT_TARGET=12.0

out=target/macos
app="$out/SWftp.app"
dmg="$out/SWftp-$version-mac.dmg"
rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

# Both architectures, joined into one program each.
for t in aarch64-apple-darwin x86_64-apple-darwin; do
    cargo build --release --locked --bins --target "$t"
done
for bin in swftp swftp-cli; do
    lipo -create -output "$app/Contents/MacOS/$bin" \
        "target/aarch64-apple-darwin/release/$bin" "target/x86_64-apple-darwin/release/$bin"
done

# The icon, drawn by src/icon.rs, in the sizes an .icns holds.
cargo build --quiet --release --locked --example write_logo_png
iconset="$out/swftp.iconset"
mkdir -p "$iconset"
png() { target/release/examples/write_logo_png "$iconset/$1" "$2" >/dev/null; }
for s in 16 32 128 256 512; do
    png "icon_${s}x${s}.png" "$s"
    png "icon_${s}x${s}@2x.png" $((s * 2))
done
iconutil -c icns -o "$app/Contents/Resources/swftp.icns" "$iconset"

sed "s/@VERSION@/$version/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"
cp LICENSE THIRD-PARTY-NOTICES.txt "$app/Contents/Resources/"

# Ad-hoc signature: Apple Silicon won't run unsigned programs at all.
codesign --force --deep -s - "$app"

# Checks: stop here rather than ship a broken app.
for bin in swftp swftp-cli; do
    archs=$(lipo -archs "$app/Contents/MacOS/$bin")
    [[ "$archs" == *x86_64* && "$archs" == *arm64* ]] || { echo "$bin is not universal: $archs" >&2; exit 1; }
    minos=$(vtool -show-build "$app/Contents/MacOS/$bin" | awk '/minos/ {print $2}' | sort -u)
    [ "$minos" = "12.0" ] || { echo "$bin needs macOS $minos, not 12.0" >&2; exit 1; }
done
codesign --verify --deep --strict "$app"
# Run the half of the app this Mac can run, so every build has at least one half tried.
"$app/Contents/MacOS/swftp-cli" --help >/dev/null
[ "$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")" = "$version" ] \
    || { echo "Info.plist version is not $version" >&2; exit 1; }

# The disk image: the app and a shortcut to Applications to drag it onto.
stage="$out/dmg"
mkdir -p "$stage"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
# hdiutil sometimes fails with "Resource busy" right after the files are copied (Spotlight or
# another process still has them open); a short wait and another try is enough.
for try in 1 2 3 4 5; do
  if hdiutil create -volname SWftp -srcfolder "$stage" -format UDZO -ov "$dmg"; then
    break
  elif [ "$try" = 5 ]; then
    echo "hdiutil create failed 5 times" >&2
    exit 1
  fi
  echo "hdiutil create failed; trying again in $((try * 5)) seconds" >&2
  sleep $((try * 5))
done
shasum -a 256 "$dmg"
