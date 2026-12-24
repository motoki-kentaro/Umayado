#!/usr/bin/env python3
"""同梱のフック: 切り出した声（か、書き起こした文字）を、Muse の専用サイドチャットへ送る。

初めは utterance で音声メモを送る。--text を付けると、transcript で文字だけを送る。
同じ一言を二重に送らないように、片方のときは、もう片方のできごとを断る。
声用と文字用のフックを両方書いても、先に来た片方だけを送る（呼びかけの ID を控えて見る）。1回だけ送り、失敗しても送り直さない。
回数の上限、間隔、有効・無効は、厩戸の [[hook]] の設定で決める。

    [[hook]]
    name = "muse"
    on = ["utterance"]
    run = ["python3", "-I", "hooks/muse.py", "--session-id", "専用サイドチャットのID"]
"""

import argparse
import base64
import fcntl
import json
import os
import re
import socket
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I でも、隣の kana.py を読めるように

ap = argparse.ArgumentParser()
ap.add_argument("--session-id", required=True, help="専用サイドチャットの ID（必須。本チャットへは送れない）")
ap.add_argument("--voice-socket", default="/run/musegadget/umayado.sock", help="音声の送信口（tools/muse/switch.sh on で足す）")
ap.add_argument("--text-socket", default="/run/musegadget/musegadget.sock", help="文字の送信口（musegadget のもの）")
ap.add_argument("--text", action="store_true", help="声ではなく、書き起こした文字を送る（on = [\"transcript\"]）")
ap.add_argument("--kana", action="store_true", help="文字をひらがなに直して送る（--text のとき。tools/muse/setup.sh が用意する）")
ap.add_argument("--dry-run", action="store_true", help="送らずに、送る文字を表示する（--text のとき）")
a = ap.parse_args()
if not re.fullmatch(r"[0-9A-Za-z]+(-[0-9A-Za-z]+)+", a.session_id):
    sys.exit("サイドチャットの ID の形が違う")

e = json.load(sys.stdin)
# 登録近似度は、呼びかけが登録した声にどれだけ近いか。書き起こし確信度は、文字のほうの自信。どちらも確率ではない。
header = f"[umayado] {e['ts']} 登録近似度={e['conf']:.2f}"
if e["event"] != "transcript" and not a.text and e.get("path"):  # utterance か、name_check.py を通った後
    with open(e["path"], "rb") as f:
        wav = f.read(2 * 1024 * 1024 + 1)
    if len(wav) > 2 * 1024 * 1024:
        sys.exit("音声が 2MB を超えている")
    # message を最上位に置かない。音声に対応していない送信口は断るので、1行だけが誤って送られることがない。
    voice = {"mime_type": "audio/wav", "data_base64": base64.b64encode(wav).decode(), "message": header}
    path, req = a.voice_socket, {"session_id": a.session_id, "voice": voice}
elif e["event"] != "utterance" and a.text and e.get("text"):  # transcript か、name_check.py を通った後
    text = " ".join(e["text"].split())
    if a.kana:
        from kana import to_kana

        text = to_kana(text)
    if not text or len(text) > 500:
        sys.exit("送る文字がないか、長すぎる")
    sure = (e.get("data") or {}).get("confidence")  # 自前の書き起こしフックなど、出さないものもある
    if isinstance(sure, (int, float)):
        header += f" 書き起こし確信度={sure:.2f}"
    path, req = a.text_socket, {"session_id": a.session_id, "message": f"{header} 声の聞き取り（誤字あり）: {text}"}
    if a.dry_run:
        print(req["message"])
        sys.exit()
else:
    sys.exit(f"このできごとは送らない: {e['event']}（--text {'あり' if a.text else 'なし'}）")

run = os.environ.get("XDG_RUNTIME_DIR")
if run:
    with open(Path(run) / "umayado-muse-sent", "a+") as f:
        fcntl.flock(f, fcntl.LOCK_EX)
        f.seek(0)
        done = f.read().split()
        if e["callID"] in done:
            sys.exit("この呼びかけは、もう送った。声と文字のフックは、どちらか片方にする")
        f.truncate(0)
        f.write("\n".join([*done[-20:], e["callID"]]) + "\n")

with socket.socket(socket.AF_UNIX) as s:
    s.settimeout(60)
    s.connect(path)
    s.sendall(json.dumps(req).encode() + b"\n")
    reply = s.makefile().readline().strip()
print(reply)
if json.loads(reply).get("ok") is not True:
    sys.exit(f"送信口が受け取らなかった: {reply}")
