#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
# Feature-specific smoke binaries must never replace the production EFI.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/smoke-${0##*/}"

usage() {
  cat <<'EOF'
Usage: scripts/smoke-qemu.sh [options]

Boots a DeckBoot UEFI binary in QEMU/OVMF as /EFI/BOOT/BOOTX64.EFI on a temporary
FAT ESP directory, captures COM1 serial output, and asserts the expected banner.

Options:
  --package <name>     Cargo package to build (default: deckboot-efi)
  --bin <name>         Binary target name (default: deckboot for deckboot-efi, else <package>)
  --efi <path>         Use a prebuilt .efi binary instead of invoking cargo build
  --expect <text>      Substring required in captured serial output
  --profile <p>        Cargo profile: debug or release (default: debug)
  --timeout <secs>     QEMU boot timeout in seconds (default: 20)
  --no-smoke-feature   Do not pass --features smoke-shutdown to cargo build
  -h, --help           Show this help message

Environment overrides:
  DECKBOOT_QEMU        Path to qemu-system-x86_64
  DECKBOOT_OVMF_CODE   Path to OVMF code pflash image
  DECKBOOT_OVMF_VARS   Path to OVMF vars template image (copied to temp file)
EOF
}

PACKAGE="deckboot-efi"
BIN_NAME=""
EFI_PATH=""
EXPECT=""
PROFILE="debug"
TIMEOUT_SECS="20"
USE_SMOKE_FEATURE="1"

require_opt_arg() {
  if [ "$#" -lt 2 ]; then
    echo "smoke-qemu: missing value for $1" >&2
    usage >&2
    exit 2
  fi
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --package)
      require_opt_arg "$@"
      PACKAGE="$2"
      shift 2
      ;;
    --bin)
      require_opt_arg "$@"
      BIN_NAME="$2"
      shift 2
      ;;
    --efi)
      require_opt_arg "$@"
      EFI_PATH="$2"
      shift 2
      ;;
    --expect)
      require_opt_arg "$@"
      EXPECT="$2"
      shift 2
      ;;
    --profile)
      require_opt_arg "$@"
      PROFILE="$2"
      shift 2
      ;;
    --timeout)
      require_opt_arg "$@"
      TIMEOUT_SECS="$2"
      shift 2
      ;;
    --no-smoke-feature)
      USE_SMOKE_FEATURE="0"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "smoke-qemu: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

detect_first_file() {
  for candidate in "$@"; do
    if [ -r "$candidate" ]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  return 1
}

resolve_qemu() {
  if [ -n "${DECKBOOT_QEMU:-}" ]; then
    printf '%s\n' "$DECKBOOT_QEMU"
    return 0
  fi
  if command -v qemu-system-x86_64 >/dev/null 2>&1; then
    command -v qemu-system-x86_64
    return 0
  fi
  detect_first_file \
    "/home/linuxbrew/.linuxbrew/bin/qemu-system-x86_64" \
    "/usr/bin/qemu-system-x86_64"
}

resolve_ovmf_code() {
  if [ -n "${DECKBOOT_OVMF_CODE:-}" ]; then
    printf '%s\n' "$DECKBOOT_OVMF_CODE"
    return 0
  fi
  detect_first_file \
    "/home/linuxbrew/.linuxbrew/opt/qemu/share/qemu/edk2-x86_64-code.fd" \
    "/usr/share/edk2/x64/OVMF_CODE.4m.fd" \
    "/usr/share/edk2/ovmf/OVMF_CODE.fd" \
    "/usr/share/OVMF/OVMF_CODE_4M.fd" \
    "/usr/share/OVMF/OVMF_CODE.fd" \
    "/usr/share/edk2-ovmf/x64/OVMF_CODE.4m.fd" \
    "/usr/share/edk2-ovmf/x64/OVMF_CODE.fd" \
    "/usr/share/qemu/OVMF_CODE.fd"
}

resolve_ovmf_vars() {
  if [ -n "${DECKBOOT_OVMF_VARS:-}" ]; then
    printf '%s\n' "$DECKBOOT_OVMF_VARS"
    return 0
  fi
  detect_first_file \
    "${HOME}/.local/share/deckboot-ovmf/edk2-x86_64-vars.fd" \
    "/home/linuxbrew/.linuxbrew/opt/qemu/share/qemu/edk2-i386-vars.fd" \
    "/usr/share/edk2/x64/OVMF_VARS.4m.fd" \
    "/usr/share/edk2/ovmf/OVMF_VARS.fd" \
    "/usr/share/OVMF/OVMF_VARS_4M.fd" \
    "/usr/share/OVMF/OVMF_VARS.fd" \
    "/usr/share/edk2-ovmf/x64/OVMF_VARS.4m.fd" \
    "/usr/share/edk2-ovmf/x64/OVMF_VARS.fd" \
    "/usr/share/qemu/OVMF_VARS.fd"
}

workspace_version() {
  awk -F'"' '
    /^\[workspace\.package\]/ { in_pkg = 1; next }
    /^\[/ { in_pkg = 0 }
    in_pkg && /^version[[:space:]]*=/ { print $2; exit }
  ' "${REPO_ROOT}/Cargo.toml"
}

QEMU_BIN="$(resolve_qemu || true)"
OVMF_CODE="$(resolve_ovmf_code || true)"
OVMF_VARS="$(resolve_ovmf_vars || true)"

if [ -z "$QEMU_BIN" ] || [ ! -x "$QEMU_BIN" ]; then
  echo "smoke-qemu: qemu-system-x86_64 not found (set DECKBOOT_QEMU)" >&2
  exit 1
fi
if [ -z "$OVMF_CODE" ] || [ ! -r "$OVMF_CODE" ]; then
  echo "smoke-qemu: OVMF code image not found (set DECKBOOT_OVMF_CODE)" >&2
  exit 1
fi
if [ -z "$OVMF_VARS" ] || [ ! -r "$OVMF_VARS" ]; then
  echo "smoke-qemu: OVMF vars template not found (set DECKBOOT_OVMF_VARS)" >&2
  exit 1
fi

VERSION="$(workspace_version)"
if [ -z "$VERSION" ]; then
  echo "smoke-qemu: failed to read workspace.package.version from Cargo.toml" >&2
  exit 1
fi

if [ -z "$BIN_NAME" ]; then
  if [ "$PACKAGE" = "deckboot-efi" ]; then
    BIN_NAME="deckboot"
  else
    BIN_NAME="$PACKAGE"
  fi
fi

if [ -z "$EXPECT" ]; then
  if [ -n "$EFI_PATH" ]; then
    EXPECT="DeckBoot v${VERSION}"
  elif [ "$PACKAGE" = "deckboot-efi" ]; then
    EXPECT="DeckBoot v${VERSION} [boot-manager]"
  elif [ "$PACKAGE" = "uefi-probe" ]; then
    EXPECT="DeckBoot v${VERSION} [uefi-probe]"
  else
    EXPECT="DeckBoot v${VERSION}"
  fi
fi

if [ -z "$EFI_PATH" ]; then
  CARGO_ARGS=(build --manifest-path "${REPO_ROOT}/Cargo.toml" --target x86_64-unknown-uefi -p "$PACKAGE")
  if [ "$PROFILE" = "release" ]; then
    CARGO_ARGS+=(--release)
  elif [ "$PROFILE" != "debug" ]; then
    echo "smoke-qemu: unsupported profile '${PROFILE}' (expected debug or release)" >&2
    exit 2
  fi
  if [ "$USE_SMOKE_FEATURE" = "1" ]; then
    CARGO_ARGS+=(--features smoke-shutdown)
  fi
  cargo "${CARGO_ARGS[@]}"
  EFI_PATH="${CARGO_TARGET_DIR}/x86_64-unknown-uefi/${PROFILE}/${BIN_NAME}.efi"
fi

if [ ! -r "$EFI_PATH" ]; then
  echo "smoke-qemu: EFI binary not found: ${EFI_PATH}" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/deckboot-qemu-smoke.XXXXXX")"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

TMP_VARS="${TMP_DIR}/ovmf_vars.fd"
TMP_ESP="${TMP_DIR}/esp"
SERIAL_LOG="${TMP_DIR}/serial.log"
QEMU_ERR="${TMP_DIR}/qemu.err"

cp "$OVMF_VARS" "$TMP_VARS"
chmod 0644 "$TMP_VARS"
mkdir -p "${TMP_ESP}/EFI/BOOT"
cp "$EFI_PATH" "${TMP_ESP}/EFI/BOOT/BOOTX64.EFI"

QEMU_CMD=(
  "$QEMU_BIN"
  -machine q35,accel=kvm:tcg
  -m 256M
  -display none
  -monitor none
  -net none
  -no-reboot
  -serial stdio
  -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}"
  -drive "if=pflash,format=raw,file=${TMP_VARS}"
  -drive "format=raw,file=fat:rw:${TMP_ESP}"
)

set +e
if command -v timeout >/dev/null 2>&1; then
  timeout "${TIMEOUT_SECS}s" "${QEMU_CMD[@]}" </dev/null >"${SERIAL_LOG}" 2>"${QEMU_ERR}"
  QEMU_STATUS=$?
else
  "${QEMU_CMD[@]}" </dev/null >"${SERIAL_LOG}" 2>"${QEMU_ERR}"
  QEMU_STATUS=$?
fi
set -e

dump_diagnostics() {
  echo "--- captured serial output ---" >&2
  tr -d '\000\r' <"${SERIAL_LOG}" >&2 || true
  echo "" >&2
  if [ -s "${QEMU_ERR}" ]; then
    echo "--- qemu stderr ---" >&2
    cat "${QEMU_ERR}" >&2
  fi
}

if [ "$QEMU_STATUS" -eq 124 ]; then
  echo "smoke-qemu: FAIL (QEMU timed out after ${TIMEOUT_SECS}s booting ${EFI_PATH})" >&2
  dump_diagnostics
  exit 1
fi

if [ "$QEMU_STATUS" -ne 0 ]; then
  echo "smoke-qemu: FAIL (QEMU exited with status ${QEMU_STATUS})" >&2
  dump_diagnostics
  exit 1
fi

if ! grep -aFq -- "$EXPECT" "$SERIAL_LOG"; then
  echo "smoke-qemu: FAIL (expected banner '${EXPECT}' not found in serial output)" >&2
  dump_diagnostics
  exit 1
fi

MATCHED_LINE="$(tr -d '\000\r' <"${SERIAL_LOG}" | awk -v pat="$EXPECT" '!found && index($0, pat) { print; found = 1 }')"
echo "smoke-qemu: PASS (${BIN_NAME}.efi -> ${MATCHED_LINE})"
