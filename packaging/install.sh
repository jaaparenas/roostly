#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
cargo build --release -p roostly -p roostly-notify
install -Dm755 target/release/roostly "${HOME}/.local/bin/roostly"
install -Dm755 target/release/roostly-notify "${HOME}/.local/bin/roostly-notify"
install -Dm644 packaging/roostly.desktop "${HOME}/.local/share/applications/roostly.desktop"
echo "roostly instalado en ${HOME}/.local/bin/roostly"
