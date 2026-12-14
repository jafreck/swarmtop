#!/usr/bin/env bash
set -euo pipefail

target="${1:?Usage: package-release.sh <target-triple> [output-dir]}"
out_dir="${2:-target/release-assets}"

case "$target" in
  x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu|aarch64-apple-darwin|x86_64-apple-darwin)
    bin_name="swarmtop"
    archive_ext="tar.xz"
    ;;
  x86_64-pc-windows-msvc)
    bin_name="swarmtop.exe"
    archive_ext="zip"
    ;;
  *)
    printf 'Unsupported release target: %s\n' "$target" >&2
    exit 1
    ;;
esac

cargo build --profile dist --locked --target "$target"

name="swarmtop-$target"
archive="$name.$archive_ext"
stage="target/release-stage/$name"
bin_path="${CARGO_TARGET_DIR:-target}/$target/dist/$bin_name"

rm -rf "$stage"
mkdir -p "$stage" "$out_dir"
cp "$bin_path" "$stage/"
cp README.md LICENSE-MIT LICENSE-APACHE "$stage/"

abs_out="$(cd "$out_dir" && pwd)"
if [ "$archive_ext" = "zip" ]; then
  if command -v pwsh >/dev/null 2>&1; then
    pwsh -NoProfile -Command "Compress-Archive -Path '$stage' -DestinationPath '$abs_out/$archive' -Force"
  elif command -v powershell.exe >/dev/null 2>&1; then
    stage_win="$(cygpath -w "$stage" 2>/dev/null || printf '%s' "$stage")"
    dest_win="$(cygpath -w "$abs_out/$archive" 2>/dev/null || printf '%s' "$abs_out/$archive")"
    powershell.exe -NoProfile -Command "Compress-Archive -Path '$stage_win' -DestinationPath '$dest_win' -Force"
  else
    (cd "target/release-stage" && zip -qr "$abs_out/$archive" "$name")
  fi
else
  tar -cJf "$abs_out/$archive" -C "target/release-stage" "$name"
fi

(
  cd "$abs_out"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$archive" > "$archive.sha256"
  else
    shasum -a 256 "$archive" > "$archive.sha256"
  fi
)

printf 'Packaged %s\n' "$out_dir/$archive"
