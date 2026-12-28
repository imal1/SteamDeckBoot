#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
# Feature-specific smoke binaries must never replace the production EFI.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/smoke-${0##*/}"

usage() {
  cat <<'EOF'
Usage: scripts/smoke-loop-guard.sh [options]

Builds deckboot.efi (--features smoke-loop-guard) and smoke-chainload-target.efi
(--features smoke-chainload-target), and runs four end-to-end QEMU/OVMF
Boot-Loop Guard & interruptible auto-countdown smoke cases:
  - Case 1 (Guarded target auto-countdown + unconfirmed reboot pause + manual clear):
      Boot 1: 1s UEFI EventType::TIMER ticks 2s -> 1s -> 0s, writes valid 128-byte
              \EFI\deckboot\state.bin (PendingConfirm, DKBTSTAT, IEEE CRC-32) on
              Host ESP with zero non-volatile NVRAM writes, and chainloads SteamOS.
      Boot 2: Reboots same disk with unconfirmed state.bin -> automatically pauses
              countdown naming SteamOS, does not auto-boot, disarms state.bin, and
              allows manual selection & boot of Windows (clearing state.bin to Idle).
  - Case 2 (Unguarded third-party target):
      Boot 1 & Boot 2: Auto-countdown boots Windows (not in boot_guard_targets)
              without creating state.bin and never falsely pauses on subsequent boot.
  - Case 3 (Corrupt state.bin on Host ESP):
      Pre-populates corrupt 37-byte state.bin -> pauses countdown safely with
              warning banner, never crashes or auto-boots, allows manual Windows boot,
              and heals state.bin to a valid 128-byte Idle record.
  - Case 4 (Countdown interrupted mid-tick by live input):
      Waits for real-time 1s timer tick (4s -> 3s), sends key 'x' mid-countdown ->
              cancels immediately without unwanted boot or state.bin write, then
              allows manual Windows selection & boot.

Options:
  --profile <p>     Cargo profile: debug or release (default: release)
  --timeout <secs>  Per-boot QEMU timeout in seconds (default: 40)
  --show-output     Print captured serial trace lines on success
  -h, --help        Show this help message
EOF
}

PROFILE="release"
TIMEOUT_SECS="40"
SHOW_OUTPUT="0"

require_opt_arg() {
  if [ "$#" -lt 2 ]; then
    echo "smoke-loop-guard: missing value for $1" >&2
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
    --show-output)
      SHOW_OUTPUT="1"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "smoke-loop-guard: unknown argument: $1" >&2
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
    echo "smoke-loop-guard: required tool '${tool}' not found in PATH" >&2
    exit 1
  fi
done

if [ -z "$QEMU_BIN" ] || [ ! -x "$QEMU_BIN" ]; then
  echo "smoke-loop-guard: qemu-system-x86_64 not found (set DECKBOOT_QEMU)" >&2
  exit 1
fi
if [ -z "$OVMF_CODE" ] || [ ! -r "$OVMF_CODE" ]; then
  echo "smoke-loop-guard: OVMF code image not found (set DECKBOOT_OVMF_CODE)" >&2
  exit 1
fi
if [ -z "$OVMF_VARS" ] || [ ! -r "$OVMF_VARS" ]; then
  echo "smoke-loop-guard: OVMF vars template not found (set DECKBOOT_OVMF_VARS)" >&2
  exit 1
fi

PROFILE_FLAGS=()
if [ "$PROFILE" = "release" ]; then
  PROFILE_FLAGS+=(--release)
elif [ "$PROFILE" != "debug" ]; then
  echo "smoke-loop-guard: unsupported profile '${PROFILE}' (expected debug or release)" >&2
  exit 2
fi

cargo build \
  --manifest-path "${REPO_ROOT}/Cargo.toml" \
  --target x86_64-unknown-uefi \
  -p deckboot-efi \
  --bin deckboot \
  --features smoke-loop-guard \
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
  echo "smoke-loop-guard: missing built EFI binaries" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/deckboot-loop-guard-smoke.XXXXXX")"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

python3 - "$TMP_DIR" "$DECKBOOT_EFI" "$TARGET_EFI" "$QEMU_BIN" "$OVMF_CODE" "$OVMF_VARS" "$TIMEOUT_SECS" "$SHOW_OUTPUT" <<'PY'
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

(
    tmp_dir,
    deckboot_efi,
    target_efi,
    qemu_bin,
    ovmf_code,
    ovmf_vars,
    timeout_s_str,
    show_output_str,
) = sys.argv[1:9]
timeout_s = float(timeout_s_str)
show_output = show_output_str == "1"

SECTOR_SIZE = 512
ESP_START_LBA = 2048
ESP_OFFSET_BYTES = ESP_START_LBA * SECTOR_SIZE
ESP_TYPE_GUID = uuid.UUID("c12a7328-f81f-11d2-ba4b-00a0c93ec93b").bytes_le
ESP_PART_UUID = "10000000-0000-4000-8000-000000000001"
STEAMOS_ID = f"{ESP_PART_UUID}:\\EFI\\STEAMOS\\STEAMCL.EFI"
WINDOWS_ID = f"{ESP_PART_UUID}:\\EFI\\MICROSOFT\\BOOT\\BOOTMGFW.EFI"


def write_file(path: str, data: bytes) -> str:
    with open(path, "wb") as f:
        f.write(data)
    return path


def run_mtools(*args: str, check: bool = True) -> subprocess.CompletedProcess[bytes]:
    env = os.environ.copy()
    env["MTOOLS_SKIP_CHECK"] = "1"
    return subprocess.run(
        args,
        check=check,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )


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
    align_lba = ESP_START_LBA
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


def build_esp_disk(case_dir: str, config_toml: bytes, initial_state_bytes: bytes | None = None) -> str:
    total_efi = os.path.getsize(deckboot_efi) * 2 + os.path.getsize(target_efi) * 2
    esp_mib = max(8, (total_efi + 1024 * 1024 - 1) // (1024 * 1024) * 2 + 4)
    cfg_file = write_file(os.path.join(case_dir, "deckboot.toml"), config_toml)
    files = [
        (deckboot_efi, "/EFI/BOOT/BOOTX64.EFI"),
        (deckboot_efi, "/EFI/deckboot/deckboot.efi"),
        (cfg_file, "/EFI/deckboot/deckboot.toml"),
        (target_efi, "/EFI/steamos/steamcl.efi"),
        (target_efi, "/EFI/Microsoft/Boot/bootmgfw.efi"),
    ]
    if initial_state_bytes is not None:
        st_file = write_file(os.path.join(case_dir, "init_state.bin"), initial_state_bytes)
        files.append((st_file, "/EFI/deckboot/state.bin"))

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
        ],
        files,
    )
    disk_path = os.path.join(case_dir, "disk_esp.img")
    build_gpt_disk(
        disk_path,
        "77777777-7777-4777-8777-777777777777",
        [(ESP_TYPE_GUID, ESP_PART_UUID, "esp", esp_fat)],
    )
    return disk_path


def read_state_bin_from_disk(disk_path: str) -> bytes | None:
    res = run_mtools(
        "mcopy",
        "-i",
        f"{disk_path}@@{ESP_OFFSET_BYTES}",
        "::/EFI/deckboot/state.bin",
        "-",
        check=False,
    )
    if res.returncode != 0:
        return None
    return res.stdout


def parse_state_bin(raw: bytes) -> dict[str, object]:
    assert len(raw) == 128, f"expected 128-byte state.bin, got {len(raw)} bytes"
    assert raw[0:8] == b"DKBTSTAT", f"bad magic: {raw[0:8]!r}"
    version, status, preview_len, flags, _res = struct.unpack_from("<HBBHH", raw, 8)
    assert version == 1, f"bad version: {version}"
    consec, last_uefi, target_hash, boot_seq = struct.unpack_from("<IIQQ", raw, 16)
    stored_crc = struct.unpack_from("<I", raw, 124)[0]
    computed_crc = zlib.crc32(raw[:124]) & 0xFFFFFFFF
    assert stored_crc == computed_crc, (
        f"state.bin CRC-32 mismatch: stored=0x{stored_crc:08X} computed=0x{computed_crc:08X}"
    )
    assert preview_len <= 64
    preview = raw[40 : 40 + preview_len].decode("utf-8")
    return {
        "version": version,
        "status": status,
        "flags": flags,
        "consecutive_unconfirmed": consec,
        "last_uefi_status": last_uefi,
        "target_id_hash": target_hash,
        "boot_sequence": boot_seq,
        "preview": preview,
    }


def run_qemu_boot(
    label: str,
    disk_path: str,
    vars_path: str,
    steps: list[tuple[str, float, bytes | None]],
    required_patterns: list[tuple[str, str]],
    forbidden_patterns: list[tuple[str, str]] | None = None,
) -> str:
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
        f"if=pflash,format=raw,file={vars_path}",
        "-drive",
        f"id=disk_int,if=none,format=raw,file={disk_path}",
        "-device",
        "nvme,serial=deck-nvme,drive=disk_int,bootindex=1",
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
    pending_send_at: float | None = None
    pending_bytes: bytes | None = None
    deadline = time.monotonic() + timeout_s

    try:
        while time.monotonic() < deadline:
            now = time.monotonic()
            if pending_send_at is not None and now >= pending_send_at:
                if pending_bytes is not None:
                    proc.stdin.write(pending_bytes)
                    proc.stdin.flush()
                pending_send_at = None
                pending_bytes = None
                step_idx += 1

            ready, _, _ = select.select([proc.stdout], [], [], 0.05)
            if ready:
                chunk = os.read(proc.stdout.fileno(), 4096)
                if chunk:
                    buf.extend(chunk)
                elif proc.poll() is not None:
                    break

            text = buf.replace(b"\x00", b"").replace(b"\r", b"").decode("latin1", errors="replace")
            if pending_send_at is None and step_idx < len(steps):
                wait_pat, delay_s, send_bytes = steps[step_idx]
                m = re.search(wait_pat, text[search_offset:], re.MULTILINE)
                if m is not None:
                    search_offset += m.end()
                    if delay_s <= 0.0:
                        if send_bytes is not None:
                            proc.stdin.write(send_bytes)
                            proc.stdin.flush()
                        step_idx += 1
                    else:
                        pending_send_at = time.monotonic() + delay_s
                        pending_bytes = send_bytes

            if proc.poll() is not None and not ready:
                break

        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=5)
            text = buf.replace(b"\x00", b"").replace(b"\r", b"").decode("latin1", errors="replace")
            err = proc.stderr.read().decode("latin1", errors="replace")
            sys.stderr.write(
                f"smoke-loop-guard: FAIL ({label} timed out at step {step_idx}/{len(steps)})\n"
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
            f"smoke-loop-guard: FAIL ({label} QEMU exit={proc.returncode})\n"
            f"--- serial ---\n{text}\n--- stderr ---\n{err}\n"
        )
        sys.exit(1)
    if step_idx != len(steps):
        sys.stderr.write(
            f"smoke-loop-guard: FAIL ({label} exited early at step {step_idx}/{len(steps)})\n"
            f"--- serial ---\n{text}\n--- stderr ---\n{err}\n"
        )
        sys.exit(1)

    for desc, pat in required_patterns:
        if re.search(pat, text, re.MULTILINE) is None:
            sys.stderr.write(
                f"smoke-loop-guard: FAIL ({label} missing {desc}: /{pat}/)\n"
                f"--- serial ---\n{text}\n"
            )
            sys.exit(1)

    for desc, pat in forbidden_patterns or []:
        if re.search(pat, text, re.MULTILINE) is not None:
            sys.stderr.write(
                f"smoke-loop-guard: FAIL ({label} forbidden {desc}: /{pat}/)\n"
                f"--- serial ---\n{text}\n"
            )
            sys.exit(1)

    return text


def toml_escape(s: str) -> str:
    return s.replace("\\", "\\\\")


# ==============================================================================
# Case 1: Guarded target auto-countdown -> 128B state.bin written (zero NVRAM)
#         -> simulated unconfirmed second boot -> automatic pause + manual boot
# ==============================================================================
c1_dir = os.path.join(tmp_dir, "case1_guarded")
os.makedirs(c1_dir, exist_ok=True)
c1_toml = (
    f'schema_version = 1\n'
    f'default_target = "{toml_escape(STEAMOS_ID)}"\n'
    f'timeout_secs = 2\n'
    f'auto_deep_scan = false\n'
    f'rotation = "0"\n'
    f'boot_guard_targets = ["{toml_escape(STEAMOS_ID)}"]\n'
    f'bootnext_targets = []\n'
).encode("utf-8")
c1_disk = build_esp_disk(c1_dir, c1_toml)
c1_vars = os.path.join(c1_dir, "ovmf_vars.fd")
shutil.copyfile(ovmf_vars, c1_vars)

log_c1_b1 = run_qemu_boot(
    "case1_boot1_guarded_auto",
    c1_disk,
    c1_vars,
    steps=[],
    required_patterns=[
        ("clean guarded countdown startup", r'\[LOOP_GUARD_STARTUP\] decision=countdown cause=clean timeout=2 held_input=false'),
        ("live 1s timer tick", r'\[LOOP_GUARD_TICK\] remaining=1 banner="Auto-booting SteamOS in 1s - press any key to cancel"'),
        ("guarded auto-boot armed", r'\[LOOP_GUARD_AUTO_BOOT\] target_id=.*\\EFI\\STEAMOS\\STEAMCL\.EFI label="SteamOS" guarded=true armed=true bootnext=false'),
        ("chainload target volatile handoff ok", r'\[CHAINLOAD_TARGET_OK\] .*all_volatile=true'),
    ],
    forbidden_patterns=[
        ("NON_VOLATILE handoff write", r'\[HANDOFF_VAR\].*nv=true'),
        ("unexpected sync error", r'\[LOOP_GUARD_SYNC_ERR\]'),
    ],
)

raw_c1_b1 = read_state_bin_from_disk(c1_disk)
assert raw_c1_b1 is not None, "Case 1 Boot 1 must write /EFI/deckboot/state.bin on Host ESP"
st_c1_b1 = parse_state_bin(raw_c1_b1)
assert st_c1_b1["status"] == 1, f"expected PendingConfirm(1), got {st_c1_b1}"
assert st_c1_b1["flags"] == 0x0003, f"expected GUARDED|AUTO (0x3), got {st_c1_b1}"
assert st_c1_b1["consecutive_unconfirmed"] == 1, f"unexpected streak: {st_c1_b1}"
assert st_c1_b1["boot_sequence"] == 1, f"unexpected seq: {st_c1_b1}"
assert st_c1_b1["preview"] == STEAMOS_ID, f"unexpected preview: {st_c1_b1}"

# Boot 2: Simulate power-cut / crash before OS Boot Guard confirms -> auto-pause!
log_c1_b2 = run_qemu_boot(
    "case1_boot2_unconfirmed_pause",
    c1_disk,
    c1_vars,
    steps=[
        # Wait 2.5s after MENU_READY (longer than timeout_secs=2) to prove NO auto-boot fires, then select Windows
        (r"\[MENU_READY\]", 2.5, b"\x1b[B"),
        (r'\[MENU_RENDER\] mode=graphical .*selected=1 label="Windows Boot Manager"', 0.0, b"\r"),
    ],
    required_patterns=[
        (
            "unconfirmed guarded boot pause",
            r'\[LOOP_GUARD_STARTUP\] decision=paused cause=unconfirmed_guarded_boot timeout=0 held_input=false banner="Boot-Loop Guard paused auto-boot: SteamOS did not confirm previous boot"',
        ),
        ("manual Windows boot allowed", r'\[LOOP_GUARD_MANUAL_BOOT\] .*label="Windows Boot Manager" bootnext=false'),
        ("manual chainload ok", r'\[CHAINLOAD_TARGET_OK\] .*all_volatile=true'),
    ],
    forbidden_patterns=[
        ("forbidden auto-boot when paused", r'\[LOOP_GUARD_AUTO_BOOT\]'),
    ],
)

raw_c1_b2 = read_state_bin_from_disk(c1_disk)
assert raw_c1_b2 is not None, "Case 1 Boot 2 state.bin should exist (cleared to Idle)"
st_c1_b2 = parse_state_bin(raw_c1_b2)
assert st_c1_b2["status"] == 0, f"expected Idle(0) after manual boot clear, got {st_c1_b2}"
assert st_c1_b2["consecutive_unconfirmed"] == 0, f"expected streak=0, got {st_c1_b2}"

# ==============================================================================
# Case 2: Unguarded third-party target -> auto-boots cleanly with zero state.bin
#         write and is NEVER falsely paused on next boot
# ==============================================================================
c2_dir = os.path.join(tmp_dir, "case2_unguarded")
os.makedirs(c2_dir, exist_ok=True)
c2_toml = (
    f'schema_version = 1\n'
    f'default_target = "{toml_escape(WINDOWS_ID)}"\n'
    f'timeout_secs = 2\n'
    f'auto_deep_scan = false\n'
    f'rotation = "0"\n'
    f'boot_guard_targets = ["{toml_escape(STEAMOS_ID)}"]\n'
    f'bootnext_targets = []\n'
).encode("utf-8")
c2_disk = build_esp_disk(c2_dir, c2_toml)
c2_vars = os.path.join(c2_dir, "ovmf_vars.fd")
shutil.copyfile(ovmf_vars, c2_vars)

log_c2_b1 = run_qemu_boot(
    "case2_boot1_unguarded_auto",
    c2_disk,
    c2_vars,
    steps=[],
    required_patterns=[
        ("clean unguarded countdown", r'\[LOOP_GUARD_STARTUP\] decision=countdown cause=clean timeout=2'),
        ("unguarded auto-boot does not arm", r'\[LOOP_GUARD_AUTO_BOOT\] target_id=.*\\EFI\\MICROSOFT\\BOOT\\BOOTMGFW\.EFI label="Windows Boot Manager" guarded=false armed=false bootnext=false'),
        ("chainload target ok", r'\[CHAINLOAD_TARGET_OK\] .*all_volatile=true'),
    ],
)
assert read_state_bin_from_disk(c2_disk) is None, "Case 2 unguarded target must NOT write state.bin"

log_c2_b2 = run_qemu_boot(
    "case2_boot2_unguarded_no_false_pause",
    c2_disk,
    c2_vars,
    steps=[],
    required_patterns=[
        ("second boot still starts countdown cleanly", r'\[LOOP_GUARD_STARTUP\] decision=countdown cause=clean timeout=2'),
        ("second unguarded auto-boot succeeds", r'\[LOOP_GUARD_AUTO_BOOT\] target_id=.*\\EFI\\MICROSOFT\\BOOT\\BOOTMGFW\.EFI label="Windows Boot Manager" guarded=false armed=false bootnext=false'),
        ("chainload target ok", r'\[CHAINLOAD_TARGET_OK\] .*all_volatile=true'),
    ],
)

# ==============================================================================
# Case 3: Corrupt state.bin bytes on Host ESP -> pauses countdown safely with
#         warning banner, allows manual boot, and heals state.bin to 128B Idle
# ==============================================================================
c3_dir = os.path.join(tmp_dir, "case3_corrupt")
os.makedirs(c3_dir, exist_ok=True)
c3_disk = build_esp_disk(
    c3_dir,
    c1_toml,
    initial_state_bytes=b"CORRUPT_STATE_BYTES_1234567890_XXXXXX",
)
c3_vars = os.path.join(c3_dir, "ovmf_vars.fd")
shutil.copyfile(ovmf_vars, c3_vars)

log_c3 = run_qemu_boot(
    "case3_corrupt_state_bin",
    c3_disk,
    c3_vars,
    steps=[
        (r"\[MENU_READY\]", 2.5, b"\x1b[B"),
        (r'\[MENU_RENDER\] mode=graphical .*selected=1 label="Windows Boot Manager"', 0.0, b"\r"),
    ],
    required_patterns=[
        ("corrupt state.bin pause", r'\[LOOP_GUARD_STARTUP\] decision=paused cause=corrupt_state_bin timeout=0 .*banner="Boot-Loop Guard paused auto-boot: state\.bin corrupt'),
        ("manual Windows boot ok", r'\[LOOP_GUARD_MANUAL_BOOT\] .*label="Windows Boot Manager"'),
        ("chainload target ok", r'\[CHAINLOAD_TARGET_OK\] .*all_volatile=true'),
    ],
    forbidden_patterns=[
        ("forbidden auto-boot on corrupt state", r'\[LOOP_GUARD_AUTO_BOOT\]'),
    ],
)

raw_c3 = read_state_bin_from_disk(c3_disk)
assert raw_c3 is not None, "Case 3 manual boot should heal corrupt state.bin"
st_c3 = parse_state_bin(raw_c3)
assert st_c3["status"] == 0, f"expected healed Idle(0), got {st_c3}"

# ==============================================================================
# Case 4: Live countdown interrupted mid-tick by input -> cancels immediately
#         without unwanted boot or state.bin write
# ==============================================================================
c4_dir = os.path.join(tmp_dir, "case4_interrupt")
os.makedirs(c4_dir, exist_ok=True)
c4_toml = (
    f'schema_version = 1\n'
    f'default_target = "{toml_escape(STEAMOS_ID)}"\n'
    f'timeout_secs = 4\n'
    f'auto_deep_scan = false\n'
    f'rotation = "0"\n'
    f'boot_guard_targets = ["{toml_escape(STEAMOS_ID)}"]\n'
    f'bootnext_targets = []\n'
).encode("utf-8")
c4_disk = build_esp_disk(c4_dir, c4_toml)
c4_vars = os.path.join(c4_dir, "ovmf_vars.fd")
shutil.copyfile(ovmf_vars, c4_vars)

log_c4 = run_qemu_boot(
    "case4_interrupt_countdown",
    c4_disk,
    c4_vars,
    steps=[
        # Wait for real 1s tick from 4s -> 3s, then immediately send an unmapped key ('x')
        # so OVMF TerminalDxe delivers it immediately without ANSI ESC disambiguation delay.
        (r'\[LOOP_GUARD_TICK\] remaining=3 ', 0.0, b"x"),
        # Wait 2.5s after cancellation to prove no auto-boot fires, then navigate Down + Enter
        (r'\[LOOP_GUARD_CANCELLED\] event=cancel_countdown remaining=none', 2.5, b"\x1b[B"),
        (r'\[MENU_RENDER\] mode=graphical .*selected=1 label="Windows Boot Manager"', 0.0, b"\r"),
    ],
    required_patterns=[
        ("clean 4s countdown startup", r'\[LOOP_GUARD_STARTUP\] decision=countdown cause=clean timeout=4'),
        ("live tick 3s observed", r'\[LOOP_GUARD_TICK\] remaining=3 banner="Auto-booting SteamOS in 3s - press any key to cancel"'),
        ("cancelled immediately", r'\[LOOP_GUARD_CANCELLED\] event=cancel_countdown remaining=none'),
        ("manual Windows boot after cancel", r'\[LOOP_GUARD_MANUAL_BOOT\] .*label="Windows Boot Manager"'),
        ("chainload target ok", r'\[CHAINLOAD_TARGET_OK\] .*all_volatile=true'),
    ],
    forbidden_patterns=[
        ("forbidden auto-boot after cancel", r'\[LOOP_GUARD_AUTO_BOOT\]'),
        ("countdown should cancel before reaching 1s", r'\[LOOP_GUARD_TICK\] remaining=1 '),
    ],
)
assert read_state_bin_from_disk(c4_disk) is None, "Case 4 cancelled countdown must NOT write state.bin"

print(
    "smoke-loop-guard: PASS "
    "(Case 1 guarded 128B state.bin + unconfirmed pause + manual clear; "
    "Case 2 unguarded zero-false-pause; "
    "Case 3 corrupt state.bin safe pause + heal; "
    "Case 4 live 1s countdown interrupted mid-tick)"
)

if show_output:
    for title, content in [
        ("CASE 1 BOOT 1 (GUARDED AUTO-BOOT -> 128B state.bin)", log_c1_b1),
        ("CASE 1 BOOT 2 (UNCONFIRMED REBOOT -> PAUSE -> MANUAL BOOT)", log_c1_b2),
        ("CASE 2 BOOT 1 (UNGUARDED AUTO-BOOT)", log_c2_b1),
        ("CASE 2 BOOT 2 (UNGUARDED NO FALSE PAUSE)", log_c2_b2),
        ("CASE 3 (CORRUPT state.bin SAFE PAUSE + MANUAL HEAL)", log_c3),
        ("CASE 4 (COUNTDOWN INTERRUPTED MID-TICK)", log_c4),
    ]:
        print(f"\n=== {title} ===")
        for line in content.splitlines():
            if line.startswith(("[LOOP_GUARD_", "[CHAINLOAD_TARGET_", "[MENU_READY]", "[MENU_ACTION]")):
                print(line)
PY
