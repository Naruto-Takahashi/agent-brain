#!/bin/sh
# agent-brain (`brain`) installer — POSIX sh, zero dependencies beyond curl/tar/sha256.
# Usage:
#   sh -c "$(curl -fsSL https://raw.githubusercontent.com/Naruto-Takahashi/agent-brain/main/install.sh)"
# Options (via environment variables):
#   BRAIN_VERSION      Release tag to install, e.g. v0.1.0 or 0.1.0 (default: latest)
#   BRAIN_INSTALL_DIR  Destination directory (default: $HOME/.local/bin)
#   BRAIN_REPO         GitHub repo owner/name (default: Naruto-Takahashi/agent-brain)
#   BRAIN_BASE_URL     Override download base URL (for offline/local testing)

set -eu

REPO="${BRAIN_REPO:-Naruto-Takahashi/agent-brain}"
INSTALL_DIR="${BRAIN_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${BRAIN_VERSION:-latest}"

say() {
  printf '%s\n' "$*"
}

err() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || err "required command not found: $1"
}

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"

  case "$os" in
    Darwin) os_part="apple-darwin" ;;
    Linux)  os_part="unknown-linux-musl" ;;
    *)      err "unsupported OS: $os (supported: macOS, Linux/WSL2)" ;;
  esac

  case "$arch" in
    arm64|aarch64) arch_part="aarch64" ;;
    x86_64|amd64)  arch_part="x86_64" ;;
    *)             err "unsupported architecture: $arch (supported: x86_64, arm64/aarch64)" ;;
  esac

  printf '%s-%s\n' "$arch_part" "$os_part"
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    err "neither sha256sum nor shasum is available for checksum verification"
  fi
}

resolve_version() {
  if [ "$VERSION" != "latest" ]; then
    case "$VERSION" in
      v*) printf '%s\n' "$VERSION" ;;
      *)  printf 'v%s\n' "$VERSION" ;;
    esac
    return
  fi
  # GitHub REST API (60 req/h 匿名制限) を避け、Web の /releases/latest リダイレクト先から取得する
  latest_url="https://github.com/${REPO}/releases/latest"
  final_url="$(curl -fsSL -o /dev/null -w '%{url_effective}' "$latest_url")" \
    || err "failed to resolve the latest release of ${REPO} (${latest_url}). The repository may be private or have no published release yet. Set BRAIN_VERSION=vX.Y.Z or build from source: cargo install --git https://github.com/${REPO}"
  tag="${final_url##*/}"
  case "$tag" in
    v[0-9]*) ;;
    *) err "no published release found for ${REPO} (got: ${final_url}). Set BRAIN_VERSION=vX.Y.Z or build from source: cargo install --git https://github.com/${REPO}" ;;
  esac
  printf '%s\n' "$tag"
}

main() {
  need_cmd curl
  need_cmd tar

  target="$(detect_target)"
  tag="$(resolve_version)"
  archive="brain-${tag}-${target}.tar.gz"

  if [ -n "${BRAIN_BASE_URL:-}" ]; then
    base_url="${BRAIN_BASE_URL%/}"
  else
    base_url="https://github.com/${REPO}/releases/download/${tag}"
  fi

  tmpdir="$(mktemp -d)"
  trap 'rm -rf "$tmpdir"' EXIT INT TERM

  say "Downloading ${archive}..."
  curl -fsSL "${base_url}/${archive}" -o "${tmpdir}/${archive}"
  curl -fsSL "${base_url}/SHA256SUMS.txt" -o "${tmpdir}/SHA256SUMS.txt"

  expected="$(awk -v f="$archive" '$2 == f || $2 == ("*" f) {print $1; exit}' "${tmpdir}/SHA256SUMS.txt")"
  [ -n "$expected" ] || err "checksum entry for ${archive} not found in SHA256SUMS.txt"
  actual="$(sha256_file "${tmpdir}/${archive}")"
  if [ "$expected" != "$actual" ]; then
    err "checksum mismatch for ${archive} (expected ${expected}, got ${actual})"
  fi
  say "Checksum verified (${actual})."

  tar -xzf "${tmpdir}/${archive}" -C "${tmpdir}"
  [ -f "${tmpdir}/brain" ] || err "archive did not contain expected 'brain' binary"

  mkdir -p "${INSTALL_DIR}"
  install_path="${INSTALL_DIR}/brain"
  # Atomic install via temporary file in destination directory
  tmp_bin="${INSTALL_DIR}/.brain.tmp.$$"
  cp "${tmpdir}/brain" "${tmp_bin}"
  chmod 0755 "${tmp_bin}"
  mv -f "${tmp_bin}" "${install_path}"

  say "Installed brain ${tag} to ${install_path}"

  case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) ;;
    *)
      say ""
      say "Add ${INSTALL_DIR} to your PATH:"
      say "  export PATH=\"${INSTALL_DIR}:\$PATH\""
      ;;
  esac

  say ""
  say "Next steps (in your Obsidian vault directory):"
  say "  brain init"
  say "  git init"
  say "  brain hooks install"
  say "  brain connect all"
  say "  brain doctor"
}

main "$@"
