#!/bin/sh
set -eu

REPO_URL="https://github.com/superaligned-to/superaligned"
VERSION="${SUPERALIGNED_VERSION:-latest}"
INSTALL_DIR="${SUPERALIGNED_INSTALL_DIR:-${HOME}/.local/bin}"
RELEASE_BASE_URL="${SUPERALIGNED_RELEASE_BASE_URL:-}"
NO_PROMPT="${SUPERALIGNED_NO_PROMPT:-}"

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
  Darwin/x86_64)
    if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = "1" ]; then
      target="darwin-arm64"
    else
      target="darwin-x86_64"
    fi
    ;;
  Linux/x86_64|Linux/amd64)
    target="linux-x86_64"
    ;;
  Linux/aarch64|Linux/arm64)
    target="linux-aarch64"
    ;;
  *)
    echo "Superaligned's installer supports darwin-arm64, darwin-x86_64, linux-x86_64 and linux-aarch64. Detected: ${os_name} ${arch_name}." >&2
    echo "Build from a checkout instead: ${REPO_URL}#install" >&2
    exit 1
    ;;
esac

skip_init=0
case "${NO_PROMPT}" in
  1|[Tt][Rr][Uu][Ee])
    skip_init=1
    ;;
esac

root_can_init() {
  if [ -e config.toml ] || [ -e "${HOME}/.superaligned/config.toml" ]; then
    return 0
  fi
  [ ! -t 1 ] && [ -n "${SUPERALIGNED_DATABASE_URL:-}" ]
}

if [ "${skip_init}" = "0" ] && [ "$(id -u)" = "0" ] && ! root_can_init; then
  cat >&2 <<MSG
Nothing was installed: the local database cannot run as root.

Run this script as a normal user, or install as root without setup:
  curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | SUPERALIGNED_NO_PROMPT=1 sh

Then run one of these:
  ${INSTALL_DIR}/superaligned init --cloud
  ${INSTALL_DIR}/superaligned init --docker
  ${INSTALL_DIR}/superaligned init --database-url <url>
MSG
  exit 1
fi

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

if ! command -v tar >/dev/null 2>&1; then
  echo "tar was not found on PATH." >&2
  exit 1
fi

install_bin() {
  src="$1"
  name="$2"
  stage="${INSTALL_DIR}/.${name}.tmp.$$"
  rm -f "${stage}"
  if cp "${src}" "${stage}" && chmod 0755 "${stage}" && mv -f "${stage}" "${INSTALL_DIR}/${name}"; then
    return 0
  fi
  rm -f "${stage}"
  return 1
}

archive="superaligned-${target}.tar.gz"
tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"' EXIT

curl_get() {
  curl -fsSL --retry 3 --retry-delay 1 --connect-timeout 15 --max-time 300 "$1" -o "$2"
}

curl_get "${BASE_URL}/checksums.txt" "${tmp}/checksums.txt"

expected="$(awk -v f="${archive}" '$2 == f || $2 == "*" f { print $1; exit }' "${tmp}/checksums.txt")"
if [ -z "${expected}" ]; then
  echo "checksums.txt has no entry for ${archive}; refusing to install." >&2
  exit 1
fi

curl_get "${BASE_URL}/${archive}" "${tmp}/${archive}"

actual="$(sha256_of "${tmp}/${archive}")"
if [ "${actual}" != "${expected}" ]; then
  echo "checksum mismatch for ${archive}: expected ${expected}, got ${actual}; refusing to install." >&2
  exit 1
fi

tar -xzf "${tmp}/${archive}" -C "${tmp}"
mkdir -p "${INSTALL_DIR}"
install_bin "${tmp}/superaligned" "superaligned"
worker_installed=0
if [ -f "${tmp}/superaligned-worker" ]; then
  install_bin "${tmp}/superaligned-worker" "superaligned-worker"
  worker_installed=1
fi
if [ -f "${tmp}/aclp-hook" ]; then
  install_bin "${tmp}/aclp-hook" "aclp-hook"
fi

if [ "${worker_installed}" = "1" ]; then
  echo "installed ${INSTALL_DIR}/superaligned and ${INSTALL_DIR}/superaligned-worker"
else
  echo "installed ${INSTALL_DIR}/superaligned"
fi

persist_path() {
  shell_name="$(basename "${SHELL:-}")"
  case "${shell_name}" in
    fish)
      rc="${XDG_CONFIG_HOME:-${HOME}/.config}/fish/config.fish"
      line="fish_add_path \"${INSTALL_DIR}\""
      ;;
    zsh)
      rc="${ZDOTDIR:-${HOME}}/.zshrc"
      line="export PATH=\"${INSTALL_DIR}:\$PATH\""
      ;;
    bash)
      if [ -f "${HOME}/.bashrc" ]; then
        rc="${HOME}/.bashrc"
      else
        rc="${HOME}/.bash_profile"
      fi
      line="export PATH=\"${INSTALL_DIR}:\$PATH\""
      ;;
    *)
      rc="${HOME}/.profile"
      line="export PATH=\"${INSTALL_DIR}:\$PATH\""
      ;;
  esac
  if [ -f "${rc}" ] && grep -Fq "${INSTALL_DIR}" "${rc}" 2>/dev/null; then
    return 0
  fi
  rc_dir="$(dirname "${rc}")"
  if mkdir -p "${rc_dir}" 2>/dev/null && printf '\n%s\n' "${line}" >> "${rc}" 2>/dev/null; then
    echo "added ${INSTALL_DIR} to ${rc}"
    return 0
  fi
  return 1
}

case ":${PATH}:" in
  *":${INSTALL_DIR}:"*)
    ;;
  *)
    persist_path || true
    case "$(basename "${SHELL:-}")" in
      fish)
        echo "to use superaligned in this shell, run: fish_add_path \"${INSTALL_DIR}\"" >&2
        ;;
      *)
        echo "to use superaligned in this shell, run: export PATH=\"${INSTALL_DIR}:\$PATH\"" >&2
        ;;
    esac
    ;;
esac

if [ "${skip_init}" = "1" ]; then
  echo "skipping init (SUPERALIGNED_NO_PROMPT=${NO_PROMPT})"
  echo "  Superaligned Cloud (free during early access): ${INSTALL_DIR}/superaligned init --cloud"
  echo "  Local on this computer:                        ${INSTALL_DIR}/superaligned init"
  exit 0
fi

rm -rf "${tmp}"
trap - EXIT

if [ -e "${HOME}/.superaligned/cloud.json" ] || [ -e "${HOME}/.superaligned/config.toml" ] || [ -e config.toml ]; then
  "${INSTALL_DIR}/superaligned" service restart >/dev/null 2>&1 || true
  echo "updated existing Superaligned installation; existing configuration preserved."
  echo "run '${INSTALL_DIR}/superaligned status' to verify (or '${INSTALL_DIR}/superaligned init --cloud' to switch to Personal Cloud)."
  exit 0
fi

if [ ! -t 1 ]; then
  exec "${INSTALL_DIR}/superaligned" init --yes --connect
fi

exec "${INSTALL_DIR}/superaligned" init
