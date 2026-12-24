#!/usr/bin/env bash
# 任意: 厩戸が切り出した声を Muse へ送るフックを、設定に足す。umayado setup が終わってから使う。
#   tools/muse/setup.sh [--home 置き場所]
# 足しただけでは送らない。送り始めるのは tools/muse/auto_send.sh on のとき。
set -euo pipefail
cd "$(dirname "$0")/../.."
H="$HOME/.local/share/umayado"
case "${1:-}" in
    "") ;;
    --home) H="${2:?--home には場所が要ります}" ;;
    *) sed -n '2,4p' "$0"; exit 2 ;;
esac
conf="$H/umayado.toml"
[ -f "$conf" ] || { echo "$conf がありません。先に umayado setup をしてください。"; exit 1; }
if grep -qE '^[[:space:]]*name[[:space:]]*=[[:space:]]*"muse"' "$conf"; then
    echo "Muse のフックは、もう設定にあります: $conf"; exit 0
fi
if [ ! -x /opt/musegadget/venv/bin/python ] || ! systemctl is-active --quiet musegadget.service; then
    echo "この機械で Muse Gadget（musegadget.service）が動いていないので、Muse へは送れません。何も変えませんでした。"
    echo "名前の聞き取りは、このまま使えます。ここまでで完了です。"; exit 1
fi
cat <<'T'
Muse へ声を送る設定をします。先に読んでください。

  ・送るのは、名前を呼んだと判断した前後の声そのものです（最長15秒ほど）。
  ・厩戸は、聞き間違えることがあります。そのときは、テレビの音や家族の会話も、
    この機械の外（Muse）へ送られます。送ったものは、取り消せません。
  ・いっしょに住んでいる人や、来る人にも、伝えておいてください。
  ・上限は、1時間に10回です。失敗しても、送り直しません。

T
a=""
read -r -p "分かったうえで設定するなら「送る」と入れてください: " a || true
[ "$a" = "送る" ] || { echo "何も変えませんでした。"; exit 1; }
echo
echo "Muse に、厩戸専用のサイドチャットを1つ作り、その ID を入れてください。"
echo "（ふだんの会話には送りません）"
id=""
read -r -p "サイドチャットの ID: " id || true
[[ "$id" =~ ^[0-9A-Za-z]+(-[0-9A-Za-z]+)+$ ]] || { echo "ID の形が違います。何も変えませんでした。"; exit 1; }
mkdir -p "$H/hooks"
install -m 0644 hooks/muse.py "$H/hooks/muse.py"
cp -p "$conf" "$conf.before-muse"
cat >> "$conf" <<T

# Muse へ、切り出した声を送る（tools/muse/setup.sh が足した）
[[hook]]
name = "muse"
on = ["utterance"]
run = ["python3", "-I", "hooks/muse.py", "--session-id", "$id"]
switch = "umayado-send"    # この印がある間だけ送る（tools/muse/auto_send.sh on / off）
max_per_hour = 10
min_interval_s = 3.0
min_speech_s = 0.4
queue = 0
timeout_s = 90.0
T
cat <<T

設定に足しました（前の設定: $conf.before-muse）。まだ送りません。残りは次の3つです。
  1. Muse の側に、声の受け口を足す（管理者の権限で musegadget を1回再起動します）
       sudo $PWD/tools/muse/switch.sh on
  2. 耳を動かし直す
       systemctl --user restart umayado
  3. 送り始める（止めるのは off）
       $PWD/tools/muse/auto_send.sh on forever
T
