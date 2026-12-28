#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"

VARLINKCTL="${VARLINKCTL:-/usr/bin/varlinkctl}"
if [ ! -x "$VARLINKCTL" ]; then
  echo "smoke-helper-varlink: varlinkctl not found at $VARLINKCTL" >&2
  exit 1
fi

cd "$REPO_ROOT"

HELPER_BIN="${REPO_ROOT}/target/debug/deckboot-helper"
if [ ! -x "$HELPER_BIN" ]; then
  cargo build -p deckboot-helper
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/deckboot-helper-smoke.XXXXXX")"
HELPER_PID=""

cleanup() {
  if [ -n "${HELPER_PID}" ] && kill -0 "${HELPER_PID}" 2>/dev/null; then
    kill -TERM "${HELPER_PID}" 2>/dev/null || true
    wait "${HELPER_PID}" 2>/dev/null || true
  fi
  rm -rf "${TMP_DIR}"
}
trap cleanup EXIT

SANDBOX="${TMP_DIR}/sandbox"
SOCK="${TMP_DIR}/helper.sock"
SOCK_ADDR="unix:${SOCK}"

mkdir -p \
  "${SANDBOX}/efivars" \
  "${SANDBOX}/esp/EFI/BOOT" \
  "${SANDBOX}/esp/EFI/steamos" \
  "${SANDBOX}/esp/EFI/Microsoft/Boot" \
  "${SANDBOX}/opt/deckboot" \
  "${SANDBOX}/etc/systemd/system"

# Plant native OS EFI files for strict zero-overwrite verification
printf 'ORIGINAL_BOOTX64_SMOKE_PAYLOAD' > "${SANDBOX}/esp/EFI/BOOT/BOOTX64.EFI"
printf 'ORIGINAL_STEAMCL_SMOKE_PAYLOAD' > "${SANDBOX}/esp/EFI/steamos/steamcl.efi"
printf 'ORIGINAL_BOOTMGFW_SMOKE_PAYLOAD' > "${SANDBOX}/esp/EFI/Microsoft/Boot/bootmgfw.efi"

HASH_BOOTX64_BEFORE="$(sha256sum "${SANDBOX}/esp/EFI/BOOT/BOOTX64.EFI" | awk '{print $1}')"
HASH_STEAMCL_BEFORE="$(sha256sum "${SANDBOX}/esp/EFI/steamos/steamcl.efi" | awk '{print $1}')"
HASH_BOOTMGFW_BEFORE="$(sha256sum "${SANDBOX}/esp/EFI/Microsoft/Boot/bootmgfw.efi" | awk '{print $1}')"

# Seed sandbox efivars (SecureBoot=0, Boot0001=SteamOS, BootOrder=[0x0001]) and staged PE32+ EFI
STAGED_EFI="${TMP_DIR}/deckboot.efi"
if [ -f "${REPO_ROOT}/target/x86_64-unknown-uefi/debug/deckboot.efi" ]; then
  cp "${REPO_ROOT}/target/x86_64-unknown-uefi/debug/deckboot.efi" "${STAGED_EFI}"
fi

python3 - "${SANDBOX}/efivars" "${STAGED_EFI}" <<'PY'
import os, struct, sys, uuid

efivars_dir, staged_efi = sys.argv[1], sys.argv[2]
GLOBAL_GUID = "8be4df61-93ca-11d2-aa0d-00e098032b8c"
BS_RT = 0x00000006
NV_BS_RT = 0x00000007

def write_var(name, attrs, payload):
    with open(os.path.join(efivars_dir, f"{name}-{GLOBAL_GUID}"), "wb") as f:
        f.write(struct.pack("<I", attrs) + payload)

# SecureBoot = 0 (disabled)
write_var("SecureBoot", BS_RT, b"\x00")

# Boot0001 = SteamOS (\EFI\steamos\steamcl.efi on GPT ESP)
esp_guid_le = uuid.UUID("e612f95e-1111-4222-8333-444455556666").bytes_le
hd_node = struct.pack("<BBHIQQ16sBB", 0x04, 0x01, 42, 1, 2048, 524288, esp_guid_le, 0x02, 0x02)
fp_utf16 = "\\EFI\\steamos\\steamcl.efi\0".encode("utf-16le")
fp_node = struct.pack("<BBH", 0x04, 0x04, 4 + len(fp_utf16)) + fp_utf16
end_node = bytes([0x7F, 0xFF, 0x04, 0x00])
fp_list = hd_node + fp_node + end_node
desc = "SteamOS\0".encode("utf-16le")
boot0001 = struct.pack("<IH", 1, len(fp_list)) + desc + fp_list
write_var("Boot0001", NV_BS_RT, boot0001)

# BootOrder = [0x0001]
write_var("BootOrder", NV_BS_RT, struct.pack("<H", 0x0001))

# Fallback minimal valid x86_64 UEFI PE32+ image if target/x86_64-unknown-uefi/debug/deckboot.efi absent
if not os.path.exists(staged_efi):
    buf = bytearray(512)
    pe_off = 0x80
    opt_off = pe_off + 24
    buf[0:2] = b"MZ"
    struct.pack_into("<I", buf, 0x3C, pe_off)
    buf[pe_off:pe_off+4] = b"PE\0\0"
    struct.pack_into("<H", buf, pe_off + 4, 0x8664)
    struct.pack_into("<H", buf, pe_off + 20, 0x0070)
    struct.pack_into("<H", buf, opt_off, 0x020B)
    struct.pack_into("<H", buf, opt_off + 68, 10)
    with open(staged_efi, "wb") as f:
        f.write(buf)
PY

echo "==> Starting deckboot-helper Varlink server in isolated sandbox"
"${HELPER_BIN}" serve \
  --socket "${SOCK}" \
  --sandbox-root "${SANDBOX}" \
  --idle-timeout-secs 30 &
HELPER_PID="$!"

for _ in $(seq 1 50); do
  [ -S "${SOCK}" ] && break
  sleep 0.05
done
if [ ! -S "${SOCK}" ]; then
  echo "smoke-helper-varlink: socket ${SOCK} did not appear" >&2
  exit 1
fi

echo "==> [1/6] varlinkctl info"
INFO_OUT="$("${VARLINKCTL}" info "${SOCK_ADDR}")"
echo "${INFO_OUT}"
grep -q "io.deckboot.Helper" <<<"${INFO_OUT}"

echo "==> [2/6] varlinkctl introspect io.deckboot.Helper"
INTRO_OUT="$("${VARLINKCTL}" introspect "${SOCK_ADDR}" io.deckboot.Helper)"
echo "${INTRO_OUT}"
for m in GetStatus RunPreflight Install Uninstall SetBootGuard WriteConfig; do
  grep -q "method ${m}" <<<"${INTRO_OUT}"
done

echo "==> [3/6] varlinkctl call GetStatus & RunPreflight"
STATUS_OUT="$("${VARLINKCTL}" call "${SOCK_ADDR}" io.deckboot.Helper.GetStatus '{}')"
PREFLIGHT_OUT="$("${VARLINKCTL}" call "${SOCK_ADDR}" io.deckboot.Helper.RunPreflight '{}')"
echo "GetStatus: ${STATUS_OUT}"
echo "RunPreflight: ${PREFLIGHT_OUT}"

echo "==> [4/6] varlinkctl call Install, WriteConfig & SetBootGuard"
INSTALL_REQ="$(python3 -c 'import json, sys; print(json.dumps({"efi_source_path": sys.argv[1], "enable_boot_guard": True}))' "${STAGED_EFI}")"
INSTALL_OUT="$("${VARLINKCTL}" call "${SOCK_ADDR}" io.deckboot.Helper.Install "${INSTALL_REQ}")"
CONFIG_OUT="$("${VARLINKCTL}" call "${SOCK_ADDR}" io.deckboot.Helper.WriteConfig '{"toml_content":"version = 1\ntimeout_secs = 5\n"}')"
GUARD_OUT="$("${VARLINKCTL}" call "${SOCK_ADDR}" io.deckboot.Helper.SetBootGuard '{"enabled":false}')"
echo "Install: ${INSTALL_OUT}"
echo "WriteConfig: ${CONFIG_OUT}"
echo "SetBootGuard: ${GUARD_OUT}"

[ -f "${SANDBOX}/esp/EFI/deckboot/deckboot.efi" ]
[ -f "${SANDBOX}/esp/EFI/deckboot/deckboot.toml" ]

echo "==> [5/6] varlinkctl call Uninstall (keep_snapshots=true)"
UNINSTALL_OUT="$("${VARLINKCTL}" call "${SOCK_ADDR}" io.deckboot.Helper.Uninstall '{"keep_snapshots":true}')"
echo "Uninstall: ${UNINSTALL_OUT}"

python3 - "${STATUS_OUT}" "${PREFLIGHT_OUT}" "${INSTALL_OUT}" "${GUARD_OUT}" "${UNINSTALL_OUT}" <<'PY'
import json, sys
status, preflight, install, guard, uninstall = [json.loads(x) for x in sys.argv[1:6]]
assert status["installed"] is False, status
assert status["secure_boot_state"] == "disabled", status
assert preflight["ok"] is True, preflight
assert install["boot_guard_enabled"] is True, install
assert install["boot_order"][0] == install["deckboot_boot_num"], install
assert 1 in install["boot_order"][1:], install
assert guard["enabled"] is False, guard
assert uninstall["restored_boot_order"] == [1], uninstall
assert uninstall["removed_esp_dir"] is True, uninstall
PY

[ ! -d "${SANDBOX}/esp/EFI/deckboot" ]

echo "==> [6/6] Verifying zero-overwrite & graceful server stop"
HASH_BOOTX64_AFTER="$(sha256sum "${SANDBOX}/esp/EFI/BOOT/BOOTX64.EFI" | awk '{print $1}')"
HASH_STEAMCL_AFTER="$(sha256sum "${SANDBOX}/esp/EFI/steamos/steamcl.efi" | awk '{print $1}')"
HASH_BOOTMGFW_AFTER="$(sha256sum "${SANDBOX}/esp/EFI/Microsoft/Boot/bootmgfw.efi" | awk '{print $1}')"

[ "${HASH_BOOTX64_BEFORE}" = "${HASH_BOOTX64_AFTER}" ]
[ "${HASH_STEAMCL_BEFORE}" = "${HASH_STEAMCL_AFTER}" ]
[ "${HASH_BOOTMGFW_BEFORE}" = "${HASH_BOOTMGFW_AFTER}" ]

kill -TERM "${HELPER_PID}"
wait "${HELPER_PID}"
HELPER_PID=""

echo "==> SteamOS Privileged Helper Varlink smoke verification passed."
