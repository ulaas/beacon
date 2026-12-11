#!/usr/bin/env bash
# Build Beacon for Apple silicon and package it. Writes into dist/:
#
#   beacon-<v>-macos-arm64.dmg      Beacon.app beside a link to Applications:
#                                   open it and drag Beacon across
#   beacon-<v>-macos-arm64.tar.gz   Beacon.app alone, which Beacon's own
#                                   updater installs
#   SHA256SUMS-macos.txt            the SHA-256 of each, which the updater checks
#
# The app is signed ad hoc unless MACOS_SIGN_IDENTITY names a Developer ID
# Application identity in the keychain. With that, MACOS_NOTARY_PROFILE (a
# profile saved with `xcrun notarytool store-credentials`) also has Apple
# notarize the app and the disk image, and staples the ticket to each, so
# Gatekeeper opens them without asking even offline. An ad hoc signed app
# is not notarized: the first time, open it with Control-click > Open.
#
# Options: --skip-build (package target/aarch64-apple-darwin/release/beacon).
# Needs Xcode's command line tools: sips, iconutil, codesign, hdiutil.
# Works with macOS's own bash 3.2.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

build=1
for arg in "$@"; do
    case "$arg" in
        --skip-build) build=0 ;;
        *) echo "package-macos.sh: unknown option $arg" >&2; exit 2 ;;
    esac
done

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)"
[ -n "$version" ] || { echo "no version in Cargo.toml" >&2; exit 1; }
target=aarch64-apple-darwin
if [ "$build" = 1 ]; then
    MACOSX_DEPLOYMENT_TARGET=11.0 cargo build --release --locked -p beacon-app --target "$target"
fi
exe="target/$target/release/beacon"
[ -x "$exe" ] || { echo "no $exe" >&2; exit 1; }

dist="$root/dist"
mkdir -p "$dist"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

app="$work/Beacon.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$exe" "$app/Contents/MacOS/beacon"
sed "s/@VERSION@/$version/g" installer/macos/Info.plist > "$app/Contents/Info.plist"
cp LICENSE THIRD-PARTY-NOTICES.md config.example.toml "$app/Contents/Resources/"

# The icon, at every size macOS asks for.
set_dir="$work/Beacon.iconset"
mkdir -p "$set_dir"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" assets/icon/beacon-1024.png --out "$set_dir/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "$double" "$double" assets/icon/beacon-1024.png --out "$set_dir/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$set_dir" -o "$app/Contents/Resources/Beacon.icns"

identity="${MACOS_SIGN_IDENTITY:--}"
if [ "$identity" = "-" ]; then
    codesign --force --sign - "$app"
else
    codesign --force --options runtime --timestamp --sign "$identity" "$app"
fi
codesign --verify --strict "$app"

notarize() {
    xcrun notarytool submit "$1" --keychain-profile "$MACOS_NOTARY_PROFILE" --wait --timeout 30m
}
notary="${MACOS_NOTARY_PROFILE:-}"
if [ -n "$notary" ] && [ "$identity" = "-" ]; then
    echo "MACOS_NOTARY_PROFILE needs MACOS_SIGN_IDENTITY: an ad hoc signed app cannot be notarized" >&2
    exit 1
fi
# The app itself, so that the copy in the tarball, which the updater
# installs, carries its ticket too.
if [ -n "$notary" ]; then
    ditto -c -k --keepParent "$app" "$work/Beacon.zip"
    notarize "$work/Beacon.zip"
    xcrun stapler staple "$app"
fi

base="beacon-$version-macos-arm64"
tar -C "$work" -czf "$dist/$base.tar.gz" Beacon.app

image="$work/image"
mkdir -p "$image"
cp -R "$app" "$image/"
ln -s /Applications "$image/Applications"
rm -f "$dist/$base.dmg"
hdiutil create -volname "Beacon $version" -srcfolder "$image" -fs HFS+ -format UDZO -ov "$dist/$base.dmg" >/dev/null
if [ "$identity" != "-" ]; then
    codesign --force --timestamp --sign "$identity" "$dist/$base.dmg"
fi
if [ -n "$notary" ]; then
    notarize "$dist/$base.dmg"
    xcrun stapler staple "$dist/$base.dmg"
fi

(cd "$dist" && shasum -a 256 "$base.dmg" "$base.tar.gz" > SHA256SUMS-macos.txt)
cat "$dist/SHA256SUMS-macos.txt"
