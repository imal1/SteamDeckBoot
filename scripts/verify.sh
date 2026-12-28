#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"

SKIP_QEMU="0"

usage() {
  cat <<'EOF'
Usage: scripts/verify.sh [--skip-qemu]

Runs the full DeckBoot verification baseline:
  1. Formatting check (cargo fmt --all -- --check)
  2. Host build, clippy (-D warnings), unit/integration tests, and sandboxed
     deckboot-helper Varlink (varlinkctl) smoke test
     (including deckboot-efi/uefi-probe host lib/tests and boot-render --all-features tests),
     plus Windows (x86_64-pc-windows-gnu) cross-check & clippy (-D warnings) when installed
  3. UEFI (x86_64-unknown-uefi) build & clippy (-D warnings) across
     supported production/probe feature combinations (excluding rejected vello_cpu)
  4. QEMU/OVMF cold-boot smoke tests (deckboot-efi, multi-disk discovery Fast/Deep,
     uefi-probe headless, and full GOP/Input/USB uefi-probe verification)

Options:
  --skip-qemu   Skip step 4 (QEMU/OVMF smoke tests)
  -h, --help    Show this help message
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --skip-qemu)
      SKIP_QEMU="1"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "verify: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

UEFI_CRATES=(
  -p boot-config
  -p boot-render
  -p deckboot-efi
  -p uefi-probe
)

cd "$REPO_ROOT"

echo "==> [1/4] Checking Rust formatting"
cargo fmt --all -- --check

echo "==> [2/4] Building, linting, and testing host crates"
cargo clippy --all-targets -- -D warnings
cargo clippy -p deckboot-efi --lib --tests -- -D warnings
cargo clippy -p uefi-probe --lib --tests -- -D warnings
cargo build
cargo test
cargo test -p deckboot-efi --lib --tests
cargo test -p uefi-probe --lib --tests
cargo test -p boot-render --all-features --tests

if command -v rustup >/dev/null 2>&1 && rustup target list --installed | grep -qx "x86_64-pc-windows-gnu"; then
  echo "==> [2b/4] Cross-checking and linting Windows (x86_64-pc-windows-gnu) helper crates"
  cargo check --target x86_64-pc-windows-gnu -p boot-config -p deckboot-helper --all-targets
  cargo clippy --target x86_64-pc-windows-gnu -p boot-config -p deckboot-helper --all-targets -- -D warnings
  if command -v "${CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER:-x86_64-w64-mingw32-gcc}" >/dev/null &&
      command -v x86_64-w64-mingw32-dlltool >/dev/null; then
    cargo build --target x86_64-pc-windows-gnu -p deckboot-helper
    cargo test --target x86_64-pc-windows-gnu -p boot-config -p deckboot-helper --no-run
  else
    echo "==> Windows linker or dlltool unavailable, skipping cross-link"
  fi
else
  echo "==> [2b/4] Skipping Windows cross-check (target x86_64-pc-windows-gnu not installed)"
fi

echo "==> [3/4] Building and linting UEFI (x86_64-unknown-uefi) crates"
cargo clippy --target x86_64-unknown-uefi "${UEFI_CRATES[@]}" -- -D warnings
cargo clippy --target x86_64-unknown-uefi -p deckboot-efi --features smoke-shutdown -- -D warnings
cargo clippy --target x86_64-unknown-uefi -p deckboot-efi --features smoke-discovery -- -D warnings
cargo clippy --target x86_64-unknown-uefi -p deckboot-efi --features smoke-menu -- -D warnings
cargo clippy --target x86_64-unknown-uefi -p deckboot-efi --features smoke-loop-guard -- -D warnings
cargo clippy --target x86_64-unknown-uefi -p deckboot-efi --features smoke-chainload -- -D warnings
cargo clippy --target x86_64-unknown-uefi -p deckboot-efi --features smoke-chainload-target -- -D warnings
cargo clippy --target x86_64-unknown-uefi -p deckboot-efi --features "bench-tiny-skia smoke-shutdown" -- -D warnings
cargo clippy --target x86_64-unknown-uefi -p uefi-probe --features smoke-shutdown -- -D warnings
cargo build --target x86_64-unknown-uefi "${UEFI_CRATES[@]}"
"${SCRIPT_DIR}/smoke-helper-varlink.sh"

if [ "$SKIP_QEMU" = "1" ]; then
  echo "==> [4/4] Skipping QEMU/OVMF smoke tests (--skip-qemu)"
else
  echo "==> [4/4] Running QEMU/OVMF cold-boot smoke tests"
  "${SCRIPT_DIR}/smoke-qemu.sh" --package deckboot-efi
  "${SCRIPT_DIR}/smoke-discovery.sh"
  "${SCRIPT_DIR}/smoke-chainload.sh"
  "${SCRIPT_DIR}/smoke-menu.sh"
  "${SCRIPT_DIR}/smoke-loop-guard.sh"
  "${SCRIPT_DIR}/smoke-qemu.sh" --package uefi-probe
  "${SCRIPT_DIR}/smoke-uefi-probe.sh"
fi

echo "==> DeckBoot verification passed."
