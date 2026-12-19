#!/bin/sh
set -eu

main() {
  version="${LUNE_VERSION:-}"
  install_dir="${LUNE_INSTALL_DIR:-}"
  download_base_url="${LUNE_DOWNLOAD_BASE_URL:-https://github.com/lorenzolfm/lune/releases/download}"

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --version)
        [ -n "${2:-}" ] || die "--version requires an argument"
        version="$2"
        shift 2
        ;;
      --prefix)
        [ -n "${2:-}" ] || die "--prefix requires an argument"
        install_dir="${2%/}/bin"
        shift 2
        ;;
      --bin-dir)
        [ -n "${2:-}" ] || die "--bin-dir requires an argument"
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
  version="$(parse_version "$version")"

  package="lune-${version}-${target}"
  archive="${package}.tar.gz"
  release_url="${download_base_url%/}/${version}"

  mkdir -p "$install_dir"
  staging_dir="$(mktemp -d "${install_dir%/}/.lune-install.XXXXXX")"
  trap 'rm -rf "$staging_dir"' EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM

  printf 'Downloading %s...\n' "$archive"
  fetch "${release_url}/${archive}" -o "${staging_dir}/${archive}"
  fetch "${release_url}/SHA256SUMS" -o "${staging_dir}/SHA256SUMS"

  expected_sha="$(awk -v name="$archive" '$2 == name || $2 == "*" name { print $1; exit }' "${staging_dir}/SHA256SUMS")"
  [ -n "$expected_sha" ] || die "SHA256SUMS has no entry for ${archive}"
  actual_sha="$(sha256_file "${staging_dir}/${archive}")"
  if [ "$actual_sha" != "$expected_sha" ]; then
    die "checksum mismatch for ${archive}: expected ${expected_sha}, got ${actual_sha}"
  fi

  tar -xzf "${staging_dir}/${archive}" -C "$staging_dir"

  for bin in lune luned lune-mux; do
    src="${staging_dir}/${package}/${bin}"
    [ -f "$src" ] || die "archive is missing ${bin}"
    [ ! -d "${install_dir}/${bin}" ] || die "${install_dir}/${bin} is a directory"
    chmod 0755 "$src"
    said="$("$src" --version)" || die "the prebuilt ${bin} does not run on this system; nothing was installed (requirements: https://github.com/lorenzolfm/lune#install)"
    case "$said" in
      "${bin} ${version#v}" | "${bin} ${version#v}+"*) ;;
      *) die "the prebuilt ${bin} says it is '${said}', expected ${version}; nothing was installed" ;;
    esac
  done

  for bin in lune luned lune-mux; do
    mv -f "${staging_dir}/${package}/${bin}" "${install_dir}/${bin}"
  done

  printf 'Installed lune, luned, and lune-mux (%s) into %s\n' "$version" "$install_dir"
  case ":${PATH:-}:" in
    *":${install_dir}:"*) ;;
    *)
      printf 'Add %s to your PATH to run lune.\n' "$install_dir"
      ;;
  esac
}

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

fetch() {
  curl -fsSL --proto-redir '=https' --connect-timeout 30 --speed-limit 1 --speed-time 30 "$@"
}

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"

  case "${os}-${arch}" in
    Linux-x86_64 | Linux-amd64) printf 'x86_64-linux\n' ;;
    Linux-aarch64 | Linux-arm64) printf 'aarch64-linux\n' ;;
    Darwin-arm64) printf 'aarch64-darwin\n' ;;
    *) die "no prebuilt binaries for ${os} on ${arch} (supported: x86_64-linux, aarch64-linux, aarch64-darwin)" ;;
  esac
}

resolve_latest_version() {
  latest_url="$(fetch -o /dev/null -w '%{url_effective}' https://github.com/lorenzolfm/lune/releases/latest)"
  printf '%s\n' "${latest_url##*/}"
}

parse_version() {
  number="${1#v}"
  case "$number" in
    *[!0-9.]* | .* | *. | *..* | *.*.*.*) ;;
    *.*.*)
      printf 'v%s\n' "$number"
      return
      ;;
  esac
  die "invalid version: $1 (expected vX.Y.Z)"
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

main "$@"
