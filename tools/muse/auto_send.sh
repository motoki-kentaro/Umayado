#!/usr/bin/env bash
# 耳が切り出した声を、Muse の専用サイドチャットへ自動で送る。初めは無効。Pi を再起動しても無効に戻る。
#   tools/muse/auto_send.sh on [分]   有効にする（省略時30分、最長60分。時間が来たら自動で切れる）
#   tools/muse/auto_send.sh on forever   時間の制限なしで有効にする（Pi を再起動すると無効に戻る）
#   tools/muse/auto_send.sh off       すぐ無効にする
#   tools/muse/auto_send.sh status    今の状態（何も変えない）
set -u
cd "$(dirname "$0")/../.." || exit 1
: "${XDG_RUNTIME_DIR:=/run/user/$(id -u)}"
MARK="${UMAYADO_MARK:-$XDG_RUNTIME_DIR/umayado-send}"
[ ! -r data/home.env ] || . data/home.env
OUT="${UMAYADO_OUT:-$HOME/.local/share/umayado/data/heard}"
CONF="${UMAYADO_CONF:-$HOME/.local/share/umayado/umayado.toml}"
TEXT_SOCKET="${UMAYADO_TEXT_SOCKET:-/run/musegadget/musegadget.sock}"
# 文字を送る設定なら文字の受け口、声なら音声の送信口を見る
gate() {
    if grep -qE '^run = .*"--text"' "$CONF" 2>/dev/null; then
        if [ -S "$TEXT_SOCKET" ] && [ -w "$TEXT_SOCKET" ]; then echo "文字の受け口: 使える"; else echo "文字の受け口: 使えない"; fi
    else tools/muse/switch.sh status | grep "音声の送信口"; fi
}
hearing() { pgrep -u "$(id -u)" -f '^[^ ]*umayado (--home .* )?hear( |$)' >/dev/null; }
until_of() { u="$(cat "$MARK" 2>/dev/null)"; case "$u" in ''|*[!0-9]*) echo 0 ;; *) echo "$u" ;; esac; }
case "${1:-}" in
on)
    m="${2:-30}"
    case "$m" in forever) m=1; all=1 ;; ''|*[!0-9]*) echo "分は1〜60の数で指定してください。"; exit 2 ;; esac
    [ "$m" -ge 1 ] && [ "$m" -le 60 ] || { echo "分は1〜60の数で指定してください。"; exit 2; }
    hearing || { echo "耳が動いていないので、有効にしません。先に耳を動かしてください（systemctl --user start umayado）。"; exit 1; }
    gate | grep -q ": 使える" || { echo "Muse への送信口が使えないので、有効にしません。"; exit 1; }
    if [ -n "${all:-}" ]; then
        echo forever > "$MARK.new" && mv "$MARK.new" "$MARK"
        echo "時間の制限なしで有効にしました。止めるには: $PWD/tools/muse/auto_send.sh off"
        exit 0
    fi
    u=$(($(date +%s) + m * 60))
    echo "$u" > "$MARK.new" && mv "$MARK.new" "$MARK"
    echo "有効にしました。$(date -d "@$u" +%H:%M:%S) に自動で切れます。すぐ切るには: $PWD/tools/muse/auto_send.sh off"
    ;;
off)
    rm -f "$MARK"
    [ ! -e "$MARK" ] && echo "無効にしました。これから先は送りません（送っている途中の1本は止められません）。"
    ;;
status)
    u=$(until_of)
    if [ "$(cat "$MARK" 2>/dev/null)" = forever ]; then echo "自動送信: 有効（止めるまでずっと）"
    elif [ "$u" -gt "$(date +%s)" ]; then echo "自動送信: 有効（$(date -d "@$u" +%H:%M:%S) まで）"; else echo "自動送信: 無効"; fi
    if hearing; then echo "耳: 動いている"; else echo "耳: 止まっている"; fi
    gate
    a=$(cat "$OUT/sent.jsonl" 2>/dev/null | grep -c '"result":"sent"')  # フックにする前の記録
    b=$(cat "$OUT/hooks.jsonl" 2>/dev/null | grep '"hook":"muse"' | grep -c '"result":"delivered"')
    echo "送った数: $((a + b))"
    ;;
*) echo "使い方: $0 on [分|forever]|off|status"; exit 2 ;;
esac
