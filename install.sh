#!/bin/sh
# Install nuace-db:  curl -fsSL https://raw.githubusercontent.com/prathameshfuke/nuace-db/main/install.sh | sh
set -eu
REPO="${NUACE_DB_REPO:-prathameshfuke/nuace-db}"
BIN_DIR="${BIN_DIR:-$HOME/.local/bin}"

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64)               TARGET=aarch64-apple-darwin ;;
  Darwin-x86_64)              TARGET=x86_64-apple-darwin ;;
  Linux-x86_64)               TARGET=x86_64-unknown-linux-musl ;;
  Linux-aarch64|Linux-arm64)  TARGET=aarch64-unknown-linux-musl ;;
  *) echo "No prebuilt binary for $(uname -sm). Use: cargo install --git https://github.com/$REPO" >&2; exit 1 ;;
esac

mkdir -p "$BIN_DIR"
rm -f "$BIN_DIR/nuace-db" # macOS kills a signed binary that was overwritten in place
curl -fsSL --retry 3 --connect-timeout 15 --max-time 120 "https://github.com/$REPO/releases/latest/download/nuace-db-$TARGET.tar.gz" | tar -xz -C "$BIN_DIR" nuace-db
echo "Installed $BIN_DIR/nuace-db"
case ":$PATH:" in *":$BIN_DIR:"*) ;; *) echo "Note: add $BIN_DIR to your PATH." ;; esac
# Run inside a project, the install also sets that project up: one command from nothing to recording.
if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  "$BIN_DIR/nuace-db" init
else
  echo "Next: run 'nuace-db init' inside a git repo."
fi
