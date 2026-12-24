#!/usr/bin/env bash
# 任意（試作）: 名前のあとの一言を、この機械の中で文字にする。umayado setup が終わってから使う。
#   tools/dictation/setup.sh [--home 置き場所]
# モデルを取る前に、入手元、大きさ、ライセンスを示して尋ねる。文字は手元のフックに渡すだけで、どこへも送らない。
set -euo pipefail
H="$HOME/.local/share/umayado"
case "${1:-}" in
    "") ;;
    --home) H="${2:?--home には場所が要ります}" ;;
    *) sed -n '2,4p' "$0"; exit 2 ;;
esac
conf="$H/umayado.toml"
[ -f "$conf" ] || { echo "$conf がありません。先に umayado setup をしてください。"; exit 1; }
command -v curl >/dev/null || { echo "curl がありません。入れてから、もう一度実行してください。"; exit 1; }
REV=3aa46a13011f357e7acb029e1ab0b4fa0986036a
URL="${UMAYADO_DICTATION_URL:-https://huggingface.co/Parakeet-Inc/kanaria/resolve/$REV}"
M="$H/models/kanaria"
# 置く名前、取る場所、SHA-256
FILES="encoder.q8.onnx onnx/v1_0/encoder.q8.onnx 462b7554baad4a64ec9272cfe5126904c296c5be7e6ca6ada9aa4709d33af115
decoder.onnx onnx/v1_0/decoder.onnx c707b1ec5a984187731492ffe7fdcf71d07c3100d00994df95407dd0814b456b
joiner.onnx onnx/v1_0/joiner.onnx d5adbd7cc44de800307c89b55dfc3f6aa7888b071c553e367618c563d5f9071e
tokens.txt onnx/v1_0/tokens.txt 591d1ef10411dda0bda1d01c3d7f17d3e6b9bdf4127b617186fae724fd1ba254
LICENSE LICENSE cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30
NOTICE NOTICE 7cc517cdcf1111fc41f490cf5ef53b88ad991cedbb9b5d5f899c7901a43943ef
LICENSE-MIT-ModernBERT-Ja-70M.txt LICENSE-MIT-ModernBERT-Ja-70M.txt 284353c80e0d52c06e97af62fd40e4dd1d253fa28f5d1e756121ea1d5d441509"
yes() { local a=""; read -r -p "$1 [y/N] " a || true; case "$a" in y|Y|yes|はい) return 0 ;; *) return 1 ;; esac; }
same() { [ -f "$2" ] && printf '%s  %s\n' "$1" "$2" | sha256sum -c --quiet - >/dev/null 2>&1; }
missing() { while read -r n _ s; do same "$s" "$M/$n" || return 0; done <<< "$FILES"; return 1; }

if missing; then
    cat <<T
名前のあとの一言を文字にするモデルが要ります。厩戸には同梱していません。
  モデル:     Kanaria v1.0（Parakeet Inc.、Apache License 2.0）
  もと:       ReazonSpeech k2 v2（Apache License 2.0）と ModernBERT-Ja-70M（MIT License）
  入手元:     https://huggingface.co/Parakeet-Inc/kanaria
  大きさ:     約 290MB
  メモリ:     耳が動いている間、約 800MB を余分に使います
  置き場所:   $M
これは試作です。聞き間違えることがあります。書き起こした文字だけで、鍵や支払いなど、取り返しのつかないものを動かさないでください。
T
    yes "この条件で、取ってきてよいですか？" || { echo "取りませんでした。何も変えていません。"; exit 1; }
    mkdir -p "$M"
    while read -r n u s; do
        same "$s" "$M/$n" && continue
        curl -fL --proto '=https,file' --max-time 1800 -o "$M/.new" "$URL/$u" || { rm -f "$M/.new"; echo "★ 取れませんでした: $n"; exit 1; }
        same "$s" "$M/.new" || { rm -f "$M/.new"; echo "★ 中身（SHA-256）が違うので、使いません: $n"; exit 1; }
        mv "$M/.new" "$M/$n"
    done <<< "$FILES"
fi
echo "モデル: 確認済み"
if grep -qE '^[[:space:]]*\[dictation\]' "$conf"; then
    echo "書き起こしの設定は、もうあります: $conf"
else
    cp -p "$conf" "$conf.before-dictation"
    cat >> "$conf" <<'T'

# 名前のあとの一言を文字にする（tools/dictation/setup.sh が足した。試作）
[dictation]
enabled = true
# 聞き取りやすくする言葉。よく言う言葉だけを、自分の言い方で書く（漢字とかなは区別する）
words = ["照明", "電気", "テレビ", "エアコン", "暖房", "冷房", "音量", "タイマー", "消して", "点けて", "つけて", "上げて", "下げて"]
T
    echo "設定に足しました（前の設定: $conf.before-dictation）。"
fi
cat <<T
あとは、耳を動かし直すと使えます:  systemctl --user restart umayado
文字は transcript というできごとで、フックに渡ります（docs/dictation.md）。
やめるとき: $conf の [dictation] で enabled = false にして、動かし直す
T
