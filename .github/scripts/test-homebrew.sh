#!/usr/bin/env bash
set -euo pipefail

formula="${1:?Usage: test-homebrew.sh <swarmtop.rb> <version>}"
version="${2:?Missing release version}"
test "$(uname -sm)" = "Darwin arm64" || { echo "Native Apple Silicon required" >&2; exit 1; }

export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 HOMEBREW_NO_ANALYTICS=1
export HOMEBREW_NO_AUTOREMOVE=1 HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK=1 HOMEBREW_DEVELOPER=1
tap="swarmtop-ci/gate"
name="$tap/swarmtop"
repo="$(brew --repository "$tap")"
cellar="$(brew --cellar)/swarmtop"
if [[ -e "$repo" || -e "$cellar" ]]; then
  echo "Use a clean Homebrew prefix: $tap or swarmtop already exists" >&2
  exit 1
fi

brew tap-new --no-git "$tap"
cleanup() {
  if [[ -d "$cellar" ]]; then brew uninstall "$name"; fi
  brew untap "$tap"
}
trap cleanup EXIT
mkdir -p "$repo/Formula"
cp "$formula" "$repo/Formula/swarmtop.rb"
if brew command trust >/dev/null 2>&1; then brew trust --formula "$name"; fi
brew install --formula "$name"
brew test "$name"
bin="$(brew --prefix "$name")/bin/swarmtop"
lipo -verify_arch arm64 "$bin"
test "$("$bin" --version)" = "swarmtop $version"
"$bin" --demo --json | python3 -c 'import json,sys; s=json.load(sys.stdin); assert s["schema_version"] == 1 and len(s["sessions"]) == 4'
