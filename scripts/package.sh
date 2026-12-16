#!/bin/bash
# Buat versi portable + installer dari binary yang sudah di-build.
# Pakai: scripts/package.sh <os_name> <target>
#   contoh: scripts/package.sh Windows-x86_64 x86_64-pc-windows-msvc
set -euo pipefail

os_name=${1:?"os_name belum diisi"}
target=${2:?"target belum diisi"}

ext=""
case "$os_name" in
    Linux-*)
        formats='"deb", "appimage"'
        icons='"package/windows_icons/icon_16x16.png", "package/windows_icons/icon_32x32.png", "package/windows_icons/icon_48x48.png", "package/windows_icons/icon_256x256.png"'
        extra=""
        ;;
    Windows-*)
        ext=".exe"
        formats='"nsis"'
        icons='"package/windows.ico"'
        extra=""
        ;;
    MacOS-*)
        formats='"dmg"'
        icons='"package/mac.icns"'
        extra=', "macos": {"entitlements": "package/mac/entitlements.plist", "infoPlistPath": "package/mac/Info.plist"}'
        ;;
    *)
        echo "OS tidak dikenal: $os_name" >&2
        exit 1
        ;;
esac

version=$(sed -n '/^\[workspace\.package\]/,/^\[workspace\.dependencies\]/s/^version = "\(.*\)"/\1/p' Cargo.toml | tr -d '\r')
[[ -n "$version" ]] || { echo "Versi tidak ketemu di Cargo.toml" >&2; exit 1; }

rm -rf dist target/package
mkdir -p dist target/package

binary="target/package/PandoraLauncher$ext"
cp "target/$target/release/pandora_launcher$ext" "$binary"
strip "$binary"
cp "$binary" "dist/PandoraLauncher-$os_name-Portable$ext"

cargo packager --config '{
  "name": "pandora-launcher",
  "productName": "Pandora Launcher",
  "version": "'"$version"'",
  "identifier": "com.moulberry.pandoralauncher",
  "authors": ["Moulberry"],
  "resources": [],
  "outDir": "target/package",
  "binariesDir": "target/package",
  "binaries": [{ "path": "PandoraLauncher'"$ext"'", "main": true }],
  "formats": ['"$formats"'],
  "icons": ['"$icons"']'"$extra"'
}'

case "$os_name" in
    Linux-*)
        cp target/package/*.AppImage "dist/PandoraLauncher-$os_name.AppImage"
        cp target/package/*.deb "dist/PandoraLauncher-$os_name.deb"
        ;;
    Windows-*)
        cp target/package/*-setup.exe "dist/PandoraLauncher-$os_name-Setup.exe"
        ;;
    MacOS-*)
        cp target/package/*.dmg "dist/PandoraLauncher-$os_name.dmg"
        ;;
esac

ls -lh dist
