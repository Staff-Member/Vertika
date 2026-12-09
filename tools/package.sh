#!/bin/sh
# Builds the Windows release and packs it two ways, into dist/:
#   Vertika-<version>-setup.exe     installer (per user, no admin rights)
#   Vertika-<version>-portable.zip  unzip anywhere; keeps its data in .\data
# Needs the x86_64-pc-windows-gnu target, mingw-w64, makensis and zip.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cargo build --release --target x86_64-pc-windows-gnu
exe=target/x86_64-pc-windows-gnu/release/vertika.exe
mkdir -p dist
makensis -V2 -DVERSION="$version" -DEXE="$PWD/$exe" -DOUT="$PWD/dist/Vertika-$version-setup.exe" installer/vertika.nsi
tmp=$(mktemp -d)
mkdir "$tmp/Vertika"
cp "$exe" README.md "$tmp/Vertika/"
printf '%s\r\n' \
    "This file makes Vertika portable: the library, covers, downloads, cache" \
    "and settings are kept in the data folder next to vertika.exe." \
    "Delete it to use the normal app data folder (%APPDATA%\\vertika) instead." \
    > "$tmp/Vertika/portable.txt"
rm -f "dist/Vertika-$version-portable.zip"
(cd "$tmp" && zip -qr9 "$OLDPWD/dist/Vertika-$version-portable.zip" Vertika)
rm -rf "$tmp"
ls -l dist
