#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
# Feature-specific smoke binaries must never replace the production EFI.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/smoke-${0##*/}"

usage() {
  cat <<'EOF'
Usage: scripts/smoke-uefi-probe.sh [options]

Builds uefi-probe.efi (--features smoke-shutdown), boots it in QEMU/OVMF with
virtual VGA (GOP) and xHCI USB HID devices (keyboard, mouse, tablet), and
verifies SMBIOS, GOP enumeration + 4-corner framebuffer draw/readback, all
four UEFI input protocols, and UsbIo enumeration over COM1 serial.

Options:
  --efi <path>      Use a prebuilt .efi binary instead of invoking cargo build
  --profile <p>     Cargo profile: debug or release (default: debug)
  --timeout <secs>  QEMU boot timeout in seconds (default: 25)
  --save-log <path> Save sanitized serial output to the given file path
  --show-output     Print full captured serial output on success
  -h, --help        Show this help message

Environment overrides:
  DECKBOOT_QEMU        Path to qemu-system-x86_64
  DECKBOOT_OVMF_CODE   Path to OVMF code pflash image
  DECKBOOT_OVMF_VARS   Path to OVMF vars template image (copied to temp file)
EOF
}

EFI_PATH=""
PROFILE="debug"
TIMEOUT_SECS="25"
SAVE_LOG=""
SHOW_OUTPUT="0"

require_opt_arg() {
  if [ "$#" -lt 2 ]; then
    echo "smoke-uefi-probe: missing value for $1" >&2
    usage >&2
    exit 2
  fi
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --efi)
      require_opt_arg "$@"
      EFI_PATH="$2"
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
    --save-log)
      require_opt_arg "$@"
      SAVE_LOG="$2"
      shift 2
      ;;
    --show-output)
      SHOW_OUTPUT="1"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "smoke-uefi-probe: unknown argument: $1" >&2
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
  echo "smoke-uefi-probe: qemu-system-x86_64 not found (set DECKBOOT_QEMU)" >&2
  exit 1
fi
if [ -z "$OVMF_CODE" ] || [ ! -r "$OVMF_CODE" ]; then
  echo "smoke-uefi-probe: OVMF code image not found (set DECKBOOT_OVMF_CODE)" >&2
  exit 1
fi
if [ -z "$OVMF_VARS" ] || [ ! -r "$OVMF_VARS" ]; then
  echo "smoke-uefi-probe: OVMF vars template not found (set DECKBOOT_OVMF_VARS)" >&2
  exit 1
fi

VERSION="$(workspace_version)"
if [ -z "$VERSION" ]; then
  echo "smoke-uefi-probe: failed to read workspace.package.version from Cargo.toml" >&2
  exit 1
fi

if [ -z "$EFI_PATH" ]; then
  CARGO_ARGS=(
    build
    --manifest-path "${REPO_ROOT}/Cargo.toml"
    --target x86_64-unknown-uefi
    -p uefi-probe
    --features smoke-shutdown
  )
  if [ "$PROFILE" = "release" ]; then
    CARGO_ARGS+=(--release)
  elif [ "$PROFILE" != "debug" ]; then
    echo "smoke-uefi-probe: unsupported profile '${PROFILE}' (expected debug or release)" >&2
    exit 2
  fi
  cargo "${CARGO_ARGS[@]}"
  EFI_PATH="${CARGO_TARGET_DIR}/x86_64-unknown-uefi/${PROFILE}/uefi-probe.efi"
fi

if [ ! -r "$EFI_PATH" ]; then
  echo "smoke-uefi-probe: EFI binary not found: ${EFI_PATH}" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/deckboot-probe-smoke.XXXXXX")"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

TMP_VARS="${TMP_DIR}/ovmf_vars.fd"
TMP_ESP="${TMP_DIR}/esp"
SERIAL_LOG="${TMP_DIR}/serial.log"
CLEAN_LOG="${TMP_DIR}/serial.clean.log"
QEMU_ERR="${TMP_DIR}/qemu.err"

cp "$OVMF_VARS" "$TMP_VARS"
chmod 0644 "$TMP_VARS"
mkdir -p "${TMP_ESP}/EFI/BOOT"
cp "$EFI_PATH" "${TMP_ESP}/EFI/BOOT/BOOTX64.EFI"

QEMU_CMD=(
  "$QEMU_BIN"
  -machine q35,accel=kvm:tcg
  -m 256M
  -vga std
  -device qemu-xhci,id=xhci
  -device usb-kbd,bus=xhci.0
  -device usb-mouse,bus=xhci.0
  -device usb-tablet,bus=xhci.0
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

tr -d '\000\r' <"${SERIAL_LOG}" >"${CLEAN_LOG}" || true
if [ -n "$SAVE_LOG" ]; then
  cp "${CLEAN_LOG}" "${SAVE_LOG}"
fi

dump_diagnostics() {
  echo "--- captured serial output ---" >&2
  cat "${CLEAN_LOG}" >&2 || true
  echo "" >&2
  if [ -s "${QEMU_ERR}" ]; then
    echo "--- qemu stderr ---" >&2
    cat "${QEMU_ERR}" >&2
  fi
}

if [ "$QEMU_STATUS" -eq 124 ]; then
  echo "smoke-uefi-probe: FAIL (QEMU timed out after ${TIMEOUT_SECS}s)" >&2
  dump_diagnostics
  exit 1
fi

if [ "$QEMU_STATUS" -ne 0 ]; then
  echo "smoke-uefi-probe: FAIL (QEMU exited with status ${QEMU_STATUS})" >&2
  dump_diagnostics
  exit 1
fi

require_pattern() {
  local label="$1"
  local pattern="$2"
  if ! grep -Eq -- "$pattern" "${CLEAN_LOG}"; then
    echo "smoke-uefi-probe: FAIL (missing ${label}: /${pattern}/)" >&2
    dump_diagnostics
    exit 1
  fi
}

require_pattern "probe banner" "DeckBoot v${VERSION} \\[uefi-probe\\]"
require_pattern "read-only notice" "MODE: READ-ONLY"
require_pattern "SMBIOS spec" "\\[SMBIOS\\] spec=(3\\.0|2\\.1)"
require_pattern "SMBIOS QEMU manufacturer" "manufacturer=QEMU"
require_pattern "GOP display count" "\\[GOP\\] displays=[1-9][0-9]*"
require_pattern "GOP active mode" "display #00: active=[0-9]+x[0-9]+"
require_pattern "GOP orientation draw + corner verification" "\\[GOP_DRAW\\] display #00: rendered [0-9]+x[0-9]+ via (blt|framebuffer) corners_verified=true"
require_pattern "UEFI Input inventory" "\\[INPUT\\] Input=[1-9][0-9]* InputEx=[1-9][0-9]* Pointer=[1-9][0-9]* AbsPointer=[1-9][0-9]*"
require_pattern "USB HID enumeration" "\\[USB\\] interfaces=[1-9][0-9]* valve_interfaces=[0-9]+ hid_interfaces=[1-9][0-9]*"
require_pattern "USB HID keyboard" "\\[HID-KBD\\]"
require_pattern "USB HID mouse" "\\[HID-MOUSE\\]"
require_pattern "probe completion" "\\[PROBE_COMPLETE\\]"

echo "smoke-uefi-probe: PASS (SMBIOS + GOP draw/corners + Input/InputEx/Pointer/AbsPointer + UsbIo HID verified)"
if [ "$SHOW_OUTPUT" = "1" ]; then
  cat "${CLEAN_LOG}"
fi
