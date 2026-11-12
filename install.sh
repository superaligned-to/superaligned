#!/usr/bin/env bash
set -euo pipefail

REPO_URL="https://github.com/superaligned-to/memory"
VERSION="${BFM_VERSION:-${MEMORY_VERSION:-latest}}"
INSTALL_DIR="${BFM_INSTALL_DIR:-${MEMORY_INSTALL_DIR:-${HOME}/.local/bin}}"
RELEASE_BASE_URL="${BFM_RELEASE_BASE_URL:-${MEMORY_RELEASE_BASE_URL:-}}"
NO_PROMPT="${BFM_NO_PROMPT:-${MEMORY_NO_PROMPT:-}}"

if [ -n "${RELEASE_BASE_URL}" ]; then
  BASE_URL="${RELEASE_BASE_URL%/}"
elif [ "${VERSION}" = "latest" ]; then
  BASE_URL="${REPO_URL}/releases/latest/download"
else
  BASE_URL="${REPO_URL}/releases/download/${VERSION}"
fi

os_name="$(uname -s)"
arch_name="$(uname -m)"
case "${os_name}/${arch_name}" in
  Darwin/arm64)
    target="darwin-arm64"
    ;;
  Linux/x86_64|Linux/amd64)
    target="linux-x86_64"
    ;;
  Linux/aarch64|Linux/arm64)
    target="linux-aarch64"
    ;;
  *)
    echo "BFM's installer supports darwin-arm64, linux-x86_64 and linux-aarch64. Detected: ${os_name} ${arch_name}." >&2
    echo "Build from a checkout instead: ${REPO_URL}#install" >&2
    exit 1
    ;;
esac

if command -v sha256sum >/dev/null 2>&1; then
  sha256_of() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
  sha256_of() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
  echo "sha256sum or shasum is required to verify the download." >&2
  exit 1
fi

if ! command -v curl >/dev/null 2>&1; then
  echo "curl was not found on PATH." >&2
  exit 1
fi

archive="memory-${target}.tar.gz"
tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"' EXIT

curl -fsSL "${BASE_URL}/${archive}" -o "${tmp}/${archive}"
curl -fsSL "${BASE_URL}/checksums.txt" -o "${tmp}/checksums.txt"

expected="$(awk -v f="${archive}" '$2 == f || $2 == "*" f { print $1; exit }' "${tmp}/checksums.txt")"
if [ -z "${expected}" ]; then
  echo "checksums.txt has no entry for ${archive}; refusing to install." >&2
  exit 1
fi

actual="$(sha256_of "${tmp}/${archive}")"
if [ "${actual}" != "${expected}" ]; then
  echo "checksum mismatch for ${archive}: expected ${expected}, got ${actual}; refusing to install." >&2
  exit 1
fi

tar -xzf "${tmp}/${archive}" -C "${tmp}" bfm memory
mkdir -p "${INSTALL_DIR}"
install -m 0755 "${tmp}/bfm" "${INSTALL_DIR}/bfm"
install -m 0755 "${tmp}/memory" "${INSTALL_DIR}/memory"

echo "installed ${INSTALL_DIR}/bfm (and ${INSTALL_DIR}/memory as an alias)"
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*)
    ;;
  *)
    echo "add ${INSTALL_DIR} to PATH to run bfm from a shell." >&2
    ;;
esac

if { [ -d "${HOME}/.memory" ] && [ ! -L "${HOME}/.memory" ]; } || [ -f "${HOME}/Library/LaunchAgents/com.superaligned.memory.server.plist" ] || [ -f "${HOME}/.config/systemd/user/memory.service" ]; then
  echo "an earlier memory install was found; moving it to the bfm names (preview with: ${INSTALL_DIR}/bfm upgrade --dry-run)"
  "${INSTALL_DIR}/bfm" upgrade || echo "bfm upgrade did not finish; fix what it printed and run: ${INSTALL_DIR}/bfm upgrade" >&2
fi

if [ "${NO_PROMPT}" = "1" ]; then
  echo "skipping init (BFM_NO_PROMPT=1); run: ${INSTALL_DIR}/bfm init"
  exit 0
fi

exec "${INSTALL_DIR}/bfm" init
