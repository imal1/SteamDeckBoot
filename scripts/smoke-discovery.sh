#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
# Feature-specific smoke binaries must never replace the production EFI.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/smoke-${0##*/}"

usage() {
  cat <<'EOF'
Usage: scripts/smoke-discovery.sh [options]

Builds deckboot.efi (--features smoke-discovery), generates two real GPT+FAT disk
images:
  1. Internal NVMe GPT disk with:
     - PARTLABEL="esp"   (EFI System Partition): deckboot.efi (at \EFI\BOOT\BOOTX64.EFI
       and \EFI\deckboot\deckboot.efi), prev.efi, SteamOS steamcl.efi (+ secondary
       grubx64.efi), SteamOS\partsets marker, Windows bootmgfw.efi, UAPI UKI
       (\EFI\Linux\arch-linux.efi with .osrel), and corrupt non-PE file
     - PARTLABEL="efi-A" (MS Basic Data): SteamOS\bootconf + grubx64.efi + BOOTX64.EFI
     - PARTLABEL="efi-B" (MS Basic Data): SteamOS\bootconf + grubx64.efi + UKI
  2. External removable USB GPT disk with:
     - PARTLABEL="LIVE_USB" (MS Basic Data): \EFI\BOOT\BOOTX64.EFI

Boots deckboot.efi in QEMU/OVMF, captures COM1 serial output, and asserts:
  - Fast scan does NOT invoke ConnectController (connect_controller=false)
  - Deep scan DOES invoke ConnectController (connect_controller=true, connected>0)
  - SteamOS, Windows, UKI (.osrel label), and External USB target are discovered
    with accurate media tags
  - efi-A, efi-B, secondary grubx64.efi, deckboot.efi, prev.efi, and corrupt PE
    are NEVER exposed as Boot Targets

Options:
  --efi <path>      Use a prebuilt .efi binary instead of invoking cargo build
  --profile <p>     Cargo profile: debug or release (default: debug)
  --timeout <secs>  QEMU boot timeout in seconds (default: 25)
  --save-log <path> Save sanitized serial output to the given file path
  --show-output     Print full captured serial output on success
  -h, --help        Show this help message
EOF
}

EFI_PATH=""
PROFILE="debug"
TIMEOUT_SECS="25"
SAVE_LOG=""
SHOW_OUTPUT="0"

require_opt_arg() {
  if [ "$#" -lt 2 ]; then
    echo "smoke-discovery: missing value for $1" >&2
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
      echo "smoke-discovery: unknown argument: $1" >&2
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
    echo "smoke-discovery: required tool '${tool}' not found in PATH" >&2
    exit 1
  fi
done

if [ -z "$QEMU_BIN" ] || [ ! -x "$QEMU_BIN" ]; then
  echo "smoke-discovery: qemu-system-x86_64 not found (set DECKBOOT_QEMU)" >&2
  exit 1
fi
if [ -z "$OVMF_CODE" ] || [ ! -r "$OVMF_CODE" ]; then
  echo "smoke-discovery: OVMF code image not found (set DECKBOOT_OVMF_CODE)" >&2
  exit 1
fi
if [ -z "$OVMF_VARS" ] || [ ! -r "$OVMF_VARS" ]; then
  echo "smoke-discovery: OVMF vars template not found (set DECKBOOT_OVMF_VARS)" >&2
  exit 1
fi

VERSION="$(workspace_version)"
if [ -z "$VERSION" ]; then
  echo "smoke-discovery: failed to read workspace.package.version from Cargo.toml" >&2
  exit 1
fi

if [ -z "$EFI_PATH" ]; then
  CARGO_ARGS=(
    build
    --manifest-path "${REPO_ROOT}/Cargo.toml"
    --target x86_64-unknown-uefi
    -p deckboot-efi
    --bin deckboot
    --features smoke-discovery
  )
  if [ "$PROFILE" = "release" ]; then
    CARGO_ARGS+=(--release)
  elif [ "$PROFILE" != "debug" ]; then
    echo "smoke-discovery: unsupported profile '${PROFILE}' (expected debug or release)" >&2
    exit 2
  fi
  cargo "${CARGO_ARGS[@]}"
  EFI_PATH="${CARGO_TARGET_DIR}/x86_64-unknown-uefi/${PROFILE}/deckboot.efi"
fi

if [ ! -r "$EFI_PATH" ]; then
  echo "smoke-discovery: EFI binary not found: ${EFI_PATH}" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/deckboot-discovery-smoke.XXXXXX")"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

TMP_VARS="${TMP_DIR}/ovmf_vars.fd"
DISK_INTERNAL="${TMP_DIR}/disk_internal.img"
DISK_USB="${TMP_DIR}/disk_usb.img"
SERIAL_LOG="${TMP_DIR}/serial.log"
CLEAN_LOG="${TMP_DIR}/serial.clean.log"
FAST_LOG="${TMP_DIR}/fast.log"
DEEP_LOG="${TMP_DIR}/deep.log"
QEMU_ERR="${TMP_DIR}/qemu.err"

cp "$OVMF_VARS" "$TMP_VARS"
chmod 0644 "$TMP_VARS"

# Build synthetic PE32+ EFI payloads + FAT partitions + valid GPT disk images.
python3 - "$TMP_DIR" "$EFI_PATH" "$DISK_INTERNAL" "$DISK_USB" <<'PY'
import os
import struct
import subprocess
import sys
import uuid
import zlib

tmp_dir, deckboot_efi, disk_internal, disk_usb = sys.argv[1:5]

SECTOR_SIZE = 512
ESP_TYPE_GUID = uuid.UUID("c12a7328-f81f-11d2-ba4b-00a0c93ec93b").bytes_le
BASIC_DATA_GUID = uuid.UUID("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7").bytes_le


def make_pe32plus_efi(osrel: bytes | None = None) -> bytes:
    e_lfanew = 0x80
    coff = e_lfanew + 4
    opt = coff + 20
    opt_size = 240
    sec_off = opt + opt_size
    num_sec = 3 if osrel is not None else 1
    data_off = 0x400
    total = data_off + max(len(osrel), 512) if osrel is not None else data_off
    buf = bytearray(total)
    buf[0:2] = b"MZ"
    struct.pack_into("<I", buf, 0x3C, e_lfanew)
    buf[e_lfanew : e_lfanew + 4] = b"PE\0\0"
    struct.pack_into("<H", buf, coff + 0, 0x8664)  # AMD64
    struct.pack_into("<H", buf, coff + 2, num_sec)
    struct.pack_into("<H", buf, coff + 16, opt_size)
    struct.pack_into("<H", buf, opt + 0, 0x020B)  # PE32+
    struct.pack_into("<H", buf, opt + 68, 10)  # IMAGE_SUBSYSTEM_EFI_APPLICATION
    struct.pack_into("<H", buf, coff + 18, 2)
    struct.pack_into("<I", buf, opt + 16, 0x1000)
    struct.pack_into("<II", buf, opt + 56, 0x8000, 512)
    text = sec_off + (num_sec - 1) * 40
    struct.pack_into("<8sIIII", buf, text, b".text", 256, 0x1000, 256, 512)
    struct.pack_into("<I", buf, text + 36, 0x60000020)
    if osrel is not None:
        struct.pack_into("<8sIIII", buf, sec_off + 40, b".linux", 256, 0x2000, 256, 768)
        buf[sec_off : sec_off + 8] = b".osrel\0\0"
        struct.pack_into("<I", buf, sec_off + 8, len(osrel))
        raw_size = ((len(osrel) + 511) // 512) * 512
        struct.pack_into("<I", buf, sec_off + 16, max(raw_size, 512))
        struct.pack_into("<I", buf, sec_off + 20, data_off)
        buf[data_off : data_off + len(osrel)] = osrel
    return bytes(buf)


def write_file(path: str, data: bytes) -> str:
    with open(path, "wb") as f:
        f.write(data)
    return path


dummy_efi = write_file(os.path.join(tmp_dir, "dummy.efi"), make_pe32plus_efi())
uki_efi = write_file(
    os.path.join(tmp_dir, "arch-linux.efi"),
    make_pe32plus_efi(b'NAME="Arch Linux"\nPRETTY_NAME="Arch Linux"\nVERSION_ID=2026.12\n'),
)
bad_pe = write_file(os.path.join(tmp_dir, "corrupt-bad.efi"), b"NOT_A_VALID_PE32_PLUS_FILE")
marker_file = write_file(os.path.join(tmp_dir, "marker.txt"), b"steamos-marker\n")


def run_mtools(*args: str) -> None:
    env = os.environ.copy()
    env["MTOOLS_SKIP_CHECK"] = "1"
    subprocess.run(args, check=True, env=env, stdout=subprocess.DEVNULL)


def make_fat_partition(name: str, size_mib: int, label: str, dirs: list[str], files: list[tuple[str, str]]) -> str:
    part_path = os.path.join(tmp_dir, f"{name}.fat")
    total_bytes = size_mib * 1024 * 1024
    with open(part_path, "wb") as f:
        f.truncate(total_bytes)
    run_mtools("mformat", "-i", part_path, "-v", label, "-c", "1", "::")
    for d in dirs:
        run_mtools("mmd", "-i", part_path, f"::{d}")
    for src, dst in files:
        run_mtools("mcopy", "-i", part_path, src, f"::{dst}")
    return part_path


def build_gpt_disk(out_path: str, disk_uuid_str: str, partitions: list[tuple[bytes, str, str, str]]) -> None:
    # Align each partition on 1 MiB (2048 sectors) boundaries.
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

    # Leave 34 sectors for backup GPT table + header at end of disk.
    total_lbas = cur_lba + 64
    last_usable_lba = total_lbas - 34
    disk_guid = uuid.UUID(disk_uuid_str).bytes_le

    # Build 128-entry GPT partition array (128 * 128 = 16384 bytes = 32 sectors).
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
            0x00010000,  # Revision 1.0
            92,  # HeaderSize
            0,  # HeaderCRC32 placeholder
            0,  # Reserved
            my_lba,
            alt_lba,
            34,  # FirstUsableLBA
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

    # Protective MBR (LBA 0)
    mbr = bytearray(SECTOR_SIZE)
    mbr[446 : 446 + 16] = struct.pack(
        "<BBBBBBBBII",
        0x00,  # boot indicator
        0x00,
        0x02,
        0x00,  # start CHS
        0xEE,  # GPT protective partition type
        0xFF,
        0xFF,
        0xFF,  # end CHS
        1,  # starting LBA
        min(total_lbas - 1, 0xFFFFFFFF),  # size in sectors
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


# Size Host ESP generously for debug deckboot.efi (2 copies + dummy loaders)
deckboot_size_mib = max(1, (os.path.getsize(deckboot_efi) + 1024 * 1024 - 1) // (1024 * 1024))
esp_size_mib = max(8, deckboot_size_mib * 3 + 4)

esp_fat = make_fat_partition(
    "esp",
    esp_size_mib,
    "ESP",
    [
        "/EFI",
        "/EFI/BOOT",
        "/EFI/deckboot",
        "/EFI/steamos",
        "/EFI/Microsoft",
        "/EFI/Microsoft/Boot",
        "/EFI/Linux",
        "/SteamOS",
        "/SteamOS/partsets",
    ],
    [
        (deckboot_efi, "/EFI/BOOT/BOOTX64.EFI"),
        (deckboot_efi, "/EFI/deckboot/deckboot.efi"),
        (dummy_efi, "/EFI/deckboot/prev.efi"),
        (dummy_efi, "/EFI/steamos/steamcl.efi"),
        (dummy_efi, "/EFI/steamos/grubx64.efi"),
        (marker_file, "/SteamOS/partsets/esp"),
        (dummy_efi, "/EFI/Microsoft/Boot/bootmgfw.efi"),
        (uki_efi, "/EFI/Linux/arch-linux.efi"),
        (bad_pe, "/EFI/Linux/corrupt-bad.efi"),
    ],
)

efi_a_fat = make_fat_partition(
    "efi_a",
    4,
    "EFIA",
    ["/EFI", "/EFI/SteamOS", "/EFI/BOOT", "/SteamOS"],
    [
        (marker_file, "/SteamOS/bootconf"),
        (dummy_efi, "/EFI/SteamOS/grubx64.efi"),
        (dummy_efi, "/EFI/BOOT/BOOTX64.EFI"),
    ],
)

efi_b_fat = make_fat_partition(
    "efi_b",
    4,
    "EFIB",
    ["/EFI", "/EFI/SteamOS", "/EFI/Linux", "/SteamOS"],
    [
        (marker_file, "/SteamOS/bootconf"),
        (dummy_efi, "/EFI/SteamOS/grubx64.efi"),
        (dummy_efi, "/EFI/Linux/slot-b-uki.efi"),
    ],
)

usb_fat = make_fat_partition(
    "usb",
    4,
    "LIVEUSB",
    ["/EFI", "/EFI/BOOT"],
    [
        (dummy_efi, "/EFI/BOOT/BOOTX64.EFI"),
    ],
)

build_gpt_disk(
    disk_internal,
    "11111111-1111-4111-8111-111111111111",
    [
        (ESP_TYPE_GUID, "10000000-0000-4000-8000-000000000001", "esp", esp_fat),
        (BASIC_DATA_GUID, "10000000-0000-4000-8000-000000000002", "efi-A", efi_a_fat),
        (BASIC_DATA_GUID, "10000000-0000-4000-8000-000000000003", "efi-B", efi_b_fat),
    ],
)

build_gpt_disk(
    disk_usb,
    "22222222-2222-4222-8222-222222222222",
    [
        (BASIC_DATA_GUID, "20000000-0000-4000-8000-000000000001", "LIVE_USB", usb_fat),
    ],
)
PY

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
  -drive "id=disk_int,if=none,format=raw,file=${DISK_INTERNAL}"
  -device "nvme,serial=deck-nvme,drive=disk_int,bootindex=1"
  -device "qemu-xhci,id=xhci"
  -drive "id=disk_usb,if=none,format=raw,file=${DISK_USB}"
  -device "usb-storage,bus=xhci.0,drive=disk_usb,removable=on"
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
  echo "smoke-discovery: FAIL (QEMU timed out after ${TIMEOUT_SECS}s)" >&2
  dump_diagnostics
  exit 1
fi

if [ "$QEMU_STATUS" -ne 0 ]; then
  echo "smoke-discovery: FAIL (QEMU exited with status ${QEMU_STATUS})" >&2
  dump_diagnostics
  exit 1
fi

awk '/\[SMOKE_FAST_BEGIN\]/{flag=1;next}/\[SMOKE_FAST_END\]/{flag=0}flag' "${CLEAN_LOG}" >"${FAST_LOG}"
awk '/\[SMOKE_DEEP_BEGIN\]/{flag=1;next}/\[SMOKE_DEEP_END\]/{flag=0}flag' "${CLEAN_LOG}" >"${DEEP_LOG}"

require_in() {
  local file="$1"
  local label="$2"
  local pattern="$3"
  if ! grep -Eq -- "$pattern" "$file"; then
    echo "smoke-discovery: FAIL (missing ${label} in $(basename "$file"): /${pattern}/)" >&2
    dump_diagnostics
    exit 1
  fi
}

forbid_target_in() {
  local file="$1"
  local label="$2"
  local pattern="$3"
  if grep -E '^\[TARGET ' "$file" | grep -Eiq -- "$pattern"; then
    echo "smoke-discovery: FAIL (forbidden target ${label} exposed in $(basename "$file"): /${pattern}/)" >&2
    dump_diagnostics
    exit 1
  fi
}

require_in "${CLEAN_LOG}" "DeckBoot banner" "DeckBoot v${VERSION} \\[boot-manager\\]"
require_in "${FAST_LOG}" "Fast scan summary (no ConnectController)" '^\[DISCOVERY\] mode=fast connect_controller=false connected=0 volumes=[1-9][0-9]* excluded_ab=2 targets=[1-9][0-9]*'
require_in "${DEEP_LOG}" "Deep scan summary (with ConnectController)" '^\[DISCOVERY\] mode=deep connect_controller=true connected=[1-9][0-9]* volumes=[1-9][0-9]* excluded_ab=2 targets=4'

for section_log in "${FAST_LOG}" "${DEEP_LOG}"; do
  require_in "${section_log}" "SteamOS target" '^\[TARGET #[0-9]+\] kind=steamos media=internal label="SteamOS" path=\\EFI\\steamos\\steamcl\.efi part_label=esp'
  require_in "${section_log}" "Windows target" '^\[TARGET #[0-9]+\] kind=windows media=internal label="Windows Boot Manager" path=\\EFI\\Microsoft\\Boot\\bootmgfw\.efi part_label=esp'
  require_in "${section_log}" "UAPI UKI target (.osrel)" '^\[TARGET #[0-9]+\] kind=uki media=internal label="Arch Linux" path=\\EFI\\Linux\\arch-linux\.efi part_label=esp detail="2026\.12"'
  require_in "${section_log}" "Invalid PE warning" '^\[DISCOVERY_WARN\] kind=InvalidPeImage .*corrupt-bad\.efi'
  require_in "${section_log}" "Excluded A/B slot warning" '^\[DISCOVERY_WARN\] kind=ExcludedAbSlot'

  forbid_target_in "${section_log}" "efi-A partition" 'part_label=efi-A'
  forbid_target_in "${section_log}" "efi-B partition" 'part_label=efi-B'
  forbid_target_in "${section_log}" "SteamOS secondary GRUB" 'grubx64\.efi'
  forbid_target_in "${section_log}" "slot-b UKI" 'slot-b-uki\.efi'
  forbid_target_in "${section_log}" "DeckBoot self binary" 'deckboot|prev\.efi'
  forbid_target_in "${section_log}" "corrupt PE binary" 'corrupt-bad\.efi'
done

require_in "${DEEP_LOG}" "External USB removable target" '^\[TARGET #[0-9]+\] kind=fallback media=external label="LIVE_USB \(UEFI Fallback\)" path=\\EFI\\BOOT\\BOOTX64\.EFI part_label=LIVE_USB'

echo "smoke-discovery: PASS (NVMe GPT esp+efi-A+efi-B + External USB verified in Fast & Deep scans)"
if [ "$SHOW_OUTPUT" = "1" ]; then
  cat "${CLEAN_LOG}"
fi
