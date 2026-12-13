#!/bin/sh
set -eu

repo="${LUNE_REPO:-lorenzolfm/lune}"
version="${LUNE_VERSION:-}"
install_dir="${LUNE_INSTALL_DIR:-}"
download_base_url="${LUNE_DOWNLOAD_BASE_URL:-https://github.com/${repo}/releases/download}"

die() {
  printf 'install.sh: %s\n' "$1" >&2
  exit 1
}

usage() {
  cat <<'EOF'
Usage: install.sh [OPTIONS]

Install prebuilt lune, luned, and lune-mux binaries from GitHub Releases.

Options:
  --version <vX.Y.Z>  Install a specific release tag (default: latest)
  --prefix <dir>      Install binaries into <dir>/bin
  --bin-dir <dir>     Install binaries directly into <dir> (default: ~/.local/bin)
  -h, --help          Show this help message

Environment:
  LUNE_VERSION            Release tag to install
  LUNE_INSTALL_DIR        Destination bin directory
  LUNE_DOWNLOAD_BASE_URL  Override release download base URL
EOF
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"
}

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"

  case "$os" in
    Linux) os_part="linux" ;;
    Darwin) os_part="darwin" ;;
    *) die "unsupported operating system: $os" ;;
  esac

  case "$arch" in
    x86_64 | amd64) arch_part="x86_64" ;;
    aarch64 | arm64) arch_part="aarch64" ;;
    *) die "unsupported architecture: $arch" ;;
  esac

  target="${arch_part}-${os_part}"
  case "$target" in
    x86_64-linux | aarch64-linux | aarch64-darwin)
      printf '%s\n' "$target"
      ;;
    *)
      die "no prebuilt binaries for ${target} (supported: x86_64-linux, aarch64-linux, aarch64-darwin)"
      ;;
  esac
}

resolve_latest_version() {
  latest_url="$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/${repo}/releases/latest")"
  tag="${latest_url##*/}"
  case "$tag" in
    v[0-9]*.[0-9]*.[0-9]*)
      printf '%s\n' "$tag"
      ;;
    *)
      die "failed to resolve latest release tag from ${latest_url}"
      ;;
  esac
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    die "neither sha256sum nor shasum is installed"
  fi
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      [ "$#" -ge 2 ] || die "--version requires an argument"
      version="$2"
      shift 2
      ;;
    --prefix)
      [ "$#" -ge 2 ] || die "--prefix requires an argument"
      install_dir="${2%/}/bin"
      shift 2
      ;;
    --bin-dir)
      [ "$#" -ge 2 ] || die "--bin-dir requires an argument"
      install_dir="$2"
      shift 2
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      die "unknown option: $1 (run with --help for usage)"
      ;;
  esac
done

need_cmd curl
need_cmd tar
need_cmd awk
need_cmd mktemp

if [ -z "$install_dir" ]; then
  [ -n "${HOME:-}" ] || die "HOME is not set; pass --prefix or --bin-dir"
  install_dir="${HOME}/.local/bin"
fi

target="$(detect_target)"

if [ -z "$version" ]; then
  version="$(resolve_latest_version)"
fi

case "$version" in
  v[0-9]*.[0-9]*.[0-9]*) ;;
  [0-9]*.[0-9]*.[0-9]*) version="v${version}" ;;
  *) die "invalid version tag: ${version} (expected vX.Y.Z)" ;;
esac

archive="lune-${version}-${target}.tar.gz"
archive_url="${download_base_url%/}/${version}/${archive}"
checksums_url="${download_base_url%/}/${version}/SHA256SUMS"

tmpdir="$(mktemp -d)"
trap 'rm -rf "$tmpdir"' EXIT INT TERM

printf 'Downloading %s (%s)...\n' "$archive" "$version"
curl -fsSL "$archive_url" -o "${tmpdir}/${archive}"
curl -fsSL "$checksums_url" -o "${tmpdir}/SHA256SUMS"

expected_sha="$(awk -v name="$archive" '$2 == name || $2 == "*" name { print $1; exit }' "${tmpdir}/SHA256SUMS")"
[ -n "$expected_sha" ] || die "SHA256SUMS has no entry for ${archive}"

actual_sha="$(sha256_file "${tmpdir}/${archive}")"
if [ "$actual_sha" != "$expected_sha" ]; then
  die "checksum mismatch for ${archive}: expected ${expected_sha}, got ${actual_sha}"
fi

mkdir -p "${tmpdir}/extract"
tar -xzf "${tmpdir}/${archive}" -C "${tmpdir}/extract"

stage_dir="${tmpdir}/extract/lune-${version}-${target}"
[ -d "$stage_dir" ] || die "unexpected archive layout: missing ${stage_dir##*/}"

mkdir -p "$install_dir"
for bin in lune luned lune-mux; do
  src="${stage_dir}/${bin}"
  [ -f "$src" ] || die "archive is missing ${bin}"
  dst="${install_dir}/${bin}"
  if command -v install >/dev/null 2>&1; then
    install -m 0755 "$src" "$dst"
  else
    cp "$src" "${dst}.tmp"
    chmod 0755 "${dst}.tmp"
    mv "${dst}.tmp" "$dst"
  fi
done

printf 'Installed lune, luned, and lune-mux (%s) into %s\n' "$version" "$install_dir"
case ":${PATH:-}:" in
  *":${install_dir}:"*) ;;
  *)
    printf 'Add %s to your PATH to run lune.\n' "$install_dir"
    ;;
esac
