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
[ -d "$H" ] && H="$(cd "$H" && pwd)"
conf="$H/umayado.toml"
[ -f "$conf" ] || { echo "$conf がありません。先に umayado setup をしてください。"; exit 1; }
if grep -qE '^[[:space:]]*name[[:space:]]*=[[:space:]]*"muse"' "$conf"; then
    echo "Muse のフックは、もう設定にあります: $conf"; exit 0
fi
if [ ! -x /opt/musegadget/venv/bin/python ] || ! systemctl is-active --quiet musegadget.service; then
    echo "この機械で Muse Gadget（musegadget.service）が動いていないので、Muse へは送れません。何も変えませんでした。"
    echo "名前の聞き取りは、このまま使えます。ここまでで完了です。"; exit 1
fi
echo "Muse へ、名前のあとの一言を、どちらの形で送りますか。どちらか片方だけです。"
echo "  1) 声    録音をそのまま送る（おすすめ）"
echo "  2) 文字  この機械で文字にして、文字だけを送る（試作）。声は外へ出ません"
dictation() { sed -n '/^\[dictation\]/,/^\[/p' "$conf" | grep -qE '^enabled = true'; }
kind=""
read -r -p "番号 [1/2]: " kind || true
case "$kind" in
1) WHAT="声" ;;
2) WHAT="文字"
    if ! dictation; then
        echo "先に、文字にする機能を入れてください: tools/dictation/setup.sh    何も変えませんでした。"; exit 1
    fi ;;
*) echo "何も変えませんでした。"; exit 1 ;;
esac
echo; echo "Muse へ${WHAT}を送る設定をします。先に読んでください。"; echo
if [ "$WHAT" = 声 ]; then
    echo "  ・送るのは、名前を呼んだと判断した前後の声そのものです（最長15秒ほど）。"
else
    echo "  ・送るのは、名前を呼んだと判断した前後の声を、文字にしたものです。声は送りません。"
    echo "  ・文字の聞き間違いがあります。違う言葉が、そのまま届くことがあります。"
fi
cat <<T
  ・厩戸は、聞き間違えることがあります。そのときは、テレビの音や家族の会話も、
    この機械の外（Muse）へ${WHAT}で送られます。送ったものは、取り消せません。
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
install -m 0644 hooks/muse.py hooks/kana.py hooks/name_check.py "$H/hooks/"
ON=utterance; PY=python3; OPT=""; CHECK=""
if [ "$WHAT" = 文字 ]; then
    CHECK=1; OPT='"--text", '
elif dictation; then
    echo; echo "声を送る前に、この機械で文字にして、呼び名らしい音があるかを確かめられます。似ていなければ、声を送りません（試作）。"
    k=""; read -r -p "確かめてから送りますか？ [y/N] " k || true
    case "$k" in y|Y|yes|はい) CHECK=1 ;; esac
fi
if [ -n "$CHECK" ]; then
    cat <<T

呼び名を文字で確かめるのに、読みを付ける部品が要ります（厩戸には同梱していません）。
  部品:       fugashi 1.5.2（MIT、BSD-3-Clause。MeCab を含む）
  辞書:       UniDic（unidic-lite 1.0.8 の中のもの。BSD、LGPL、GPL から選べる。取り出す道具は MIT）
  入手元:     https://pypi.org/
  大きさ:     取るのは約 48MB、置くと約 260MB
  置き場所:   $H/hooks
T
    k=""; read -r -p "取ってきてよいですか？ [y/N] " k || true
    case "$k" in y|Y|yes|はい) ;; *) echo "部品がないと、テレビの声などを止められないので、ここまでにします。設定は変えていません。"; exit 1 ;; esac
    tools/muse/get_kana.sh "$H/hooks" || { echo "★ 部品を入れられませんでした。設定は変えていません。"; exit 1; }
    KPY="$H/hooks/venv/bin/python"
    phrase="$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["phrase"])' "$H/data/enroll/default/enroll.json" 2>/dev/null || true)"
    kana() { python3 -I -c 'import re,sys; sys.exit(not re.fullmatch("[ぁ-ゖァ-ヺー]+", sys.argv[1]))' "$1"; }
    NAME=""
    if [ -z "$phrase" ] || ! kana "$phrase"; then
        read -r -p "呼びかけ全体の読みを、ひらがなで入れてください（今の登録: ${phrase:-不明}。例 おーいみゅーず）: " NAME || true
        kana "$NAME" || { echo "ひらがなで入れてください。設定は変えていません。"; exit 1; }
        NAME=", \"--name\", \"$NAME\""
    fi
    ON=called
    if [ "$WHAT" = 文字 ]; then
        PY="$KPY"
        k=""; read -r -p "漢字を、ひらがなに直して送りますか？ [y/N] " k || true
        case "$k" in y|Y|yes|はい) OPT="$OPT\"--kana\", " ;; esac
    fi
fi
cp -p "$conf" "$conf.before-muse"
if [ -n "$CHECK" ]; then
    cat >> "$conf" <<T

# 書き起こした文字の頭が、呼び名に似ているときだけ、called として次へ流す
[[hook]]
name = "name_check"
on = ["transcript"]
run = ["$KPY", "-I", "hooks/name_check.py"$NAME]
emit = "called"
T
fi
cat >> "$conf" <<T

# Muse へ、名前のあとの一言を${WHAT}で送る（tools/muse/setup.sh が足した）
[[hook]]
name = "muse"
on = ["$ON"]
run = ["$PY", "-I", "hooks/muse.py", $OPT"--session-id", "$id"]
switch = "umayado-send"    # この印がある間だけ送る（tools/muse/auto_send.sh on / off）
max_per_hour = 10
min_interval_s = 3.0
min_speech_s = 0.4
queue = 0
timeout_s = 90.0
T
echo; echo "設定に足しました（前の設定: $conf.before-muse）。まだ送りません。残りは次のとおりです。"
if [ "$WHAT" = 声 ]; then
    echo "  ・Muse の側に、声の受け口を足す（管理者の権限で musegadget を1回再起動します）"
    echo "       sudo $PWD/tools/muse/switch.sh on"
fi
cat <<T
  ・耳を動かし直す
       systemctl --user restart umayado
  ・送り始める（止めるのは off）
       $PWD/tools/muse/auto_send.sh on forever
声と文字を入れ替えたいときは、$conf から [[hook]] の muse（あれば name_check も）を消して、もう一度これを実行してください。
T
