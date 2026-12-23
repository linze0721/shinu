#!/bin/sh
# Run local CI-equivalent checks for the shinu workspace.
#
# Usage: scripts/check.sh [--fast]
set -eu

FAST=0
for arg in "$@"; do
    case "$arg" in
        --fast)
            FAST=1
            ;;
        -h|--help)
            cat <<'EOF'
Usage: scripts/check.sh [--fast]

Run local checks matching .github/workflows/ci.yml:
  1. sh -n syntax checks on packaging/*.sh and scripts/*.sh
  2. cargo fmt --all --check
  3. RUSTFLAGS="-D warnings" cargo clippy --all-targets --workspace
  4. RUSTFLAGS="-D warnings" cargo test --workspace (skipped with --fast)
EOF
            exit 0
            ;;
        *)
            printf 'scripts/check.sh: unknown option: %s\n' "$arg" >&2
            printf 'Usage: scripts/check.sh [--fast]\n' >&2
            exit 2
            ;;
    esac
done

REPO_ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$REPO_ROOT"

for script in packaging/*.sh scripts/*.sh; do
    [ -e "$script" ] || continue
    sh -n "$script"
done

cargo fmt --all --check
RUSTFLAGS="-D warnings" cargo clippy --all-targets --workspace

if [ "$FAST" -eq 0 ]; then
    RUSTFLAGS="-D warnings" cargo test --workspace
fi
