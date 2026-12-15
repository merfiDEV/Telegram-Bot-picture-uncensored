#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"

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
    pkill -f "lua bot.lua" 2>/dev/null && echo "Остановлен" || echo "Не запущен"
fi
