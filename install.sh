#!/bin/sh
# Install the w1mer CLI from GitHub Releases.
#
#   curl -fsSL https://raw.githubusercontent.com/pjh456/W1MER/main/install.sh | sh
#   curl -fsSL .../install.sh | sh -s -- --agents      # also install host agents
#   W1MER_VERSION=v0.2.1 W1MER_BIN_DIR=/usr/local/bin sh install.sh
#
# Verifies the published SHA256 when the `.sha256` asset is available.

set -eu

REPO="pjh456/W1MER"
VERSION="${W1MER_VERSION:-}"
BIN_DIR="${W1MER_BIN_DIR:-$HOME/.local/bin}"
AGENTS=0

usage() {
  cat <<'EOF'
usage: install.sh [--version vX.Y.Z] [--bin-dir DIR] [--agents]

  --version   release tag to install (default: latest)
  --bin-dir   where to put the binary (default: ~/.local/bin)
  --agents    after installing, run `w1mer install --host auto --no-cli`
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --version) VERSION="${2:?--version needs a value}"; shift 2 ;;
    --bin-dir) BIN_DIR="${2:?--bin-dir needs a value}"; shift 2 ;;
    --agents) AGENTS=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

command -v curl >/dev/null 2>&1 || { echo "curl is required" >&2; exit 1; }

if [ -z "$VERSION" ]; then
  VERSION="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" \
    | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n1)"
fi
[ -n "$VERSION" ] || { echo "cannot determine the latest release tag" >&2; exit 1; }

os="$(uname -s)"
arch="$(uname -m)"
case "$os:$arch" in
  Linux:x86_64)              target="x86_64-unknown-linux-gnu" ;;
  Linux:aarch64|Linux:arm64) target="aarch64-unknown-linux-gnu" ;;
  Darwin:x86_64)             target="x86_64-apple-darwin" ;;
  Darwin:arm64)              target="aarch64-apple-darwin" ;;
  *) echo "unsupported platform: $os $arch (build from source: cargo install --path cli)" >&2; exit 1 ;;
esac

name="w1mer-$VERSION-$target"
url="https://github.com/$REPO/releases/download/$VERSION/$name.tar.gz"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "downloading $url"
curl -fsSL "$url" -o "$tmp/$name.tar.gz"

if curl -fsSL "$url.sha256" -o "$tmp/$name.tar.gz.sha256" 2>/dev/null; then
  (cd "$tmp" && { sha256sum -c "$name.tar.gz.sha256" 2>/dev/null \
    || shasum -a 256 -c "$name.tar.gz.sha256"; }) >/dev/null
  echo "checksum verified"
fi

tar -C "$tmp" -xzf "$tmp/$name.tar.gz"
mkdir -p "$BIN_DIR"
if command -v install >/dev/null 2>&1; then
  install -m 755 "$tmp/$name/w1mer" "$BIN_DIR/w1mer"
else
  cp "$tmp/$name/w1mer" "$BIN_DIR/w1mer"
  chmod 755 "$BIN_DIR/w1mer"
fi

echo "installed $BIN_DIR/w1mer ($VERSION)"
case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) echo "note: add $BIN_DIR to PATH" ;;
esac

if [ "$AGENTS" = 1 ]; then
  "$BIN_DIR/w1mer" install --host auto --no-cli
fi
