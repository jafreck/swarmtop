#!/usr/bin/env bash
set -euo pipefail

target="${1:?Pass aarch64-apple-darwin or x86_64-apple-darwin}"
case "$target" in
  aarch64-apple-darwin|x86_64-apple-darwin) ;;
  *) printf 'Unsupported macOS target: %s\n' "$target" >&2; exit 1 ;;
esac

cargo build --profile dist --locked --target "$target"
name="swarmtop-$target"
stage="target/macos-package/$name"
mkdir -p "$stage" target/macos-upload
cp "${CARGO_TARGET_DIR:-target}/$target/dist/swarmtop" "$stage/"
cp README.md LICENSE-MIT LICENSE-APACHE "$stage/"
tar -cJf "target/macos-upload/$name.tar.xz" -C target/macos-package "$name"
(
  cd target/macos-upload
  shasum -a 256 "$name.tar.xz" > "$name.tar.xz.sha256"
)
