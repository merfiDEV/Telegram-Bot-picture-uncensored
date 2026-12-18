#!/usr/bin/env bash
# Ручной запуск/остановка Cloudflare WARP (так как он убран из автозагрузки)
# Использование: ./warp.sh [start|stop|status] (по умолчанию start)
set -euo pipefail

ACTION="${1:-start}"

case "$ACTION" in
    start)
        echo "→ Запускаю warp-svc..."
        sudo systemctl start warp-svc.service
        if systemctl --user status >/dev/null 2>&1; then
            echo "→ Запускаю warp-taskbar..."
            systemctl --user start warp-taskbar.service || true
        fi
        echo "Готово: Cloudflare WARP запущен."
        ;;
    stop)
        echo "→ Останавливаю warp-taskbar..."
        systemctl --user stop warp-taskbar.service 2>/dev/null || true
        echo "→ Останавливаю warp-svc..."
        sudo systemctl stop warp-svc.service
        echo "Готово: Cloudflare WARP остановлен."
        ;;
    status)
        echo -n "warp-svc: "
        systemctl is-active warp-svc.service || true
        echo -n "warp-taskbar: "
        systemctl --user is-active warp-taskbar.service || true
        ;;
    *)
        echo "Использование: $0 [start|stop|status]" >&2
        exit 1
        ;;
esac
