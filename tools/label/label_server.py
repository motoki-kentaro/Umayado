#!/usr/bin/env python3
"""クリップの○×付けサーバー（標準ライブラリのみ）。

家庭内 LAN だけで開く:
  - --host か data/home.env の UMAYADO_LABEL_HOST だけで待ち受ける（0.0.0.0 にしない。書かなければ、この機械の中だけ）。
  - さらに接続元が --allow のネットワーク（data/home.env の UMAYADO_LABEL_ALLOW でもよい）でなければ 403 を返す。
結果は JSONL に追記する。同じクリップを付け直したときは、最後の行が有効になる。

使い方:
  python3 tools/label/label_server.py \
      --clips data/wake_clips --events data/wake_clips/events.snapshot-20261223.jsonl \
      --out data/labels/wake_clips.labels.jsonl
見張りモード（umayado listen）の保存に付けるとき:
  python3 tools/label/label_server.py --watch data/watch --port 8951
  （clips/、labeled/、watch.jsonl を読み、labels.jsonl に書く。表示は開くたびに読み直す。
    ○×を付けたクリップは、listen が labeled/ に移し、自動では消さない）
"""
import argparse
import ipaddress
import json
import re
import sys
from datetime import datetime, timedelta, timezone
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

JST = timezone(timedelta(hours=9))
HERE = Path(__file__).resolve().parent
CLIP_RE = re.compile(r"^[A-Za-z0-9_.-]+\.wav$")
LABELS = {"real", "false", "unknown", "playback"}  # playback: 録音の再生（本物にも誤作動にも数えない）
CAUSES = {None, "tv", "talk", "noise"}


def load_events(path):
    """クリップ名 → events.jsonl の行。"""
    out = {}
    if path and path.exists():
        for line in path.read_text(encoding="utf-8").splitlines():
            try:
                e = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(e, dict) and e.get("clip"):
                out[e["clip"]] = e
    return out


def load_labels(path):
    """クリップ名 → 最後に付けたラベル。"""
    out = {}
    if path.exists():
        for line in path.read_text(encoding="utf-8").splitlines():
            try:
                r = json.loads(line)
                out[r["clip"]] = r
            except (json.JSONDecodeError, KeyError, TypeError):
                continue
    return out


def make_handler(args, allow):
    clips_dir = args.clips.resolve()
    # 見張りモードでは、○×を付けたクリップが labeled/ に移っている。
    dirs = [clips_dir] + ([(args.watch / "labeled").resolve()] if args.watch else [])

    def find_clip(name):
        """クリップのパス。なければ None。"""
        if not CLIP_RE.match(name):
            return None
        for d in dirs:
            p = d / name
            if p.is_file() and p.resolve().parent == d:
                return p
        return None

    index_html = (HERE / "index.html").read_bytes()

    class Handler(BaseHTTPRequestHandler):
        server_version = "umayado-label/0.1"

        def log_message(self, fmt, *a):  # 標準エラーに簡潔に出す
            sys.stderr.write(f"{self.client_address[0]} {fmt % a}\n")

        def _allowed(self):
            try:
                ip = ipaddress.ip_address(self.client_address[0])
            except ValueError:
                return False
            if any(ip in net for net in allow):
                return True
            self.send_error(HTTPStatus.FORBIDDEN, "LAN only")
            return False

        def _send(self, code, body, ctype):
            self.send_response(code)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)

        def _json(self, obj, code=200):
            self._send(code, json.dumps(obj, ensure_ascii=False).encode(), "application/json; charset=utf-8")

        def do_GET(self):
            if not self._allowed():
                return
            if self.path in ("/", "/index.html"):
                return self._send(200, index_html, "text/html; charset=utf-8")
            if self.path == "/api/clips":
                events = load_events(args.events)  # 見張りモードは追記され続けるので毎回読む
                labels = load_labels(args.out)
                items = []
                for name in sorted({p.name for d in dirs for p in d.glob("*.wav")}):
                    e = events.get(name, {})
                    items.append({"clip": name, "ts": e.get("ts"), "text": e.get("text"),
                                  "label": labels.get(name)})
                return self._json({"clips": items, "out": str(args.out)})
            if self.path.startswith("/clips/"):
                name = self.path[len("/clips/"):]
                p = find_clip(name)
                if p is None:
                    return self.send_error(HTTPStatus.NOT_FOUND)
                return self._send(200, p.read_bytes(), "audio/wav")
            self.send_error(HTTPStatus.NOT_FOUND)

        def do_POST(self):
            if not self._allowed():
                return
            if self.path != "/api/label":
                return self.send_error(HTTPStatus.NOT_FOUND)
            n = int(self.headers.get("Content-Length") or 0)
            if not 0 < n <= 4096:
                return self.send_error(HTTPStatus.BAD_REQUEST)
            try:
                req = json.loads(self.rfile.read(n))
                clip, label, cause = req["clip"], req["label"], req.get("cause")
            except (json.JSONDecodeError, KeyError, TypeError):
                return self.send_error(HTTPStatus.BAD_REQUEST)
            if (not isinstance(clip, str) or find_clip(clip) is None
                    or label not in LABELS or cause not in CAUSES
                    or (cause is not None and label != "false")):
                return self.send_error(HTTPStatus.BAD_REQUEST)
            e = load_events(args.events).get(clip, {})
            rec = {"clip": clip, "label": label, "cause": cause,
                   "event_ts": e.get("ts"), "event_text": e.get("text"),
                   "labeled_at": datetime.now(JST).isoformat(timespec="seconds")}
            args.out.parent.mkdir(parents=True, exist_ok=True)
            with args.out.open("a", encoding="utf-8") as f:
                f.write(json.dumps(rec, ensure_ascii=False) + "\n")
            self._json({"ok": True, "saved": rec})

    return Handler


def home_env():
    """家ごとの値（data/home.env、NAME=値）。なければ空。"""
    p = HERE.parent.parent / "data" / "home.env"
    lines = p.read_text(encoding="utf-8").splitlines() if p.exists() else []
    return dict(l.split("=", 1) for l in lines if "=" in l and not l.startswith("#"))


def main():
    env = home_env()
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--clips", type=Path)
    ap.add_argument("--events", type=Path)
    ap.add_argument("--out", type=Path)
    ap.add_argument("--watch", type=Path, help="見張りモードの保存先（clips/、watch.jsonl、labels.jsonl を使う）")
    ap.add_argument("--host", default=env.get("UMAYADO_LABEL_HOST", "127.0.0.1"), help="待ち受けアドレス（LAN 側）")
    ap.add_argument("--port", type=int, default=8950)
    ap.add_argument("--allow", action="append", default=None,
                    help="接続を許すネットワーク（複数可）")
    args = ap.parse_args()
    if args.watch:
        args.clips = args.clips or args.watch / "clips"
        args.events = args.events or args.watch / "watch.jsonl"
        args.out = args.out or args.watch / "labels.jsonl"
    if not args.clips or not args.out:
        sys.exit("--clips と --out（または --watch）を指定する")
    allow = [ipaddress.ip_network(a) for a in (args.allow or [env.get("UMAYADO_LABEL_ALLOW", "127.0.0.0/8")])]
    if ipaddress.ip_address(args.host).is_unspecified:
        sys.exit("全アドレスでの待ち受けはしない。LAN 側のアドレスを --host で指定する")
    srv = ThreadingHTTPServer((args.host, args.port), make_handler(args, allow))
    print(f"http://{args.host}:{args.port}/  （許可: {', '.join(map(str, allow))}）", flush=True)
    print(f"結果: {args.out}", flush=True)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
