#!/usr/bin/env bash
# запуск в фоне: pid в bot.pid, лог — bot.log
# работает и на обычном Linux (setsid), и в Termux (tmux + wake-lock)
set -euo pipefail
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR/.."

if [ -f bot.pid ] && kill -0 "$(cat bot.pid)" 2>/dev/null; then
    echo "Уже запущен (pid $(cat bot.pid))"
    exit 0
fi

# в Termux не даём Android усыпить процесс
if command -v termux-wake-lock >/dev/null 2>&1; then
    termux-wake-lock
fi

# локальное дерево LuaRocks (на Termux пакеты стоят системно, команда просто ничего не добавит)
eval "$(luarocks path --local 2>/dev/null || true)"

if command -v setsid >/dev/null 2>&1; then
    setsid lua core/bot.lua >/dev/null 2>&1 &
    echo $! > bot.pid
elif command -v tmux >/dev/null 2>&1; then
    tmux kill-session -t velikiarbyz 2>/dev/null || true
    tmux new-session -d -s velikiarbyz "cd '$PWD' && exec lua core/bot.lua >/dev/null 2>&1"
    tmux list-panes -t velikiarbyz -F '#{pane_pid}' > bot.pid
else
    lua core/bot.lua >/dev/null 2>&1 &
    echo $! > bot.pid
fi

echo "Запущен, pid $(cat bot.pid), лог: bot.log"
