#!/usr/bin/env sh
# Install muxai on macOS or Linux (prebuilt GitHub release by default, or from source).
#
#   curl -fsSL https://raw.githubusercontent.com/joseph-zhong/mux-ai/main/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/joseph-zhong/mux-ai/main/install.sh | sh -s -- --from-source
#
# Options / env overrides:
#   --version <tag>    / MUXAI_VERSION      tag to install (default: latest release)
#   --install-dir <d>  / MUXAI_INSTALL_DIR  where the binary lands (default: ~/.local/bin)
#   --from-source      / MUXAI_FROM_SOURCE  set to 1 to build from source via cargo
#   --force            / MUXAI_FORCE        set to 1 to reinstall or allow downgrading
set -eu

REPO="joseph-zhong/mux-ai"
INSTALL_DIR="${MUXAI_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${MUXAI_VERSION:-latest}"
FROM_SOURCE="${MUXAI_FROM_SOURCE:-0}"
FORCE="${MUXAI_FORCE:-0}"

die() { echo "install.sh: $*" >&2; exit 1; }

usage() {
  cat <<'EOF'
Usage: install.sh [OPTIONS]

Options:
  --version <TAG>      Install a specific release tag (e.g. v0.7.0)
  --install-dir <DIR>  Install directory (default: ~/.local/bin)
  --from-source        Build and install from source via cargo
  --force              Reinstall even if already at or ahead of the target release
  -h, --help           Show this help
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      [ "$#" -ge 2 ] || die "--version requires a tag argument"
      VERSION="$2"
      shift 2
      ;;
    --install-dir)
      [ "$#" -ge 2 ] || die "--install-dir requires a directory argument"
      INSTALL_DIR="$2"
      shift 2
      ;;
    --from-source)
      FROM_SOURCE=1
      shift
      ;;
    --force)
      FORCE=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown argument: $1 (try --help)"
      ;;
  esac
done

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

# Normalize "muxai 0.7.0" or "v0.7.0-rc1" to "major minor patch".
parse_semver() {
  _s="${1#muxai }"
  _s="${_s#v}"
  _s="${_s#V}"
  _s="${_s%%-*}"
  _s="${_s%%+*}"
  case "$_s" in
    ''|*[!0-9.]*) return 1 ;;
  esac
  _old_ifs="$IFS"
  IFS=.
  set -- $_s
  IFS="$_old_ifs"
  [ "$#" -eq 3 ] && [ -n "$1" ] && [ -n "$2" ] && [ -n "$3" ] || return 1
  printf '%s %s %s\n' "$1" "$2" "$3"
}

# Print -1 if $1 < $2, 0 if equal, 1 if $1 > $2.
compare_semver() {
  _a="$(parse_semver "$1")" || return 1
  _b="$(parse_semver "$2")" || return 1
  set -- $_a $_b
  if [ "$1" -ne "$4" ]; then
    if [ "$1" -lt "$4" ]; then echo -1; else echo 1; fi
    return 0
  fi
  if [ "$2" -ne "$5" ]; then
    if [ "$2" -lt "$5" ]; then echo -1; else echo 1; fi
    return 0
  fi
  if [ "$3" -ne "$6" ]; then
    if [ "$3" -lt "$6" ]; then echo -1; else echo 1; fi
    return 0
  fi
  echo 0
}

install_atomic() {
  _src="$1"
  mkdir -p "$INSTALL_DIR"
  _dest_dir="$(cd "$INSTALL_DIR" && pwd -P)"
  _dest="$_dest_dir/muxai"
  _staged="$_dest_dir/.muxai.tmp.$$"
  cp "$_src" "$_staged"
  chmod 755 "$_staged"
  # Browser-downloaded tarballs carry a quarantine flag that Gatekeeper refuses to run.
  if [ "$os" = "Darwin" ]; then
    xattr -d com.apple.quarantine "$_staged" 2>/dev/null || true
  fi
  mv -f "$_staged" "$_dest"
  INSTALLED_PATH="$_dest"
}

warn_path_duplicates() {
  _dest="$1"
  _dest_dir="$(dirname "$_dest")"
  _old_ifs="$IFS"
  IFS=:
  _seen_target=0
  _seen_paths=""
  for _dir in $PATH; do
    [ -n "$_dir" ] || _dir="."
    _cand="$_dir/muxai"
    [ -f "$_cand" ] && [ -x "$_cand" ] || continue
    _cand_dir="$(cd "$_dir" 2>/dev/null && pwd -P || printf '%s' "$_dir")"
    _cand_canon="$_cand_dir/muxai"
    if [ "$_cand_canon" = "$_dest" ]; then
      _seen_target=1
      continue
    fi
    case ":$_seen_paths:" in
      *":$_cand_canon:"*) continue ;;
    esac
    _seen_paths="$_seen_paths:$_cand_canon"
    if [ "$_seen_target" -eq 0 ]; then
      echo "install.sh: warning: $_cand appears earlier on PATH and shadows $_dest" >&2
    else
      echo "install.sh: warning: another muxai exists on PATH at $_cand (remove duplicates to avoid version drift)" >&2
    fi
  done
  IFS="$_old_ifs"

  case ":$PATH:" in
    *":$INSTALL_DIR:"*|*":$_dest_dir:"*) ;;
    *)
      echo "note: $_dest_dir is not on your PATH. Add this to your shell profile:"
      echo "  export PATH=\"$_dest_dir:\$PATH\""
      ;;
  esac
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp" "$INSTALL_DIR/.muxai.tmp.$$"' EXIT

if [ "$FROM_SOURCE" = "1" ]; then
  command -v cargo >/dev/null 2>&1 ||
    die "'cargo' is not on PATH; install Rust via https://rustup.rs or omit --from-source"
  if [ -f "./Cargo.toml" ] && grep -q '^name = "muxai"' ./Cargo.toml 2>/dev/null; then
    echo "install.sh: building muxai from local checkout $(pwd)..."
    if [ -f "./Cargo.lock" ]; then
      cargo build --release --locked
    else
      cargo build --release
    fi
    _target_dir="${CARGO_TARGET_DIR:-./target}"
    _built="$_target_dir/release/muxai"
    [ -f "$_built" ] || die "expected built binary at $_built"
    install_atomic "$_built"
    _label="from source"
  else
    echo "install.sh: building muxai from https://github.com/$REPO..."
    cargo install --git "https://github.com/$REPO" --force --root "$tmp"
    _built="$tmp/bin/muxai"
    [ -f "$_built" ] || die "expected built binary at $_built"
    install_atomic "$_built"
    _label="from source"
  fi
else
  # The repo may be private, in which case the unauthenticated API call fails and
  # we fall back to the authenticated gh CLI.
  if [ "$VERSION" = "latest" ]; then
    tag="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" 2>/dev/null \
      | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -1 || true)"
    if [ -z "$tag" ] && command -v gh >/dev/null 2>&1; then
      tag="$(gh release view --repo "$REPO" --json tagName --jq .tagName 2>/dev/null || true)"
    fi
    [ -n "$tag" ] ||
      die "could not determine latest release on $REPO (for private repos run 'gh auth login', or pass --from-source)"
  else
    case "$VERSION" in
      v*) tag="$VERSION" ;;
      *) tag="v$VERSION" ;;
    esac
  fi

  if [ -x "$INSTALL_DIR/muxai" ] && [ "$FORCE" != "1" ]; then
    _cur_raw="$("$INSTALL_DIR/muxai" --version 2>/dev/null | head -1 || true)"
    if _cmp="$(compare_semver "$tag" "$_cur_raw" 2>/dev/null)"; then
      if [ "$_cmp" -eq 0 ]; then
        echo "install.sh: muxai $tag is already installed at $INSTALL_DIR/muxai (pass --force to reinstall)"
        warn_path_duplicates "$(cd "$INSTALL_DIR" && pwd -P)/muxai"
        exit 0
      elif [ "$_cmp" -lt 0 ] && [ "$VERSION" = "latest" ]; then
        die "latest published release ($tag) is older than installed $_cur_raw at $INSTALL_DIR/muxai; pass --from-source (or run 'make install' in a checkout) to install from main, or pass --force to downgrade"
      fi
    fi
  fi

  asset() { echo "muxai-$1-$platform.tar.gz"; }

  download() {
    _archive="$(asset "$1")"
    _url="https://github.com/$REPO/releases/download/$1"
    curl -fsSL -o "$tmp/$_archive" "$_url/$_archive" 2>/dev/null &&
      curl -fsSL -o "$tmp/$_archive.sha256" "$_url/$_archive.sha256" 2>/dev/null
  }

  archive="$(asset "$tag")"
  if ! download "$tag"; then
    if command -v gh >/dev/null 2>&1; then
      gh release download "$tag" --repo "$REPO" --dir "$tmp" --clobber \
        --pattern "$archive" --pattern "$archive.sha256" 2>/dev/null \
        || die "could not download $platform assets for $tag from $REPO; pass --from-source to build via cargo"
    else
      die "could not download $platform assets for $tag from $REPO (check release assets, run 'gh auth login' for private repos, or pass --from-source)"
    fi
  fi

  [ -f "$tmp/$archive" ] && [ -f "$tmp/$archive.sha256" ] ||
    die "release $tag is missing the archive or checksum for $platform; pass --from-source to build via cargo"
  if [ "$os" = "Darwin" ]; then
    (cd "$tmp" && shasum -a 256 -c "$archive.sha256") >/dev/null ||
      die "checksum mismatch on $archive"
  else
    (cd "$tmp" && sha256sum -c "$archive.sha256") >/dev/null ||
      die "checksum mismatch on $archive"
  fi
  tar -xzf "$tmp/$archive" -C "$tmp"
  [ -f "$tmp/muxai" ] || die "release archive $archive did not contain a 'muxai' binary"

  install_atomic "$tmp/muxai"
  _label="$tag"
fi

_ver="$("$INSTALLED_PATH" --version 2>/dev/null || echo "muxai $_label")"
echo "installed $_ver ($_label) to $INSTALLED_PATH"
warn_path_duplicates "$INSTALLED_PATH"
echo "restart any open muxai dashboards (q then muxai) to use the updated binary"
