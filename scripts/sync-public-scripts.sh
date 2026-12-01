#!/usr/bin/env bash
# Single Source of Truth synchronization for public installer/uninstaller scripts.
# Usage:
#   ./scripts/sync-public-scripts.sh          # sync docs/public/uninstall.sh and install.sh.sha256
#   ./scripts/sync-public-scripts.sh --check  # verify sync without modifying files (for CI)
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC_UNINSTALL="${ROOT_DIR}/scripts/uninstall.sh"
PUB_UNINSTALL="${ROOT_DIR}/docs/public/uninstall.sh"
PUB_DIR="${ROOT_DIR}/docs/public"

if [[ "${1:-}" == "--check" ]]; then
    if ! cmp -s "${SRC_UNINSTALL}" "${PUB_UNINSTALL}"; then
        echo "ERROR: docs/public/uninstall.sh is out of sync with scripts/uninstall.sh" >&2
        echo "Run: ./scripts/sync-public-scripts.sh" >&2
        exit 1
    fi
    (cd "${PUB_DIR}" && sha256sum -c install.sh.sha256)
    echo "[OK] Public scripts and checksums are in sync."
    exit 0
fi

cp "${SRC_UNINSTALL}" "${PUB_UNINSTALL}"
chmod +x "${PUB_UNINSTALL}"
(cd "${PUB_DIR}" && sha256sum install.sh > install.sh.sha256)
echo "[OK] Synced docs/public/uninstall.sh and updated docs/public/install.sh.sha256"
