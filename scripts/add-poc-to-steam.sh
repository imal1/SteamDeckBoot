#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"

DRY_RUN="0"
DESKTOP_ONLY="0"
BINARY_PATH=""
DESKTOP_PATH="${XDG_DATA_HOME:-${HOME}/.local/share}/applications/deckboot-poc.desktop"
EXTRA_ARGS=""

usage() {
  cat <<'EOF'
Usage: scripts/add-poc-to-steam.sh [OPTIONS]

Generates a .desktop entry for the DeckBoot Milestone 0 Gamescope PoC
(`deckboot-ui`) and registers it in Steam via `/usr/bin/steamos-add-to-steam`.

Options:
  --binary <path>         Path to built `deckboot-ui` binary
                          (default: target/release/deckboot-ui or target/debug/deckboot-ui)
  --desktop-path <path>   Destination .desktop file path
                          (default: ~/.local/share/applications/deckboot-poc.desktop)
  --fullscreen            Pass `--fullscreen` in the .desktop Exec line
  --desktop-only          Write the .desktop file but do not invoke steamos-add-to-steam
  --dry-run               Print the generated .desktop file and command without writing or calling Steam
  -h, --help              Show this help message
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --binary)
      if [ "$#" -lt 2 ]; then
        echo "add-poc-to-steam: --binary requires a path" >&2
        exit 2
      fi
      BINARY_PATH="$2"
      shift 2
      ;;
    --desktop-path)
      if [ "$#" -lt 2 ]; then
        echo "add-poc-to-steam: --desktop-path requires a path" >&2
        exit 2
      fi
      DESKTOP_PATH="$2"
      shift 2
      ;;
    --fullscreen)
      EXTRA_ARGS="--fullscreen"
      shift
      ;;
    --desktop-only)
      DESKTOP_ONLY="1"
      shift
      ;;
    --dry-run)
      DRY_RUN="1"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "add-poc-to-steam: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [ -z "${BINARY_PATH}" ]; then
  if [ -x "${REPO_ROOT}/target/release/deckboot-ui" ]; then
    BINARY_PATH="${REPO_ROOT}/target/release/deckboot-ui"
  elif [ -x "${REPO_ROOT}/target/debug/deckboot-ui" ]; then
    BINARY_PATH="${REPO_ROOT}/target/debug/deckboot-ui"
  else
    echo "add-poc-to-steam: built deckboot-ui binary not found." >&2
    echo "Build it first with: cargo build --release -p deckboot-ui (or cargo build -p deckboot-ui)" >&2
    exit 1
  fi
fi

if [ ! -x "${BINARY_PATH}" ]; then
  echo "add-poc-to-steam: binary is missing or not executable: ${BINARY_PATH}" >&2
  exit 1
fi

ABS_BINARY="$(realpath -- "${BINARY_PATH}")"
EXEC_LINE="\"${ABS_BINARY}\""
if [ -n "${EXTRA_ARGS}" ]; then
  EXEC_LINE="${EXEC_LINE} ${EXTRA_ARGS}"
fi

DESKTOP_CONTENT="[Desktop Entry]
Type=Application
Name=DeckBoot PoC (Milestone 0)
Comment=DeckBoot gpui-fast Gamescope & Gamepad Verification PoC (Read-Only)
Exec=${EXEC_LINE}
TryExec=${ABS_BINARY}
Terminal=false
Categories=Utility;System;
StartupNotify=false
"

if [ "${DRY_RUN}" = "1" ]; then
  echo "==> [dry-run] Would write: ${DESKTOP_PATH}"
  printf '%s' "${DESKTOP_CONTENT}"
  echo "==> [dry-run] Would execute: /usr/bin/steamos-add-to-steam \"${DESKTOP_PATH}\""
  exit 0
fi

mkdir -p "$(dirname -- "${DESKTOP_PATH}")"
printf '%s' "${DESKTOP_CONTENT}" > "${DESKTOP_PATH}"
chmod 0644 "${DESKTOP_PATH}"
echo "==> Wrote desktop entry: ${DESKTOP_PATH}"

if [ "${DESKTOP_ONLY}" = "1" ]; then
  echo "==> Skipping steamos-add-to-steam (--desktop-only)"
  exit 0
fi

if [ "$(id -u)" = "0" ]; then
  echo "add-poc-to-steam: cannot run steamos-add-to-steam as root" >&2
  exit 1
fi

if [ ! -x "/usr/bin/steamos-add-to-steam" ]; then
  echo "add-poc-to-steam: /usr/bin/steamos-add-to-steam not found on this host." >&2
  echo "Desktop entry is ready at: ${DESKTOP_PATH}" >&2
  exit 1
fi

echo "==> Registering in Steam via /usr/bin/steamos-add-to-steam"
/usr/bin/steamos-add-to-steam "${DESKTOP_PATH}"
echo "==> Done. Switch to SteamOS Game Mode -> Non-Steam Library -> 'DeckBoot PoC (Milestone 0)'."
