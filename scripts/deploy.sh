#!/usr/bin/env bash
# выкладка на сервер (Termux на телефоне) + перезапуск
# настройки берутся из deploy.env (не коммитится) или из переменных среды: REMOTE, PORT, KEY
set -euo pipefail
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR/.."

if [ -f deploy.env ]; then
    # shellcheck disable=SC1091
    . ./deploy.env
fi

REMOTE="${REMOTE:?укажите REMOTE=user@host в deploy.env или переменной среды}"
PORT="${PORT:-22}"
KEY="${KEY:-$HOME/.ssh/id_ed25519}"
SSH=(ssh -i "$KEY" -p "$PORT" "$REMOTE")

echo "→ копирую на $REMOTE:$PORT"
tar czf - --exclude=./bot.log --exclude=./bot.pid --exclude=./boot.log \
    --exclude=./deploy.env --exclude=./.git . \
    | "${SSH[@]}" 'mkdir -p ~/Velikiarbyz && tar xzf - -C ~/Velikiarbyz && chmod +x ~/Velikiarbyz/scripts/*.sh'

echo "→ перезапускаю"
"${SSH[@]}" 'bash ~/Velikiarbyz/scripts/stop.sh || true; bash ~/Velikiarbyz/scripts/start.sh; sleep 3; tail -3 ~/Velikiarbyz/bot.log'
