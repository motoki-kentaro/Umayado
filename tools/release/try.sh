#!/usr/bin/env bash
# Rust の入っていないコンテナで、組み立て済みの本体が install.sh から入るかを試す。root で動かす。
#   try.sh フォルダ    フォルダには umayado-*-unknown-linux-gnu、SHA256SUMS、umayado-licenses.txt
# モデルと ONNX Runtime は取らない（端末がないので「いいえ」になる）。声の聞き取りは、ここでは確かめていない。
set -euo pipefail
dist=$(cd "$1" && pwd); src=$(cd "$(dirname "$0")/../.." && pwd)
if command -v cargo rustc cc; then echo "この環境には組み立ての道具があり、試験になりません"; exit 1; fi
useradd -m tester
install -d -o tester /home/tester/umayado
cp -r "$src/install.sh" "$src/hooks" "$src/Cargo.toml" /home/tester/umayado/
cp -r "$dist" /home/tester/umayado/dist
chown -R tester /home/tester/umayado
as() { su tester -c "cd ~/umayado && $1" </dev/null; }

echo "--- ALSA がないとき: 理由と入れ方を出して止まる"
if as ./install.sh >/tmp/log 2>&1; then cat /tmp/log; echo "止まらなかった"; exit 1; fi
cat /tmp/log
grep -q '^  sudo .*\(libasound2\|alsa-lib\)' /tmp/log

echo "--- 出てきたとおりに入れて、もう一度"
sh -c "$(sed -n 's/^  sudo \(.*\)/\1/p' /tmp/log) $(command -v dnf >/dev/null && echo -y)"
as ./install.sh
as '~/.local/bin/umayado --version'
as 'test -s ~/.local/share/umayado/umayado-licenses.txt'

echo "--- 中身が違うとき: 使わずに止まる"
echo x >>"$(ls /home/tester/umayado/dist/umayado-"$(uname -m)"-*)"
if as ./install.sh; then echo "止まらなかった"; exit 1; fi
