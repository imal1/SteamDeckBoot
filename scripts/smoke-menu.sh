#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
# Feature-specific smoke binaries must never replace the production EFI.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/smoke-${0##*/}"

usage() {
  cat <<'EOF'
Usage: scripts/smoke-menu.sh [options]

Builds deckboot.efi (--features smoke-menu) and runs five end-to-end QEMU/OVMF
interactive menu smoke cases with GOP graphics enabled:
  - Case A (valid \EFI\deckboot\deckboot.toml):
      Renders graphical menu via boot-render on GOP, drives live UEFI input
      over COM1 (Down -> Toggle BootNext -> Deep Scan -> BIOS Setup -> Up ->
      Down -> Confirm Boot), and verifies every render/action transition.
  - Case B1 (corrupted \EFI\deckboot\deckboot.toml):
      Unconditionally degrades to built-in ASCII emergency fallback menu,
      displays the exact parse/version error and discovered targets, navigates
      Down, and confirms booting Windows Boot Manager cleanly.
  - Case B2 (missing \EFI\deckboot\deckboot.toml):
      Unconditionally degrades to built-in ASCII emergency fallback menu,
      displays missing-config reason and discovered targets, and confirms
      booting SteamOS cleanly.

Options:
  --efi <path>      Use a prebuilt .efi binary instead of invoking cargo build
  --profile <p>     Cargo profile: debug or release (default: release)
  --timeout <secs>  Per-case QEMU timeout in seconds (default: 40)
  --show-output     Print full captured serial logs on success
  -h, --help        Show this help message
EOF
}

EFI_PATH=""
PROFILE="release"
TIMEOUT_SECS="40"
SHOW_OUTPUT="0"

require_opt_arg() {
  if [ "$#" -lt 2 ]; then
    echo "smoke-menu: missing value for $1" >&2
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
    --show-output)
      SHOW_OUTPUT="1"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "smoke-menu: unknown argument: $1" >&2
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

QEMU_BIN="$(resolve_qemu || true)"
OVMF_CODE="$(resolve_ovmf_code || true)"
OVMF_VARS="$(resolve_ovmf_vars || true)"

for tool in python3 mformat mmd mcopy; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "smoke-menu: required tool '${tool}' not found in PATH" >&2
    exit 1
  fi
done

if [ -z "$QEMU_BIN" ] || [ ! -x "$QEMU_BIN" ]; then
  echo "smoke-menu: qemu-system-x86_64 not found (set DECKBOOT_QEMU)" >&2
  exit 1
fi
if [ -z "$OVMF_CODE" ] || [ ! -r "$OVMF_CODE" ]; then
  echo "smoke-menu: OVMF code image not found (set DECKBOOT_OVMF_CODE)" >&2
  exit 1
fi
if [ -z "$OVMF_VARS" ] || [ ! -r "$OVMF_VARS" ]; then
  echo "smoke-menu: OVMF vars template not found (set DECKBOOT_OVMF_VARS)" >&2
  exit 1
fi

if [ -z "$EFI_PATH" ]; then
  CARGO_ARGS=(
    build
    --manifest-path "${REPO_ROOT}/Cargo.toml"
    --target x86_64-unknown-uefi
    -p deckboot-efi
    --bin deckboot
    --features smoke-menu
  )
  if [ "$PROFILE" = "release" ]; then
    CARGO_ARGS+=(--release)
  elif [ "$PROFILE" != "debug" ]; then
    echo "smoke-menu: unsupported profile '${PROFILE}' (expected debug or release)" >&2
    exit 2
  fi
  cargo "${CARGO_ARGS[@]}"
  EFI_PATH="${CARGO_TARGET_DIR}/x86_64-unknown-uefi/${PROFILE}/deckboot.efi"
fi

if [ ! -r "$EFI_PATH" ]; then
  echo "smoke-menu: EFI binary not found: ${EFI_PATH}" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/deckboot-menu-smoke.XXXXXX")"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

python3 - "$TMP_DIR" "$EFI_PATH" "$QEMU_BIN" "$OVMF_CODE" "$OVMF_VARS" "$TIMEOUT_SECS" "$SHOW_OUTPUT" <<'PY'
import os
import re
import select
import shutil
import struct
import subprocess
import sys
import time
import uuid
import zlib

tmp_dir, efi_path, qemu_bin, ovmf_code, ovmf_vars, timeout_s, show_output = (
    sys.argv[1],
    sys.argv[2],
    sys.argv[3],
    sys.argv[4],
    sys.argv[5],
    float(sys.argv[6]),
    sys.argv[7] == "1",
)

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
    struct.pack_into("<H", buf, coff + 0, 0x8664)
    struct.pack_into("<H", buf, coff + 2, num_sec)
    struct.pack_into("<H", buf, coff + 16, opt_size)
    struct.pack_into("<H", buf, opt + 0, 0x020B)
    struct.pack_into("<H", buf, opt + 68, 10)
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


def run_mtools(*args: str) -> None:
    env = os.environ.copy()
    env["MTOOLS_SKIP_CHECK"] = "1"
    subprocess.run(args, check=True, env=env, stdout=subprocess.DEVNULL)


def make_fat_partition(
    case_dir: str,
    name: str,
    size_mib: int,
    label: str,
    dirs: list[str],
    files: list[tuple[str, str]],
) -> str:
    part_path = os.path.join(case_dir, f"{name}.fat")
    with open(part_path, "wb") as f:
        f.truncate(size_mib * 1024 * 1024)
    run_mtools("mformat", "-i", part_path, "-v", label, "-c", "1", "::")
    for d in dirs:
        run_mtools("mmd", "-i", part_path, f"::{d}")
    for src, dst in files:
        run_mtools("mcopy", "-i", part_path, src, f"::{dst}")
    return part_path


def build_gpt_disk(
    out_path: str,
    disk_uuid_str: str,
    partitions: list[tuple[bytes, str, str, str]],
) -> None:
    align_lba = 2048
    cur_lba = align_lba
    placed = []
    for type_guid, part_uuid_str, part_label, part_img in partitions:
        size_bytes = os.path.getsize(part_img)
        sectors = size_bytes // SECTOR_SIZE
        start_lba = cur_lba
        end_lba = start_lba + sectors - 1
        placed.append(
            (type_guid, uuid.UUID(part_uuid_str).bytes_le, part_label, part_img, start_lba, end_lba)
        )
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
        "<BBBBBBBBII", 0x00, 0x00, 0x02, 0x00, 0xEE, 0xFF, 0xFF, 0xFF, 1, min(total_lbas - 1, 0xFFFFFFFF)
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


dummy_efi = write_file(os.path.join(tmp_dir, "dummy.efi"), make_pe32plus_efi())
uki_efi = write_file(
    os.path.join(tmp_dir, "arch-linux.efi"),
    make_pe32plus_efi(b'NAME="Arch Linux"\nPRETTY_NAME="Arch Linux"\nVERSION_ID=2026.12\n'),
)
usb_fat = make_fat_partition(
    tmp_dir, "usb", 4, "LIVEUSB", ["/EFI", "/EFI/BOOT", "/EFI/deckboot"],
    [(dummy_efi, "/EFI/BOOT/BOOTX64.EFI"),
     (write_file(os.path.join(tmp_dir,"foreign.toml"), b"schema_version = 1\ntimeout_secs = 1\n"), "/EFI/deckboot/deckboot.toml")]
)
disk_usb = os.path.join(tmp_dir, "disk_usb.img")
build_gpt_disk(
    disk_usb,
    "22222222-2222-4222-8222-222222222222",
    [(BASIC_DATA_GUID, "20000000-0000-4000-8000-000000000001", "LIVE_USB", usb_fat)],
)


def prepare_internal_disk(case_dir: str, config_bytes: bytes | None) -> str:
    deckboot_mib = max(1, (os.path.getsize(efi_path) + 1024 * 1024 - 1) // (1024 * 1024))
    esp_mib = max(8, deckboot_mib * 3 + 4)
    files = [
        (efi_path, "/EFI/BOOT/BOOTX64.EFI"),
        (efi_path, "/EFI/deckboot/deckboot.efi"),
        (dummy_efi, "/EFI/steamos/steamcl.efi"),
        (dummy_efi, "/EFI/Microsoft/Boot/bootmgfw.efi"),
        (uki_efi, "/EFI/Linux/arch-linux.efi"),
    ]
    if os.path.basename(case_dir) == "case_b3_interrupted":
        files.append((write_file(os.path.join(case_dir, "rollback.pending"), b"snap-1"), "/EFI/deckboot/rollback.pending"))
    if config_bytes is not None:
        cfg_file = write_file(os.path.join(case_dir, "deckboot.toml"), config_bytes)
        files.append((cfg_file, "/EFI/deckboot/deckboot.toml"))

    esp_fat = make_fat_partition(
        case_dir,
        "esp",
        esp_mib,
        "ESP",
        [
            "/EFI",
            "/EFI/BOOT",
            "/EFI/deckboot",
            "/EFI/steamos",
            "/EFI/Microsoft",
            "/EFI/Microsoft/Boot",
            "/EFI/Linux",
        ],
        files,
    )
    disk_int = os.path.join(case_dir, "disk_internal.img")
    build_gpt_disk(
        disk_int,
        "11111111-1111-4111-8111-111111111111",
        [(ESP_TYPE_GUID, "10000000-0000-4000-8000-000000000001", "esp", esp_fat)],
    )
    return disk_int


def run_interactive_case(
    case_name: str,
    config_bytes: bytes | None,
    steps: list[tuple[str, bytes | None]],
    required_patterns: list[tuple[str, str]],
) -> str:
    case_dir = os.path.join(tmp_dir, case_name)
    os.makedirs(case_dir, exist_ok=True)
    if case_name == "case_a_reboot":
        disk_int = os.path.join(tmp_dir, "case_a_graphical", "disk_internal.img")
    else:
        disk_int = prepare_internal_disk(case_dir, config_bytes)
    vars_copy = os.path.join(case_dir, "ovmf_vars.fd")
    shutil.copyfile(ovmf_vars, vars_copy)

    cmd = [
        qemu_bin,
        "-machine",
        "q35,accel=kvm:tcg",
        "-m",
        "256M",
        "-vga",
        "std",
        "-display",
        "none",
        "-monitor",
        "none",
        "-net",
        "none",
        "-no-reboot",
        "-serial",
        "stdio",
        "-drive",
        f"if=pflash,format=raw,readonly=on,file={ovmf_code}",
        "-drive",
        f"if=pflash,format=raw,file={vars_copy}",
        "-drive",
        f"id=disk_int,if=none,format=raw,file={disk_int}",
        "-device",
        "nvme,serial=deck-nvme,drive=disk_int,bootindex=1",
        "-device",
        "qemu-xhci,id=xhci",
        "-device",
        "usb-kbd,bus=xhci.0",
        "-drive",
        f"id=disk_usb,if=none,format=raw,file={disk_usb}",
        "-device",
        "usb-storage,bus=xhci.0,drive=disk_usb,removable=on",
    ]

    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        bufsize=0,
    )
    assert proc.stdin is not None and proc.stdout is not None and proc.stderr is not None

    buf = bytearray()
    search_offset = 0
    step_idx = 0
    deadline = time.monotonic() + timeout_s

    try:
        while time.monotonic() < deadline:
            ready, _, _ = select.select([proc.stdout], [], [], 0.1)
            if ready:
                chunk = os.read(proc.stdout.fileno(), 4096)
                if chunk:
                    buf.extend(chunk)
                elif proc.poll() is not None:
                    break

            text = buf.replace(b"\x00", b"").replace(b"\r", b"").decode("latin1", errors="replace")
            while step_idx < len(steps):
                wait_pat, send_bytes = steps[step_idx]
                m = re.search(wait_pat, text[search_offset:], re.MULTILINE)
                if m is None:
                    break
                search_offset += m.end()
                if send_bytes is not None:
                    proc.stdin.write(send_bytes)
                    proc.stdin.flush()
                step_idx += 1

            if proc.poll() is not None and not ready:
                break

        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=5)
            text = buf.replace(b"\x00", b"").replace(b"\r", b"").decode("latin1", errors="replace")
            err = proc.stderr.read().decode("latin1", errors="replace")
            sys.stderr.write(
                f"smoke-menu: FAIL ({case_name} timed out at step {step_idx}/{len(steps)})\n"
                f"--- serial ---\n{text}\n--- stderr ---\n{err}\n"
            )
            sys.exit(1)

        rem = proc.stdout.read()
        if rem:
            buf.extend(rem)
        err = proc.stderr.read().decode("latin1", errors="replace")
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=5)

    text = buf.replace(b"\x00", b"").replace(b"\r", b"").decode("latin1", errors="replace")
    if proc.returncode != 0:
        sys.stderr.write(
            f"smoke-menu: FAIL ({case_name} QEMU exit={proc.returncode})\n"
            f"--- serial ---\n{text}\n--- stderr ---\n{err}\n"
        )
        sys.exit(1)
    if step_idx != len(steps):
        sys.stderr.write(
            f"smoke-menu: FAIL ({case_name} exited early at step {step_idx}/{len(steps)})\n"
            f"--- serial ---\n{text}\n--- stderr ---\n{err}\n"
        )
        sys.exit(1)

    for label, pat in required_patterns:
        if re.search(pat, text, re.MULTILINE) is None:
            sys.stderr.write(
                f"smoke-menu: FAIL ({case_name} missing {label}: /{pat}/)\n"
                f"--- serial ---\n{text}\n"
            )
            sys.exit(1)

    return text


# Case A: Valid TOML config -> graphical render + full interactive navigation (Down, BootNext, DeepScan, BIOS, Up, Down, Confirm)
valid_toml = (
    b'schema_version = 1\n'
    b'timeout_secs = 0\n'
    b'auto_deep_scan = false\n'
    b'rotation = "0"\n'
    b'boot_guard_targets = []\n'
    b'bootnext_targets = []\n'
    b'\n'
    b'[theme]\n'
    b'title = "DeckBoot Graphical"\n'
    b'accent = "#68C4FF"\n'
)
log_a = run_interactive_case(
    "case_a_graphical",
    valid_toml,
    steps=[
        (r"\[MENU_READY\]", b"\x1b[B"),  # Down -> Windows Boot Manager
        (r'\[MENU_RENDER\] mode=graphical .*selected=1 label="Windows Boot Manager"', b"b"),  # Toggle BootNext
        (r'\[MENU_RENDER\] mode=graphical .*label="Windows Boot Manager" bootnext=true', b"r"),  # Deep Scan
        (r"\[MENU_ACTION\] deep_scan targets=4 ", b"f"),  # BIOS Setup
        (r"\[MENU_ACTION\] bios_setup", b"\x1b[A"),  # Up -> SteamOS
        (r'\[MENU_RENDER\] mode=graphical .*selected=0 label="SteamOS"', b"\x1b[B"),  # Down -> Windows
        (r'\[MENU_RENDER\] mode=graphical .*selected=1 label="Windows Boot Manager" bootnext=true', b"\r"),  # Confirm Boot
    ],
    required_patterns=[
        ("graphical config boot", r"\[MENU_BOOT\] config=graphical "),
        ("initial GOP graphical render", r'\[MENU_RENDER\] mode=graphical gop=[0-9]+x[0-9]+ rotation="0 deg" via=(blt|framebuffer) targets=[34] selected=0 label="SteamOS"'),
        ("BootNext toggle", r"\[MENU_INPUT\] event=toggle_bootnext"),
        ("Deep scan found 4 targets", r"\[MENU_ACTION\] deep_scan targets=4 "),
        ("BIOS setup action", r"\[MENU_ACTION\] bios_setup"),
        ("Confirmed BootTarget with BootNext", r'\[MENU_ACTION\] boot target_id=.* label="Windows Boot Manager" path=\\EFI\\Microsoft\\Boot\\bootmgfw\.efi bootnext=true'),
    ],
)

# Reopen the same ESP in a new firmware session to verify the persisted preference.
log_reboot = run_interactive_case(
    "case_a_reboot", None,
    steps=[
        (r"\[MENU_READY\]", b"\x1b[B"),
        (r'\[MENU_RENDER\] mode=graphical .*selected=1 label="Windows Boot Manager"', b"\r"),
    ],
    required_patterns=[
        ("remembered BootNext",r'\[MENU_ACTION\] boot target_id=.* label="Windows Boot Manager" .*bootnext=true'),
    ],
)

# Case B1: Corrupted TOML syntax -> unconditional ASCII emergency fallback
corrupt_toml = b"schema_version = 1\nthis is corrupted\n"
log_b1 = run_interactive_case(
    "case_b1_corrupt_ascii",
    corrupt_toml,
    steps=[
        (r"\[MENU_READY\]", b"\x1b[B"),  # Down -> Windows Boot Manager
        (r'\[MENU_RENDER\] mode=ascii_emergency .*selected=1 label="Windows Boot Manager"', b"\r"),  # Confirm Boot
    ],
    required_patterns=[
        ("corrupt ASCII emergency boot", r'\[MENU_BOOT\] config=ascii_emergency .*reason="Config TOML syntax error at line 2:'),
        ("ASCII fallback banner", r"\[ASCII_LINE\] .*ASCII EMERGENCY FALLBACK MODE"),
        ("ASCII discovered SteamOS", r"\[ASCII_LINE\] > \[1\] SteamOS"),
        ("ASCII discovered Windows", r"\[ASCII_LINE\]   \[2\] Windows Boot Manager"),
        ("Confirmed BootTarget from ASCII fallback", r'\[MENU_ACTION\] boot target_id=.* label="Windows Boot Manager" path=\\EFI\\Microsoft\\Boot\\bootmgfw\.efi bootnext=false'),
    ],
)

# Case B2: Missing TOML -> unconditional ASCII emergency fallback
log_b2 = run_interactive_case(
    "case_b2_missing_ascii",
    None,
    steps=[
        (r"\[MENU_READY\]", b"\r"),  # Confirm default SteamOS immediately
    ],
    required_patterns=[
        ("missing config ASCII emergency boot", r'\[MENU_BOOT\] config=ascii_emergency .*reason="Config missing: \\EFI\\deckboot\\deckboot\.toml"'),
        ("ASCII fallback render on GOP", r'\[MENU_RENDER\] mode=ascii_emergency gop=[0-9]+x[0-9]+ '),
        ("Confirmed SteamOS from missing-config ASCII fallback", r'\[MENU_ACTION\] boot target_id=.* label="SteamOS" path=\\EFI\\steamos\\steamcl\.efi bootnext=false'),
    ],
)

# Case B3: an uncommitted rollback must ignore even a well-formed countdown config.
log_b3 = run_interactive_case(
    "case_b3_interrupted",
    b"schema_version = 1\ntimeout_secs = 1\ndefault_target = 'Windows Boot Manager'\n",
    steps=[(r"\[MENU_READY\]", b"\r")],
    required_patterns=[
        ("pending rollback", r'\[MENU_BOOT\] config=ascii_emergency .*reason="Rollback pending'),
        ("manual boot", r'\[MENU_ACTION\] boot target_id=.* label="SteamOS"'),
    ],
)

print("smoke-menu: PASS (Case A graphical+nav/BootNext/reboot persistence/DeepScan/BIOS + Case B1 corrupt-TOML ASCII fallback + Case B2 missing-TOML ignores USB + Case B3 interrupted rollback ASCII fallback)")
if show_output:
    for title, content in [
        ("CASE A (GRAPHICAL)", log_a),
        ("CASE A (REBOOT)", log_reboot),
        ("CASE B1 (CORRUPT TOML -> ASCII FALLBACK)", log_b1),
        ("CASE B2 (MISSING TOML -> ASCII FALLBACK)", log_b2),
        ("CASE B3 (ROLLBACK PENDING -> ASCII FALLBACK)", log_b3),
    ]:
        print(f"\n=== {title} ===")
        for line in content.splitlines():
            if line.startswith(("[MENU_", "[ASCII_LINE]", "DeckBoot v")):
                print(line)
PY
