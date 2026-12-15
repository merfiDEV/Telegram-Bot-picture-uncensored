#!/usr/bin/env bash
# запуск бота (токен берётся из .env)
set -euo pipefail
cd "$(dirname "$0")"

eval "$(luarocks path --local)"

exec lua bot.lua "$@"
