#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd -- "$repo_root"

skip_web=false
bundle=(--no-bundle)
while (($#)); do
  case "$1" in
    --skip-web) skip_web=true ;;
    --bundle) bundle=() ;;
    -h|--help)
      printf 'Usage: %s [--skip-web] [--bundle]\n' "$0"
      exit 0 ;;
    *) printf 'Unknown option: %s\n' "$1" >&2; exit 2 ;;
  esac
  shift
done

if [[ $skip_web == false ]]; then
  pnpm --dir web build
elif [[ ! -f web/dist/index.html ]]; then
  printf '%s\n' '--skip-web requires web/dist/index.html; build the frontend first.' >&2
  exit 1
fi

host=$(rustc -vV | awk '/^host:/{print $2}')
if [[ -z $host ]]; then
  printf '%s\n' 'Failed to determine the Rust host triple.' >&2
  exit 1
fi
suffix=
[[ $host != *windows* ]] || suffix=.exe

# Build for the host explicitly so inherited Cargo target settings cannot mix binaries.
export CARGO_TARGET_DIR="$repo_root/target"
export CARGO_BUILD_TARGET="$host"
cargo build --release -p lumen-server --target "$host"
mkdir -p -- desktop/src-tauri/binaries
cp -- "target/$host/release/lumen$suffix" "desktop/src-tauri/binaries/lumen-$host$suffix"

cd -- desktop
export CARGO_TARGET_DIR="$repo_root/desktop/src-tauri/target"
# Pass a host-native target list even though the shared config advertises both platforms.
if [[ ${#bundle[@]} -eq 0 ]]; then
  case "$host" in
    *linux*) bundle=(--bundles deb,appimage) ;;
    *windows*) bundle=(--bundles msi,nsis) ;;
    *) printf 'No desktop bundle targets for %s\n' "$host" >&2; exit 2 ;;
  esac
fi
cargo tauri build --target "$host" "${bundle[@]}"
