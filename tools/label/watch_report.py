#!/usr/bin/env python3
"""見張りモードの記録を、テレビの時間帯で分けて集計する（標準ライブラリのみ、読むだけ）。

テレビの状態は時刻からの推定で、実際についていたかは確かめていない。
見張っていた時間は stats.jsonl（1分ごと）から数える。境目をまたぐ1分は、その終わりの時刻で分ける。
検出は、○×の記録（labels.jsonl）で 本物 / 誤作動 / 録音の再生 / 未確認 に分ける。
録音の再生は、本物にも誤作動にも数えない。

  python3 tools/label/watch_report.py [--since 2026-12-24T02:33:35] [--until ...] [--tv-from 07:30] [--tv-to 24:00] [--bins 30]
"""
import argparse
import json
from collections import Counter
from datetime import datetime
from pathlib import Path


def read(p):
    out = []
    if p.exists():
        for line in p.read_text(encoding="utf-8").splitlines():
            try:
                out.append(json.loads(line))
            except json.JSONDecodeError:
                continue
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--watch", type=Path, default=Path("data/watch"))
    ap.add_argument("--since", default="", help="この時刻より後（JST、YYYY-MM-DDTHH:MM:SS）")
    ap.add_argument("--until", default="9999")
    ap.add_argument("--tv-from", default="07:30", help="テレビがついていると見込む時間帯の始まり")
    ap.add_argument("--tv-to", default="24:00", help="同じく終わり")
    ap.add_argument("--bins", type=int, default=0, help="この分数ごとの表も出す（60 の約数）")
    a = ap.parse_args()
    if a.bins and 60 % a.bins:
        ap.error("--bins は 60 の約数にする")
    ok = lambda r: a.since < r["ts"][:19] <= a.until
    ev = [r for r in read(a.watch / "watch.jsonl") if ok(r)]
    st = [r for r in read(a.watch / "stats.jsonl") if ok(r)]
    labels = {r["clip"]: r["label"] for r in read(a.watch / "labels.jsonl") if "clip" in r and "label" in r}

    def tv(ts):
        return a.tv_from <= ts[11:16] < a.tv_to

    # 1行ごとの見張り時間: 起動直後は uptime、以降は前の行との差
    secs, prev = [], None
    for r in st:
        t = datetime.fromisoformat(r["ts"])
        d = r["uptime_s"]
        if prev and r["uptime_s"] > prev[1]:
            d = min(d, (t - prev[0]).total_seconds())
        elif d > 90:  # 集計の始まりが途中のとき
            d = 60.0
        secs.append((r["ts"], d))
        prev = (t, r["uptime_s"])

    def row(name, evs, sec):
        det = Counter(labels.get(r["clip"], "unlabeled") for r in evs if r["kind"] == "detect")
        cand = [r for r in evs if r["kind"] != "detect"]
        h = sec / 3600
        near = f"{min(r['distance'] for r in cand):.4f}" if cand else "-"
        rate = f"{len(cand) / h:.1f}" if h else "-"
        unk = det["unlabeled"] + det["unknown"]
        print(f"| {name} | {h:.2f} | {sum(det.values())} | {det['real']} | {det['false']} | {det['playback']} | {unk} | {len(cand)} | {rate} | {near} |")

    head = "| 時間帯 | 見張り [時間] | 検出 | うち本物 | うち誤作動 | うち再生 | うち未確認 | 候補 | 候補/時 | 候補の最小距離 |\n|---|---|---|---|---|---|---|---|---|---|"
    if st:
        print(f"期間: {st[0]['ts'][:16]} 〜 {st[-1]['ts'][:16]}")
    print(f"テレビの状態は時刻（{a.tv_from}〜{a.tv_to}）からの推定。実際についていたかは確かめていない。\n")
    print(head)
    for name, want in (("テレビあり見込み", True), ("それ以外（テレビは不明）", False)):
        row(name, [r for r in ev if tv(r["ts"]) == want], sum(d for t, d in secs if tv(t) == want))
    row("合計", ev, sum(d for _, d in secs))
    if a.bins:
        key = lambda ts: f"{ts[5:10]} {ts[11:13]}:{int(ts[14:16]) // a.bins * a.bins:02d}"
        print("\n" + head)
        for k in sorted({key(t) for t, _ in secs} | {key(r["ts"]) for r in ev}):
            row(k + "〜", [r for r in ev if key(r["ts"]) == k], sum(d for t, d in secs if key(t) == k))


if __name__ == "__main__":
    main()
