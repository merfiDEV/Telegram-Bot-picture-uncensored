#!/usr/bin/env bash
# запуск бота (токен берётся из .env)
set -euo pipefail
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR/.."

eval "$(luarocks path --local)"

exec lua core/bot.lua "$@"
