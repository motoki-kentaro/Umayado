#!/usr/bin/env python3
"""録音を1本だけ、手で Muse の専用サイドチャットへ送る。--send を付けなければ、内容を表示するだけ。

    tools/muse/send_one.py 録音.wav --session-id ID --text "[umayado] 時刻 登録近似度=0.70"          見るだけ
    tools/muse/send_one.py 録音.wav --session-id ID --text "[umayado] 時刻 登録近似度=0.70" --send   送る
"""

import argparse
import base64
import json
import re
import socket
import sys
import wave

ap = argparse.ArgumentParser()
ap.add_argument("wav")
ap.add_argument("--session-id", required=True, help="専用サイドチャットの ID（必須。本チャットへは送れない）")
ap.add_argument("--text", required=True, help="添える1行")
ap.add_argument("--socket", default="/run/musegadget/umayado.sock")
ap.add_argument("--send", action="store_true", help="本当に送る")
a = ap.parse_args()

if not re.fullmatch(r"[0-9A-Za-z]+(-[0-9A-Za-z]+)+", a.session_id):
    sys.exit("サイドチャットの ID の形が違います")
data = open(a.wav, "rb").read()
if len(data) > 2 * 1024 * 1024:
    sys.exit("録音が 2MB を超えています")
with wave.open(a.wav) as w:
    sec = w.getnframes() / w.getframerate()
print(f"録音: {a.wav}（{sec:.1f}秒、{len(data) / 1024:.0f}KB）\n添える1行: {a.text}\nサイドチャット: {a.session_id}")
if not a.send:
    print("送っていません（送るには --send を付ける）")
    sys.exit(0)
req = {"session_id": a.session_id,
       "voice": {"mime_type": "audio/wav", "data_base64": base64.b64encode(data).decode(), "message": a.text}}
with socket.socket(socket.AF_UNIX) as s:
    s.settimeout(90)
    s.connect(a.socket)
    s.sendall(json.dumps(req).encode() + b"\n")
    r = json.loads(s.makefile().readline())
print("返事:", json.dumps(r, ensure_ascii=False))
sys.exit(0 if r.get("ok") else 1)
