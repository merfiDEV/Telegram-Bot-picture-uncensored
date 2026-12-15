#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR/.."

if command -v tmux >/dev/null 2>&1 && tmux has-session -t velikiarbyz 2>/dev/null; then
    tmux kill-session -t velikiarbyz
    echo "Остановлен (tmux: velikiarbyz)"
    rm -f bot.pid
    exit 0
fi

if [ -f bot.pid ]; then
    pid="$(cat bot.pid)"
    if kill -0 "$pid" 2>/dev/null; then
        kill "$pid"
        echo "Остановлен (pid $pid)"
    else
        echo "Процесс $pid уже не работает"
    fi
    rm -f bot.pid
else
    pkill -f "lua core/bot.lua" 2>/dev/null && echo "Остановлен" || echo "Не запущен"
fi
