#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
# Feature-specific smoke binaries must never replace the production EFI.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/smoke-${0##*/}"

usage() {
  cat <<'EOF'
Usage: scripts/smoke-chainload.sh [options]

Runs end-to-end QEMU/OVMF verification for Ticket #6:
  Scenario A (Chainload + Error Recovery + Volatile Handoff + Ephemeral Single-Slot Cycle):
    - Boots deckboot.efi (--features smoke-chainload) on an internal NVMe GPT ESP containing
      \EFI\Test\grubx64.efi (smoke-chainload-target.efi)
    - Verifies single-slot Ephemeral Boot Slot allocation, reuse, BootOrder isolation & cleanup
    - Verifies synchronous Chainload error recovery on missing target (no hang/panic)
    - Executes live Chainload Path via complete DevicePath into \EFI\Test\grubx64.efi
    - Inside smoke-chainload-target.efi, validates all UAPI & DeckBoot volatile Boot Handoff
      Metadata variables exist with NON_VOLATILE=false (zero NVRAM flash wear)

  Scenario B (Multi-Boot External USB BootNext via Exclusive Ephemeral Slot + Re-Entry Cleanup):
    - Boot 1: deckboot.efi discovers external USB smoke-chainload-target.efi (no firmware entry),
      writes Boot0080 ("DeckBoot-Temp") + BootNext=0x0080 without touching BootOrder, warm-resets
    - Boot 2 (shared OVMF_VARS): OVMF natively consumes BootNext and boots external USB target,
      which confirms BootCurrent=Boot0080 is DeckBoot's ephemeral slot and shuts down
    - Boot 3 (shared OVMF_VARS): OVMF re-enters deckboot.efi, which automatically detects and
      cleans up leftover Boot0080 on startup

Options:
  --profile <p>     Cargo profile: debug or release (default: debug)
  --timeout <secs>  Per-boot QEMU timeout in seconds (default: 25)
  --save-dir <dir>  Copy sanitized serial logs into the given directory
  --show-output     Print full captured serial output on success
  -h, --help        Show this help message
EOF
}

PROFILE="debug"
TIMEOUT_SECS="25"
SAVE_DIR=""
SHOW_OUTPUT="0"

require_opt_arg() {
  if [ "$#" -lt 2 ]; then
    echo "smoke-chainload: missing value for $1" >&2
    usage >&2
    exit 2
  fi
}

while [ "$#" -gt 0 ]; do
  case "$1" in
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
    --save-dir)
      require_opt_arg "$@"
      SAVE_DIR="$2"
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
      echo "smoke-chainload: unknown argument: $1" >&2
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

for tool in python3 mformat mmd mcopy; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "smoke-chainload: required tool '${tool}' not found in PATH" >&2
    exit 1
  fi
done

if [ -z "$QEMU_BIN" ] || [ ! -x "$QEMU_BIN" ]; then
  echo "smoke-chainload: qemu-system-x86_64 not found (set DECKBOOT_QEMU)" >&2
  exit 1
fi
if [ -z "$OVMF_CODE" ] || [ ! -r "$OVMF_CODE" ]; then
  echo "smoke-chainload: OVMF code image not found (set DECKBOOT_OVMF_CODE)" >&2
  exit 1
fi
if [ -z "$OVMF_VARS" ] || [ ! -r "$OVMF_VARS" ]; then
  echo "smoke-chainload: OVMF vars template not found (set DECKBOOT_OVMF_VARS)" >&2
  exit 1
fi

VERSION="$(workspace_version)"
if [ -z "$VERSION" ]; then
  echo "smoke-chainload: failed to read workspace.package.version from Cargo.toml" >&2
  exit 1
fi

PROFILE_FLAGS=()
if [ "$PROFILE" = "release" ]; then
  PROFILE_FLAGS+=(--release)
elif [ "$PROFILE" != "debug" ]; then
  echo "smoke-chainload: unsupported profile '${PROFILE}' (expected debug or release)" >&2
  exit 2
fi

cargo build \
  --manifest-path "${REPO_ROOT}/Cargo.toml" \
  --target x86_64-unknown-uefi \
  -p deckboot-efi \
  --bin deckboot \
  --features smoke-chainload \
  "${PROFILE_FLAGS[@]}"

cargo build \
  --manifest-path "${REPO_ROOT}/Cargo.toml" \
  --target x86_64-unknown-uefi \
  -p deckboot-efi \
  --bin smoke-chainload-target \
  --features smoke-chainload-target \
  "${PROFILE_FLAGS[@]}"

DECKBOOT_EFI="${CARGO_TARGET_DIR}/x86_64-unknown-uefi/${PROFILE}/deckboot.efi"
TARGET_EFI="${CARGO_TARGET_DIR}/x86_64-unknown-uefi/${PROFILE}/smoke-chainload-target.efi"

if [ ! -r "$DECKBOOT_EFI" ] || [ ! -r "$TARGET_EFI" ]; then
  echo "smoke-chainload: missing built EFI binaries" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/deckboot-chainload-smoke.XXXXXX")"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

DISK_CHAINLOAD="${TMP_DIR}/disk_chainload.img"
DISK_BOOTNEXT_INT="${TMP_DIR}/disk_bootnext_int.img"
DISK_BOOTNEXT_USB="${TMP_DIR}/disk_bootnext_usb.img"
VARS_A="${TMP_DIR}/ovmf_vars_a.fd"
VARS_B="${TMP_DIR}/ovmf_vars_b.fd"

cp "$OVMF_VARS" "$VARS_A"
cp "$OVMF_VARS" "$VARS_B"
chmod 0644 "$VARS_A" "$VARS_B"

python3 - "$TMP_DIR" "$DECKBOOT_EFI" "$TARGET_EFI" "$DISK_CHAINLOAD" "$DISK_BOOTNEXT_INT" "$DISK_BOOTNEXT_USB" <<'PY'
import os
import struct
import subprocess
import sys
import uuid
import zlib

tmp_dir, deckboot_efi, target_efi, disk_chainload, disk_bn_int, disk_bn_usb = sys.argv[1:7]

SECTOR_SIZE = 512
ESP_TYPE_GUID = uuid.UUID("c12a7328-f81f-11d2-ba4b-00a0c93ec93b").bytes_le
BASIC_DATA_GUID = uuid.UUID("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7").bytes_le


def run_mtools(*args: str) -> None:
    env = os.environ.copy()
    env["MTOOLS_SKIP_CHECK"] = "1"
    subprocess.run(args, check=True, env=env, stdout=subprocess.DEVNULL)


def make_fat_partition(name: str, size_mib: int, label: str, dirs: list[str], files: list[tuple[str, str]]) -> str:
    part_path = os.path.join(tmp_dir, f"{name}.fat")
    with open(part_path, "wb") as f:
        f.truncate(size_mib * 1024 * 1024)
    run_mtools("mformat", "-i", part_path, "-v", label, "-c", "1", "::")
    for d in dirs:
        run_mtools("mmd", "-i", part_path, f"::{d}")
    for src, dst in files:
        run_mtools("mcopy", "-i", part_path, src, f"::{dst}")
    return part_path


def build_gpt_disk(out_path: str, disk_uuid_str: str, partitions: list[tuple[bytes, str, str, str]]) -> None:
    align_lba = 2048
    cur_lba = align_lba
    placed = []
    for type_guid, part_uuid_str, part_label, part_img in partitions:
        size_bytes = os.path.getsize(part_img)
        assert size_bytes % SECTOR_SIZE == 0
        sectors = size_bytes // SECTOR_SIZE
        start_lba = cur_lba
        end_lba = start_lba + sectors - 1
        placed.append((type_guid, uuid.UUID(part_uuid_str).bytes_le, part_label, part_img, start_lba, end_lba))
        cur_lba = ((end_lba + 1) + align_lba - 1) // align_lba * align_lba

    total_lbas = cur_lba + 64
    last_usable_lba = total_lbas - 34
    disk_guid = uuid.UUID(disk_uuid_str).bytes_le

    entry_count = 128
    entry_size = 128
    entries = bytearray(entry_count * entry_size)
    for idx, (type_guid, part_guid, part_label, _, start_lba, end_lba) in enumerate(placed):
        off = idx * entry_size
        entries[off : off + 16] = type_guid
        entries[off + 16 : off + 32] = part_guid
        struct.pack_into("<QQQ", entries, off + 32, start_lba, end_lba, 0)
        utf16_name = part_label.encode("utf-16-le")[:72]
        entries[off + 56 : off + 56 + len(utf16_name)] = utf16_name

    entries_crc = zlib.crc32(entries) & 0xFFFFFFFF

    def make_gpt_header(my_lba: int, alt_lba: int, part_entry_lba: int) -> bytes:
        hdr = bytearray(SECTOR_SIZE)
        struct.pack_into(
            "<8sIIIIQQQQ16sQIII",
            hdr,
            0,
            b"EFI PART",
            0x00010000,
            92,
            0,
            0,
            my_lba,
            alt_lba,
            34,
            last_usable_lba,
            disk_guid,
            part_entry_lba,
            entry_count,
            entry_size,
            entries_crc,
        )
        hdr_crc = zlib.crc32(hdr[:92]) & 0xFFFFFFFF
        struct.pack_into("<I", hdr, 16, hdr_crc)
        return bytes(hdr)

    mbr = bytearray(SECTOR_SIZE)
    mbr[446 : 446 + 16] = struct.pack(
        "<BBBBBBBBII",
        0x00,
        0x00,
        0x02,
        0x00,
        0xEE,
        0xFF,
        0xFF,
        0xFF,
        1,
        min(total_lbas - 1, 0xFFFFFFFF),
    )
    mbr[510:512] = b"\x55\xAA"

    primary_hdr = make_gpt_header(1, total_lbas - 1, 2)
    backup_hdr = make_gpt_header(total_lbas - 1, 1, total_lbas - 33)

    with open(out_path, "wb") as disk:
        disk.truncate(total_lbas * SECTOR_SIZE)
        disk.seek(0)
        disk.write(mbr)
        disk.seek(1 * SECTOR_SIZE)
        disk.write(primary_hdr)
        disk.seek(2 * SECTOR_SIZE)
        disk.write(entries)
        for _, _, _, part_img, start_lba, _ in placed:
            disk.seek(start_lba * SECTOR_SIZE)
            with open(part_img, "rb") as pf:
                disk.write(pf.read())
        disk.seek((total_lbas - 33) * SECTOR_SIZE)
        disk.write(entries)
        disk.seek((total_lbas - 1) * SECTOR_SIZE)
        disk.write(backup_hdr)


def mib_for(*paths: str) -> int:
    total = sum(os.path.getsize(p) for p in paths)
    return max(8, (total + 1024 * 1024 - 1) // (1024 * 1024) * 2 + 4)


# Scenario A disk: ESP with deckboot.efi + \EFI\Test\grubx64.efi
esp_a = make_fat_partition(
    "esp_a",
    mib_for(deckboot_efi, target_efi),
    "ESP",
    ["/EFI", "/EFI/BOOT", "/EFI/Test"],
    [
        (deckboot_efi, "/EFI/BOOT/BOOTX64.EFI"),
        (target_efi, "/EFI/Test/grubx64.efi"),
    ],
)
build_gpt_disk(
    disk_chainload,
    "33333333-3333-4333-8333-333333333333",
    [(ESP_TYPE_GUID, "10000000-0000-4000-8000-000000000010", "esp", esp_a)],
)

# Scenario B internal disk: ESP with deckboot.efi only
esp_b_int = make_fat_partition(
    "esp_b_int",
    mib_for(deckboot_efi),
    "ESP",
    ["/EFI", "/EFI/BOOT"],
    [(deckboot_efi, "/EFI/BOOT/BOOTX64.EFI")],
)
build_gpt_disk(
    disk_bn_int,
    "44444444-4444-4444-8444-444444444444",
    [(ESP_TYPE_GUID, "10000000-0000-4000-8000-000000000020", "esp", esp_b_int)],
)

# Scenario B external USB disk: smoke-chainload-target.efi as \EFI\BOOT\BOOTX64.EFI
usb_b = make_fat_partition(
    "usb_b",
    mib_for(target_efi),
    "EXTUSB",
    ["/EFI", "/EFI/BOOT"],
    [(target_efi, "/EFI/BOOT/BOOTX64.EFI")],
)
build_gpt_disk(
    disk_bn_usb,
    "55555555-5555-4555-8555-555555555555",
    [(BASIC_DATA_GUID, "20000000-0000-4000-8000-000000000020", "EXT_USB", usb_b)],
)
PY

run_qemu_boot() {
  local label="$1"
  local vars_img="$2"
  local nvme_img="$3"
  local usb_img="$4"
  local clean_log="$5"
  local raw_log="${TMP_DIR}/${label}.raw.log"
  local err_log="${TMP_DIR}/${label}.err.log"

  local cmd=(
    "$QEMU_BIN"
    -machine q35,accel=kvm:tcg
    -m 256M
    -display none
    -monitor none
    -net none
    -no-reboot
    -serial stdio
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}"
    -drive "if=pflash,format=raw,file=${vars_img}"
    -drive "id=disk_int,if=none,format=raw,file=${nvme_img}"
    -device "nvme,serial=deck-nvme,drive=disk_int,bootindex=1"
  )

  if [ -n "$usb_img" ]; then
    cmd+=(
      -device "qemu-xhci,id=xhci"
      -drive "id=disk_usb,if=none,format=raw,file=${usb_img}"
      -device "usb-storage,bus=xhci.0,drive=disk_usb,removable=on"
    )
  fi

  set +e
  if command -v timeout >/dev/null 2>&1; then
    timeout "${TIMEOUT_SECS}s" "${cmd[@]}" </dev/null >"${raw_log}" 2>"${err_log}"
    local status=$?
  else
    "${cmd[@]}" </dev/null >"${raw_log}" 2>"${err_log}"
    local status=$?
  fi
  set -e

  tr -d '\000\r' <"${raw_log}" >"${clean_log}" || true
  if [ -n "$SAVE_DIR" ]; then
    mkdir -p "$SAVE_DIR"
    cp "${clean_log}" "${SAVE_DIR}/${label}.log"
  fi

  if [ "$status" -eq 124 ]; then
    echo "smoke-chainload: FAIL (${label}: QEMU timed out after ${TIMEOUT_SECS}s)" >&2
    cat "${clean_log}" >&2 || true
    cat "${err_log}" >&2 || true
    exit 1
  fi
  if [ "$status" -ne 0 ]; then
    echo "smoke-chainload: FAIL (${label}: QEMU exited with status ${status})" >&2
    cat "${clean_log}" >&2 || true
    cat "${err_log}" >&2 || true
    exit 1
  fi
}

require_in() {
  local file="$1"
  local label="$2"
  local pattern="$3"
  if ! grep -Eq -- "$pattern" "$file"; then
    echo "smoke-chainload: FAIL (missing ${label} in $(basename "$file"): /${pattern}/)" >&2
    echo "--- serial output ---" >&2
    cat "$file" >&2 || true
    exit 1
  fi
}

forbid_in() {
  local file="$1"
  local label="$2"
  local pattern="$3"
  if grep -Eq -- "$pattern" "$file"; then
    echo "smoke-chainload: FAIL (forbidden ${label} found in $(basename "$file"): /${pattern}/)" >&2
    echo "--- serial output ---" >&2
    cat "$file" >&2 || true
    exit 1
  fi
}

# --- Scenario A: Live Chainload + Error Recovery + Volatile Handoff + Ephemeral Cycle ---
LOG_A="${TMP_DIR}/scenario_a_chainload.log"
run_qemu_boot "scenario_a_chainload" "$VARS_A" "$DISK_CHAINLOAD" "" "$LOG_A"

require_in "$LOG_A" "DeckBoot banner" "DeckBoot v${VERSION} \\[boot-manager\\]"
require_in "$LOG_A" "Ephemeral single-slot reuse & cleanup cycle" '^\[SMOKE_EPHEMERAL_CYCLE_OK\] slot=Boot[0-9A-F]{4} reused_single=true boot_order_untouched=true cleaned=true cleared_boot_next=true'
require_in "$LOG_A" "Synchronous Chainload error recovery" '^\[CHAINLOAD_ERR_RECOVERED\] stage=LoadImage can_fallback=true'
require_in "$LOG_A" "OsIndications probe" '^\[SMOKE_OS_INDICATIONS\] supported=(true|false)'
require_in "$LOG_A" "Target entered via Chainload" '^\[TARGET_BOOT\] smoke-chainload-target entered'
require_in "$LOG_A" "UAPI LoaderInfo volatile" '^\[HANDOFF_VAR\] vendor=uapi name=LoaderInfo nv=false .*value="DeckBoot '"${VERSION}"'"'
require_in "$LOG_A" "UAPI LoaderDevicePartUUID volatile" '^\[HANDOFF_VAR\] vendor=uapi name=LoaderDevicePartUUID nv=false .*value="10000000-0000-4000-8000-000000000010"'
require_in "$LOG_A" "UAPI LoaderTimeInitUSec volatile" '^\[HANDOFF_VAR\] vendor=uapi name=LoaderTimeInitUSec nv=false '
require_in "$LOG_A" "UAPI LoaderTimeExecUSec volatile" '^\[HANDOFF_VAR\] vendor=uapi name=LoaderTimeExecUSec nv=false '
require_in "$LOG_A" "UAPI LoaderFeatures volatile" '^\[HANDOFF_VAR\] vendor=uapi name=LoaderFeatures nv=false '
require_in "$LOG_A" "DeckBootVersion volatile" '^\[HANDOFF_VAR\] vendor=deckboot name=DeckBootVersion nv=false .*value="'"${VERSION}"'"'
require_in "$LOG_A" "DeckBootSource volatile" '^\[HANDOFF_VAR\] vendor=deckboot name=DeckBootSource nv=false .*value="chainload"'
require_in "$LOG_A" "DeckBootTargetId volatile" '^\[HANDOFF_VAR\] vendor=deckboot name=DeckBootTargetId nv=false '
require_in "$LOG_A" "DeckBootTargetPartUUID volatile" '^\[HANDOFF_VAR\] vendor=deckboot name=DeckBootTargetPartUUID nv=false .*value="10000000-0000-4000-8000-000000000010"'
require_in "$LOG_A" "DeckBootTimeInitUSec volatile" '^\[HANDOFF_VAR\] vendor=deckboot name=DeckBootTimeInitUSec nv=false '
require_in "$LOG_A" "DeckBootTimeExecUSec volatile" '^\[HANDOFF_VAR\] vendor=deckboot name=DeckBootTimeExecUSec nv=false '
require_in "$LOG_A" "Chainload target verification summary" '^\[CHAINLOAD_TARGET_OK\] loader_info="DeckBoot '"${VERSION}"'" source=chainload all_volatile=true checked=12 loader_uuid=10000000-0000-4000-8000-000000000010 target_uuid=10000000-0000-4000-8000-000000000010'
forbid_in "$LOG_A" "NON_VOLATILE handoff attribute" '^\[HANDOFF_VAR\].*nv=true'
forbid_in "$LOG_A" "Chainload failure" '^\[CHAINLOAD_TARGET_FAIL\]|^\[SMOKE_CHAINLOAD_FAIL\]'

# --- Scenario B: Multi-Boot External USB BootNext via Exclusive Ephemeral Slot + Re-Entry Cleanup ---
LOG_B1="${TMP_DIR}/scenario_b1_bootnext_set.log"
LOG_B2="${TMP_DIR}/scenario_b2_ovmf_bootnext_target.log"
LOG_B3="${TMP_DIR}/scenario_b3_reentry_cleanup.log"

run_qemu_boot "scenario_b1_bootnext_set" "$VARS_B" "$DISK_BOOTNEXT_INT" "$DISK_BOOTNEXT_USB" "$LOG_B1"
require_in "$LOG_B1" "BootNext external USB launch" '^\[SMOKE_BOOTNEXT_LAUNCH\] '
require_in "$LOG_B1" "BootNext ephemeral slot prepared" '^\[SMOKE_BOOTNEXT_PREPARED\] boot_num=Boot0080 '
forbid_in "$LOG_B1" "BootNext failure" '^\[SMOKE_BOOTNEXT_FAIL\]'

run_qemu_boot "scenario_b2_ovmf_bootnext_target" "$VARS_B" "$DISK_BOOTNEXT_INT" "$DISK_BOOTNEXT_USB" "$LOG_B2"
require_in "$LOG_B2" "OVMF BootNext launched external USB target" '^\[BOOTNEXT_TARGET_OK\] boot_current=Boot0080 ephemeral=true desc="DeckBoot-Temp"'
forbid_in "$LOG_B2" "BootNext target failure" '^\[BOOTNEXT_TARGET_FAIL\]'

run_qemu_boot "scenario_b3_reentry_cleanup" "$VARS_B" "$DISK_BOOTNEXT_INT" "$DISK_BOOTNEXT_USB" "$LOG_B3"
require_in "$LOG_B3" "Startup cleanup removed leftover ephemeral slot on re-entry" '^\[EPHEMERAL_REENTRY_CLEANUP_OK\] removed=Boot0080 boot_order_clean=true'

echo "smoke-chainload: PASS (Chainload + Volatile Handoff NV=false + Error Recovery + Multi-Boot External BootNext & Ephemeral Cleanup verified in QEMU/OVMF)"
if [ "$SHOW_OUTPUT" = "1" ]; then
  echo "=== Scenario A: Chainload & Volatile Handoff ==="
  cat "$LOG_A"
  echo "=== Scenario B1: BootNext Ephemeral Allocation & Warm Reset ==="
  cat "$LOG_B1"
  echo "=== Scenario B2: OVMF BootNext -> External USB Target ==="
  cat "$LOG_B2"
  echo "=== Scenario B3: Re-Entry Ephemeral Slot Cleanup ==="
  cat "$LOG_B3"
fi
