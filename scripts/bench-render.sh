#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"

ITERATIONS="15"
KEEP_DIR=""
TIMEOUT_SECS="60"

usage() {
  cat <<'EOF'
Usage: scripts/bench-render.sh [options]

Reproducibly benchmarks tiny-skia vs vello_cpu in DeckBoot's no_std Shared Render Core:
  1. Measures x86_64-unknown-uefi PE (.efi) binary sizes (standard release & LTO+strip):
     baseline vs +tiny-skia vs +vello_cpu (with fearless_simd disable_dispatch_* cfgs)
  2. Runs host single-core full-frame and interactive partial-redraw benchmarks
  3. Boots both tiny-skia and vello_cpu render-bench.efi binaries in single-core QEMU/OVMF
     at 1280x800 GOP resolution, captures QMP screendump PPMs, and verifies:
       - Byte-for-byte RGBA SHA-256 identity between UEFI and host (full & partial redraw)
       - Pixel-for-pixel exact match (0 mismatches / 1,024,000 pixels) on QEMU screendumps

Options:
  --iterations <n>    Host warm benchmark iterations (default: 15)
  --keep-dir <path>   Copy captured host/QEMU PPMs & serial logs to <path>
  --timeout <secs>    Per-QEMU run timeout in seconds (default: 60)
  -h, --help          Show this help message
EOF
}

require_opt_arg() {
  if [ "$#" -lt 2 ]; then
    echo "bench-render: missing value for $1" >&2
    usage >&2
    exit 2
  fi
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --iterations)
      require_opt_arg "$@"
      ITERATIONS="$2"
      shift 2
      ;;
    --keep-dir)
      require_opt_arg "$@"
      KEEP_DIR="$2"
      shift 2
      ;;
    --timeout)
      require_opt_arg "$@"
      TIMEOUT_SECS="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "bench-render: unknown argument: $1" >&2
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

if [ -z "$QEMU_BIN" ] || [ ! -x "$QEMU_BIN" ]; then
  echo "bench-render: qemu-system-x86_64 not found (set DECKBOOT_QEMU)" >&2
  exit 1
fi
if [ -z "$OVMF_CODE" ] || [ ! -r "$OVMF_CODE" ]; then
  echo "bench-render: OVMF code image not found (set DECKBOOT_OVMF_CODE)" >&2
  exit 1
fi
if [ -z "$OVMF_VARS" ] || [ ! -r "$OVMF_VARS" ]; then
  echo "bench-render: OVMF vars template not found (set DECKBOOT_OVMF_VARS)" >&2
  exit 1
fi
if ! command -v python3 >/dev/null 2>&1; then
  echo "bench-render: python3 is required for QMP screendump capture" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/deckboot-render-bench.XXXXXX")"
QEMU_PID=""

stop_qemu_if_running() {
  if [ -n "${QEMU_PID:-}" ] && kill -0 "$QEMU_PID" 2>/dev/null; then
    kill "$QEMU_PID" 2>/dev/null || true
    local waited=0
    while kill -0 "$QEMU_PID" 2>/dev/null && [ "$waited" -lt 20 ]; do
      sleep 0.1
      waited=$((waited + 1))
    done
    if kill -0 "$QEMU_PID" 2>/dev/null; then
      kill -9 "$QEMU_PID" 2>/dev/null || true
    fi
    wait "$QEMU_PID" 2>/dev/null || true
  fi
  QEMU_PID=""
}

cleanup() {
  stop_qemu_if_running
  if [ -n "$KEEP_DIR" ] && [ -d "$TMP_DIR" ]; then
    find "$TMP_DIR" -type s -delete 2>/dev/null || true
    rm -rf "${TMP_DIR}/_bins"
    mkdir -p "$KEEP_DIR"
    cp -a "${TMP_DIR}/." "${KEEP_DIR}/"
  fi
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

# fearless_simd 1.4.0 triggers an LLVM codegen crash on x86_64-unknown-uefi (+soft-float,-sse)
# unless all x86 SIMD dispatch arms are disabled via these four cfg flags.
VELLO_UEFI_RUSTFLAGS="--cfg disable_dispatch_sse2 --cfg disable_dispatch_sse4_2 --cfg disable_dispatch_avx2 --cfg disable_dispatch_avx512"

cd "$REPO_ROOT"

extract_field() {
  local line="$1"
  local key="$2"
  printf '%s\n' "$line" | tr ' ' '\n' | awk -F'=' -v k="$key" '$1 == k { print $2; exit }'
}

build_uefi_variant() {
  local label="$1"
  local features="$2"
  local out_efi="$3"
  local mode="$4"
  local extra_rustflags="$5"

  local env_args=()
  if [ "$mode" = "lto-strip" ]; then
    env_args+=(
      "CARGO_PROFILE_RELEASE_LTO=fat"
      "CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1"
      "CARGO_PROFILE_RELEASE_STRIP=symbols"
    )
  fi
  if [ -n "$extra_rustflags" ]; then
    env_args+=("CARGO_TARGET_X86_64_UNKNOWN_UEFI_RUSTFLAGS=${extra_rustflags}")
  fi

  env "${env_args[@]}" cargo build \
    --target x86_64-unknown-uefi \
    --release \
    -p deckboot-efi \
    --bin render-bench \
    --no-default-features \
    --features "$features" \
    >/dev/null

  cp "${REPO_ROOT}/target/x86_64-unknown-uefi/release/render-bench.efi" "$out_efi"
  local bytes
  bytes="$(stat -c '%s' "$out_efi")"
  printf 'EFI_SIZE mode=%s variant=%s bytes=%s kib=%.1f\n' \
    "$mode" "$label" "$bytes" "$(awk -v b="$bytes" 'BEGIN { printf "%.1f", b / 1024.0 }')"
}

run_qemu_bench() {
  local backend="$1"
  local efi_path="$2"
  local out_file="$3"
  local run_dir="${TMP_DIR}/qemu_${backend}"
  local serial_log="${run_dir}/serial.log"
  local qemu_err="${run_dir}/qemu.err"
  local qmp_sock="${run_dir}/qmp.sock"
  local ppm_out="${run_dir}/qemu_${backend}.ppm"
  local vars_copy="${run_dir}/ovmf_vars.fd"
  local esp_dir="${run_dir}/esp"

  mkdir -p "${esp_dir}/EFI/BOOT"
  cp "$OVMF_VARS" "$vars_copy"
  chmod 0644 "$vars_copy"
  cp "$efi_path" "${esp_dir}/EFI/BOOT/BOOTX64.EFI"
  : >"$serial_log"

  "$QEMU_BIN" \
    -machine q35,accel=kvm:tcg \
    -smp 1 \
    -m 256M \
    -display none \
    -vga none \
    -device bochs-display,xres=1280,yres=800 \
    -net none \
    -no-reboot \
    -qmp "unix:${qmp_sock},server=on,wait=off" \
    -serial "file:${serial_log}" \
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}" \
    -drive "if=pflash,format=raw,file=${vars_copy}" \
    -drive "format=raw,file=fat:rw:${esp_dir}" \
    </dev/null >/dev/null 2>"${qemu_err}" &
  QEMU_PID=$!

  set +e
  python3 - "$serial_log" "$qmp_sock" "$ppm_out" "$TIMEOUT_SECS" <<'PY'
import json
import os
import socket
import sys
import time

serial_log, qmp_sock, ppm_out, timeout_s = sys.argv[1], sys.argv[2], sys.argv[3], float(sys.argv[4])
deadline = time.monotonic() + timeout_s

def read_serial():
    if not os.path.exists(serial_log):
        return ""
    with open(serial_log, "rb") as f:
        return f.read().replace(b"\x00", b"").decode("latin1", errors="replace")

while time.monotonic() < deadline:
    text = read_serial()
    if "UEFI_BENCH_FRAME_ERROR" in text:
        sys.stderr.write("QEMU reported UEFI_BENCH_FRAME_ERROR\n")
        sys.exit(2)
    if "UEFI_BENCH_FRAME_READY" in text:
        break
    time.sleep(0.05)
else:
    sys.stderr.write(f"Timed out waiting for UEFI_BENCH_FRAME_READY after {timeout_s}s\n")
    sys.exit(3)

# Wait briefly for QMP socket to appear if needed
while time.monotonic() < deadline and not os.path.exists(qmp_sock):
    time.sleep(0.02)

sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
sock.settimeout(10.0)
sock.connect(qmp_sock)
f = sock.makefile("rwb", buffering=0)

def recv_json():
    while True:
        line = f.readline()
        if not line:
            raise RuntimeError("QMP closed unexpectedly")
        msg = json.loads(line.decode("utf-8"))
        if "event" in msg:
            continue
        return msg

def send_cmd(cmd):
    f.write((json.dumps(cmd) + "\n").encode("utf-8"))
    return recv_json()

# Initial QMP greeting
_greeting = recv_json()
cap_resp = send_cmd({"execute": "qmp_capabilities"})
if "error" in cap_resp:
    raise RuntimeError(f"qmp_capabilities failed: {cap_resp}")

dump_resp = send_cmd({"execute": "screendump", "arguments": {"filename": ppm_out}})
if "error" in dump_resp:
    raise RuntimeError(f"screendump failed: {dump_resp}")

try:
    send_cmd({"execute": "quit"})
except Exception:
    pass
sock.close()
PY
  local py_status=$?
  set -e

  if [ "$py_status" -ne 0 ]; then
    stop_qemu_if_running
  elif [ -n "${QEMU_PID:-}" ] && kill -0 "$QEMU_PID" 2>/dev/null; then
    local grace=0
    while kill -0 "$QEMU_PID" 2>/dev/null && [ "$grace" -lt 30 ]; do
      sleep 0.1
      grace=$((grace + 1))
    done
    stop_qemu_if_running
  else
    wait "$QEMU_PID" 2>/dev/null || true
    QEMU_PID=""
  fi
  rm -f "$qmp_sock"

  if [ "$py_status" -ne 0 ]; then
    echo "bench-render: QEMU capture failed for ${backend} (status ${py_status})" >&2
    echo "--- serial log ---" >&2
    tr -d '\000\r' <"$serial_log" >&2 || true
    if [ -s "$qemu_err" ]; then
      echo "--- qemu stderr ---" >&2
      cat "$qemu_err" >&2
    fi
    exit 1
  fi

  tr -d '\000\r' <"$serial_log" | grep -E '^UEFI_BENCH' >"$out_file"
}

echo "==> [1/4] Building & measuring UEFI PE (.efi) binary sizes (standard release)"
build_uefi_variant "baseline" "render-bench" "${TMP_DIR}/baseline_std.efi" "release" ""
build_uefi_variant "tiny-skia" "bench-tiny-skia" "${TMP_DIR}/tiny_skia_std.efi" "release" ""
build_uefi_variant "vello_cpu" "bench-vello-cpu" "${TMP_DIR}/vello_cpu_std.efi" "release" "$VELLO_UEFI_RUSTFLAGS"

echo "==> [2/4] Building & measuring UEFI PE (.efi) binary sizes (LTO=fat + strip=symbols)"
build_uefi_variant "baseline" "render-bench" "${TMP_DIR}/baseline_lto.efi" "lto-strip" ""
build_uefi_variant "tiny-skia" "bench-tiny-skia" "${TMP_DIR}/tiny_skia_lto.efi" "lto-strip" ""
build_uefi_variant "vello_cpu" "bench-vello-cpu" "${TMP_DIR}/vello_cpu_lto.efi" "lto-strip" "$VELLO_UEFI_RUSTFLAGS"

echo "==> [3/4] Running host single-core benchmarks & generating host golden PPMs"
mkdir -p "${TMP_DIR}/_bins"
cargo build --release -p boot-render --all-features --example host_bench >/dev/null
HOST_BIN="${TMP_DIR}/_bins/host_bench_all"
cp "${REPO_ROOT}/target/release/examples/host_bench" "$HOST_BIN"

HOST_TS_LINE="$("$HOST_BIN" --backend tiny-skia --iterations "$ITERATIONS" --dump-ppm "${TMP_DIR}/host_tiny-skia.ppm")"
echo "$HOST_TS_LINE"

HOST_VC_LINE="$("$HOST_BIN" --backend vello_cpu --iterations "$ITERATIONS" --dump-ppm "${TMP_DIR}/host_vello_cpu.ppm")"
echo "$HOST_VC_LINE"

"$HOST_BIN" --compare-backends

echo "--- Host tiny-skia (std + simd, gpui-fast feature-unified parity check) ---"
cargo build --release -p boot-render --features "tiny-skia/std,tiny-skia/simd" --example host_bench >/dev/null
HOST_SIMD_BIN="${TMP_DIR}/_bins/host_bench_simd"
cp "${REPO_ROOT}/target/release/examples/host_bench" "$HOST_SIMD_BIN"

HOST_TS_SIMD_LINE="$("$HOST_SIMD_BIN" --backend tiny-skia --iterations "$ITERATIONS")"
echo "STD_SIMD ${HOST_TS_SIMD_LINE}"

SCALAR_FULL_SHA="$(extract_field "$HOST_TS_LINE" "full_sha256")"
SCALAR_SEL1_SHA="$(extract_field "$HOST_TS_LINE" "select1_sha256")"
SIMD_FULL_SHA="$(extract_field "$HOST_TS_SIMD_LINE" "full_sha256")"
SIMD_SEL1_SHA="$(extract_field "$HOST_TS_SIMD_LINE" "select1_sha256")"

if [ "$SCALAR_FULL_SHA" != "$SIMD_FULL_SHA" ] || [ "$SCALAR_SEL1_SHA" != "$SIMD_SEL1_SHA" ]; then
  echo "bench-render: FAIL (tiny-skia std+simd SHA-256 drift vs scalar: full ${SIMD_FULL_SHA} vs ${SCALAR_FULL_SHA}, select1 ${SIMD_SEL1_SHA} vs ${SCALAR_SEL1_SHA})" >&2
  exit 1
fi
echo "SHA256_MATCH_STD_SIMD backend=tiny-skia full=EXACT select1=EXACT sha256=${SIMD_FULL_SHA}"

echo "==> [4/4] Running single-core QEMU/OVMF 1280x800 benchmarks & pixel-for-pixel screenshot checks"
verify_backend_e2e() {
  local backend="$1"
  local efi_path="$2"
  local host_line="$3"

  echo "--- QEMU/OVMF run: ${backend} ---"
  local uefi_out_file="${TMP_DIR}/qemu_${backend}_bench.out"
  run_qemu_bench "$backend" "$efi_path" "$uefi_out_file"
  cat "$uefi_out_file"

  local uefi_line
  uefi_line="$(awk -v pat="^UEFI_BENCH backend=${backend} " '!found && $0 ~ pat { print; found = 1 }' "$uefi_out_file")"
  if [ -z "$uefi_line" ]; then
    echo "bench-render: missing UEFI_BENCH line for ${backend}" >&2
    exit 1
  fi

  local host_full_sha host_sel1_sha uefi_full_sha uefi_sel1_sha uefi_partial_ok
  host_full_sha="$(extract_field "$host_line" "full_sha256")"
  host_sel1_sha="$(extract_field "$host_line" "select1_sha256")"
  uefi_full_sha="$(extract_field "$uefi_line" "full_sha256")"
  uefi_sel1_sha="$(extract_field "$uefi_line" "select1_sha256")"
  uefi_partial_ok="$(extract_field "$uefi_line" "partial_matches_full")"

  if [ "$uefi_partial_ok" != "true" ]; then
    echo "bench-render: FAIL (${backend} UEFI partial redraw did not match full render)" >&2
    exit 1
  fi
  if [ "$host_full_sha" != "$uefi_full_sha" ]; then
    echo "bench-render: FAIL (${backend} full-frame RGBA SHA-256 mismatch: host=${host_full_sha} uefi=${uefi_full_sha})" >&2
    exit 1
  fi
  if [ "$host_sel1_sha" != "$uefi_sel1_sha" ]; then
    echo "bench-render: FAIL (${backend} partial-redraw RGBA SHA-256 mismatch: host=${host_sel1_sha} uefi=${uefi_sel1_sha})" >&2
    exit 1
  fi
  echo "SHA256_MATCH backend=${backend} full=EXACT select1=EXACT sha256=${uefi_full_sha}"

  "$HOST_BIN" --backend "$backend" --iterations 1 --compare-ppm "${TMP_DIR}/qemu_${backend}/qemu_${backend}.ppm" | grep -E '^PIXEL_COMPARE'
}

verify_backend_e2e "tiny-skia" "${TMP_DIR}/tiny_skia_lto.efi" "$HOST_TS_LINE"
verify_backend_e2e "vello_cpu" "${TMP_DIR}/vello_cpu_lto.efi" "$HOST_VC_LINE"

echo "==> All render backend benchmarks and QEMU/OVMF 1280x800 pixel-identity proofs PASSED."
