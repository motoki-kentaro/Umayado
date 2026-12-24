#!/usr/bin/env bash
# musegadget.service に、音声の送信口を足す／元に戻す。サービスを1回再起動する。
#   sudo tools/muse/switch.sh on      足す。60秒以内に確かめられなければ、自動で元に戻す
#   sudo tools/muse/switch.sh off     元に戻す
#   tools/muse/switch.sh status       今の状態を見る（sudo 不要。何も変えない）
# SDK（/opt/musegadget）と、もとの設定（/etc/systemd/system/musegadget.service）は書き換えない。
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
PY=/opt/musegadget/venv/bin/python
LIB=/opt/umayado
DIR=/etc/systemd/system/musegadget.service.d
CONF=$DIR/umayado.conf
VOICE=/run/musegadget/umayado.sock
MAIN=/run/musegadget/musegadget.sock

ask() { # ソケット 要求
    "$PY" -I - "$1" "$2" <<'P' 2>/dev/null
import socket, sys
s = socket.socket(socket.AF_UNIX); s.settimeout(3); s.connect(sys.argv[1])
s.sendall(sys.argv[2].encode() + b"\n"); print(s.makefile().readline().strip())
P
}
connected() { # もとの送信口が Muse の名前を答えるか
    ask "$MAIN" '{"op":"muse_name"}' | grep -q '"muse_name": "'
}
voice_ready() { ask "$VOICE" '{"op":"status"}' | grep -q '"registered": true'; }
wait_for() { for _ in $(seq 60); do "$1" && return 0; sleep 1; done; return 1; }
restart() { systemctl daemon-reload && systemctl restart musegadget.service; }
back() {
    rm -f "$CONF"; rmdir "$DIR" 2>/dev/null
    restart
    if wait_for connected; then echo "元に戻しました。Muse につながっています。"; else
        echo "★ 元の設定に戻しましたが、Muse につながりません。journalctl -u musegadget -n 50 を見てください。"; return 1; fi
}
need_root() { [ "$(id -u)" = 0 ] || { echo "sudo を付けて実行してください。"; exit 1; }; }

case "${1:-}" in
on)
    need_root
    [ ! -e "$CONF" ] || { echo "もう足してあります。"; exit 0; }
    connected || { echo "いま Muse につながっていないので、始めません。"; exit 1; }
    # root で動くので、一般ユーザーが書き換えられない場所に置く。
    install -d -o root -g root -m 0755 "$LIB" || exit 1
    install -o root -g root -m 0644 "$HERE/run.py" "$HERE/umayado_service.py" "$LIB/" || exit 1
    (cd / && "$PY" -c "import sys; sys.dont_write_bytecode = True; sys.path.insert(0, '$LIB'); import run; sys.exit(not run.install())") ||
        { echo "今の SDK では動かせないので、始めません。サービスは変えていません。"; exit 1; }
    install -d -o root -g root -m 0755 "$DIR"
    printf '[Service]\nExecStart=\nExecStart=%s %s/run.py run\n' "$PY" "$LIB" > "$CONF"
    t=$(date +%s)
    if restart && wait_for voice_ready && connected; then
        echo "音声の送信口を足しました（$(($(date +%s) - t))秒）。まだ何も送っていません。"
    else
        echo "★ 確かめられなかったので、元に戻します。"; back; exit 1
    fi
    ;;
off)
    need_root
    back
    ;;
status)
    systemctl show musegadget.service -p ActiveState -p ActiveEnterTimestamp -p DropInPaths
    if connected; then echo "Muse: つながっている"; else echo "Muse: つながっていない"; fi
    if [ ! -e "$CONF" ]; then echo "音声の送信口: なし"
    elif voice_ready; then echo "音声の送信口: 使える"
    else echo "音声の送信口: 設定はあるが、使えない"; fi
    ;;
*) echo "使い方: sudo $0 on|off、$0 status"; exit 2 ;;
esac
