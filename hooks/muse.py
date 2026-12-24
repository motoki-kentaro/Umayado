#!/usr/bin/env python3
"""同梱のフック: 切り出した声（か、書き起こした文字）を、Muse の専用サイドチャットへ送る。

utterance なら音声メモを、transcript なら文字を送る。1回だけ送り、失敗しても送り直さない。
回数の上限、間隔、有効・無効は、厩戸の [[hook]] の設定で決める。

    [[hook]]
    name = "muse"
    on = ["utterance"]
    run = ["python3", "-I", "hooks/muse.py", "--session-id", "専用サイドチャットのID"]
"""

import argparse
import base64
import json
import re
import socket
import sys

ap = argparse.ArgumentParser()
ap.add_argument("--session-id", required=True, help="専用サイドチャットの ID（必須。本チャットへは送れない）")
ap.add_argument("--voice-socket", default="/run/musegadget/umayado.sock", help="音声の送信口（tools/muse/switch.sh on で足す）")
ap.add_argument("--text-socket", default="/run/musegadget/musegadget.sock", help="文字の送信口（musegadget のもの）")
a = ap.parse_args()
if not re.fullmatch(r"[0-9A-Za-z]+(-[0-9A-Za-z]+)+", a.session_id):
    sys.exit("サイドチャットの ID の形が違う")

e = json.load(sys.stdin)
header = f"[umayado] {e['ts']} conf={e['conf']:.2f}"
if e["event"] == "utterance":
    with open(e["path"], "rb") as f:
        wav = f.read(2 * 1024 * 1024 + 1)
    if len(wav) > 2 * 1024 * 1024:
        sys.exit("音声が 2MB を超えている")
    # message を最上位に置かない。音声に対応していない送信口は断るので、1行だけが誤って送られることがない。
    voice = {"mime_type": "audio/wav", "data_base64": base64.b64encode(wav).decode(), "message": header}
    path, req = a.voice_socket, {"session_id": a.session_id, "voice": voice}
elif e["event"] == "transcript":
    path, req = a.text_socket, {"session_id": a.session_id, "message": f"{header} {e['text']}"}
else:
    sys.exit(f"このできごとは送らない: {e['event']}")

with socket.socket(socket.AF_UNIX) as s:
    s.settimeout(60)
    s.connect(path)
    s.sendall(json.dumps(req).encode() + b"\n")
    reply = s.makefile().readline().strip()
print(reply)
if json.loads(reply).get("ok") is not True:
    sys.exit(f"送信口が受け取らなかった: {reply}")
