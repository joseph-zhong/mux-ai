#!/usr/bin/env sh
# Install the latest muxai release binary on macOS or Linux.
#
#   curl -fsSL https://raw.githubusercontent.com/joseph-zhong/mux-ai/main/install.sh | sh
#
# Env overrides:
#   MUXAI_VERSION      tag to install (default: latest release)
#   MUXAI_INSTALL_DIR  where the binary lands (default: ~/.local/bin)
set -eu

REPO="joseph-zhong/mux-ai"
INSTALL_DIR="${MUXAI_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${MUXAI_VERSION:-latest}"

die() { echo "install.sh: $*" >&2; exit 1; }

os="$(uname -s)"
case "$os" in
  Darwin) platform=macos-universal ;;
  Linux)
    arch="$(uname -m)"
    case "$arch" in
      x86_64|aarch64) platform="linux-$arch" ;;
      *) die "unsupported Linux architecture: $arch (supported: x86_64, aarch64)" ;;
    esac
    ;;
  *) die "unsupported operating system: $os (supported: macOS, Linux)" ;;
esac

for dep in tmux git; do
  command -v "$dep" >/dev/null 2>&1 || echo "install.sh: warning: '$dep' is not on your PATH; muxai needs it at runtime" >&2
done

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# The repo may be private, in which case the unauthenticated CDN download 404s and
# we fall back to the authenticated gh CLI.
if [ "$VERSION" = "latest" ]; then
  tag="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" 2>/dev/null \
    | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -1 || true)"
else
  tag="$VERSION"
fi

asset() { echo "muxai-$1-$platform.tar.gz"; }

download() {
  archive="$(asset "$1")"
  url="https://github.com/$REPO/releases/download/$1"
  curl -fsSL -o "$tmp/$archive" "$url/$archive" 2>/dev/null &&
    curl -fsSL -o "$tmp/$archive.sha256" "$url/$archive.sha256" 2>/dev/null
}

if [ -z "$tag" ] || ! download "$tag"; then
  command -v gh >/dev/null 2>&1 ||
    die "could not download $platform assets for ${tag:-$VERSION} from $REPO. Check the release assets. For private repos, install the GitHub CLI and run 'gh auth login'."
  if [ "$VERSION" = "latest" ]; then
    tag="$(gh release view --repo "$REPO" --json tagName --jq .tagName)" \
      || die "no releases found on $REPO (or you lack access)"
  fi
  archive="$(asset "$tag")"
  gh release download "$tag" --repo "$REPO" --dir "$tmp" --clobber \
    --pattern "$archive" --pattern "$archive.sha256" \
    || die "could not download $platform assets for $tag from $REPO"
fi

archive="$(asset "$tag")"
[ -f "$tmp/$archive" ] && [ -f "$tmp/$archive.sha256" ] ||
  die "release $tag is missing the archive or checksum for $platform"
if [ "$os" = "Darwin" ]; then
  (cd "$tmp" && shasum -a 256 -c "$archive.sha256") >/dev/null ||
    die "checksum mismatch on $archive"
else
  (cd "$tmp" && sha256sum -c "$archive.sha256") >/dev/null ||
    die "checksum mismatch on $archive"
fi
tar -xzf "$tmp/$archive" -C "$tmp"

mkdir -p "$INSTALL_DIR"
install -m 755 "$tmp/muxai" "$INSTALL_DIR/muxai"
# Browser-downloaded tarballs carry a quarantine flag that Gatekeeper refuses to run.
if [ "$os" = "Darwin" ]; then
  xattr -d com.apple.quarantine "$INSTALL_DIR/muxai" 2>/dev/null || true
fi

echo "installed muxai $tag to $INSTALL_DIR/muxai"
case ":$PATH:" in
  *":$INSTALL_DIR:"*) "$INSTALL_DIR/muxai" --version 2>/dev/null || true ;;
  *) echo "note: $INSTALL_DIR is not on your PATH. Add this to your shell profile:"
     echo "  export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
esac
