#!/usr/bin/env python3
"""同梱のフック: 書き起こした文字の頭が、登録した呼び名に似ているときだけ、次へ流す。

音で名前と判断しても、文字にしたら呼び名らしい音がないことがある（テレビの声など）。それを止める。
漢字の読みを付ける部品（kana.py）が要る。

    [[hook]]
    name = "name_check"
    on = ["transcript"]
    run = ["…/venv/bin/python", "-I", "hooks/name_check.py"]
    emit = "called"          # 似ていたときだけ流れる。次のフックは on = ["called"] にする
"""

import argparse
import json
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from kana import to_kana

ROWS = {"a": "あかさたなはまやらわがざだばぱぁゃゎ", "i": "いきしちにひみりぎじぢびぴぃ", "u": "うくすつぬふむゆるぐずづぶぷぅゅゔ",
        "e": "えけせてねへめれげぜでべぺぇ", "o": "おこそとのほもよろをごぞどぼぽぉょ"}
VOWEL = {c: v for v, row in ROWS.items() for c in row}


def plain(s: str) -> str:
    """ひらがなだけにし、のばす音を除く（おーい、おおい、おい は同じになる）。"""
    out, last = "", None
    for c in s:
        v = VOWEL.get(c)
        if c in "んっ":
            out, last = out + c, None
        elif v and not (last and ((c in "あいうえお" and v == last) or (c == "う" and last == "o") or (c == "い" and last == "e"))):
            out, last = out + c, v
    return out


def spell(text: str, name: str, reading: str) -> str:
    """登録した名前の漢字や英字の部分（おーいMuse の Muse）が文字に出ていたら、読みに置き換える。"""
    m = re.fullmatch(r"([ぁ-ゖァ-ヺー]*)(.*?)([ぁ-ゖァ-ヺー]*)", name)
    if not m or not m[2] or not (reading.startswith(m[1]) and reading.endswith(m[3])):
        return text
    core = reading[len(m[1]) : len(reading) - len(m[3])]
    return re.sub(re.escape(m[2]), lambda _: core, text, flags=re.IGNORECASE)


def difference(text: str, name: str) -> int:
    """文字の頭からの一部と、呼び名との、かなの違いの数（いちばん小さいもの）。"""
    want = plain(to_kana(name))
    row = list(range(len(want) + 1))
    best = row[-1]
    for i, x in enumerate(plain(to_kana(text))[: 2 * len(want) + 2], 1):
        new = [i]
        for j, y in enumerate(want, 1):
            new.append(min(new[-1] + 1, row[j] + 1, row[j - 1] + (x != y)))
        row, best = new, min(best, new[-1])
    return best


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--max", type=float, default=0.5, help="許す違い（呼び名のかなの数に対する割合）")
    ap.add_argument("--name", help="呼びかけ全体の読み（ひらがな）。省くと、登録した呼び名から付ける。漢字や英字の名前では書く")
    a = ap.parse_args()
    e = json.load(sys.stdin)
    reading = a.name or e["name"]
    n, size = difference(spell(e["text"], e["name"], reading), reading), len(plain(to_kana(reading)))
    if size == 0 or n > a.max * size:
        print(f"呼び名に似ていないので、止めた（違い {n}/{size}）", file=sys.stderr)
        sys.exit()  # 標準出力に何も出さなければ、次へ流れない
    # data は出した JSON に入れ替わるので、書き起こしの確信度などを引き継ぐ
    print(json.dumps({**(e.get("data") or {}), "text": e["text"], "difference": n}))
