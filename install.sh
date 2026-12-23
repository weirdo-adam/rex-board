#!/bin/sh
# Install rex-board from a GitHub release.
#
#   curl -fsSL https://raw.githubusercontent.com/weirdo-adam/rex-board/master/install.sh | sh
#
# Environment:
#   REX_BOARD_VERSION         release tag or version, e.g. 0.1.0 or v0.1.0
#                             (default: latest release)
#   REX_BOARD_REPO            GitHub repo, default weirdo-adam/rex-board
#   REX_BOARD_BIN_DIR         where to put the binary, default ~/.local/bin
#   REX_BOARD_SKIP_REX_INSTALL  set to 1 to skip `rex-board install`
set -eu

REPO="${REX_BOARD_REPO:-weirdo-adam/rex-board}"
BIN_DIR="${REX_BOARD_BIN_DIR:-$HOME/.local/bin}"
VERSION="${REX_BOARD_VERSION:-}"

say() { printf '%s\n' "rex-board: $*" >&2; }
die() { say "$*"; exit 1; }

need() {
  command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"
}
need curl
need tar

# Resolve the release tag and the version used in asset names.
if [ -z "$VERSION" ]; then
  API="https://api.github.com/repos/$REPO/releases/latest"
  JSON=$(curl -fsSL -H 'Accept: application/vnd.github+json' "$API") ||
    die "could not look up the latest release for $REPO"
  VERSION=$(printf '%s\n' "$JSON" |
    sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' |
    head -n 1)
  [ -n "$VERSION" ] || die "could not read tag_name from $API"
fi
TAG="$VERSION"
case "$TAG" in
  v*) VER="${TAG#v}" ;;
  *) TAG="v$TAG"; VER="$TAG" ;;
esac

# Map this machine to one of the release targets.
OS=$(uname -s)
ARCH=$(uname -m)
case "$OS:$ARCH" in
  Darwin:arm64 | Darwin:aarch64) TARGET="aarch64-apple-darwin" ;;
  Darwin:x86_64) TARGET="x86_64-apple-darwin" ;;
  Linux:x86_64 | Linux:amd64) TARGET="x86_64-unknown-linux-gnu" ;;
  Linux:aarch64 | Linux:arm64) TARGET="aarch64-unknown-linux-gnu" ;;
  *) die "unsupported platform $OS/$ARCH (prebuilt: macOS arm64/x86_64, Linux x86_64/arm64)" ;;
esac

NAME="rex-board-$VER-$TARGET"
BASE="https://github.com/$REPO/releases/download/$TAG"

TMP=$(mktemp -d "${TMPDIR:-/tmp}/rex-board-install.XXXXXX")
trap 'rm -rf "$TMP"' EXIT INT TERM

say "downloading $NAME from $TAG"
curl -fsSL "$BASE/$NAME.tar.gz" -o "$TMP/$NAME.tar.gz" ||
  die "could not download $BASE/$NAME.tar.gz"
curl -fsSL "$BASE/SHA256SUMS" -o "$TMP/SHA256SUMS" ||
  die "could not download $BASE/SHA256SUMS"

# Verify the archive before unpacking it.
EXPECTED=$(awk -v f="$NAME.tar.gz" '$2 == f { print $1; exit }' "$TMP/SHA256SUMS")
[ -n "$EXPECTED" ] || die "no checksum for $NAME.tar.gz in SHA256SUMS"
if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL=$(sha256sum "$TMP/$NAME.tar.gz" | awk '{ print $1 }')
elif command -v shasum >/dev/null 2>&1; then
  ACTUAL=$(shasum -a 256 "$TMP/$NAME.tar.gz" | awk '{ print $1 }')
else
  die "need sha256sum or shasum to verify the download"
fi
[ "$ACTUAL" = "$EXPECTED" ] || die "checksum mismatch for $NAME.tar.gz"

tar -xzf "$TMP/$NAME.tar.gz" -C "$TMP"
SRC="$TMP/$NAME/rex-board"
[ -f "$SRC" ] || die "archive did not contain rex-board"

mkdir -p "$BIN_DIR"
DEST="$BIN_DIR/rex-board"
if command -v install >/dev/null 2>&1; then
  install -m 755 "$SRC" "$DEST"
else
  cp "$SRC" "$DEST"
  chmod 755 "$DEST"
fi
say "installed $DEST ($TAG)"

# Put it on PATH if the user's shell can see BIN_DIR already; otherwise say so.
case ":${PATH:-}:" in
  *":$BIN_DIR:"*) ;;
  *) say "note: $BIN_DIR is not on PATH; add it to use \`rex-board\` directly" ;;
esac

if [ "${REX_BOARD_SKIP_REX_INSTALL:-0}" = "1" ]; then
  exit 0
fi

if "$DEST" install; then
  say "Rex actions installed"
else
  say "binary installed, but the Rex actions were not; run '$DEST install' once Rex is available"
fi