"""漢字まじりの書き起こしを、ひらがなにする（muse.py の --kana から使う）。

読みは fugashi（MeCab）と UniDic で付ける。辞書は、隣の kana_dic/ か、unidic-lite の入ったものを使う。
読み誤りはある。よく使う言葉の誤りだけ、先に直す。
"""

import re
from pathlib import Path

DIGITS = "〇一二三四五六七八九"
# 辞書が、話し言葉と違う読みを返すもの
FIXED = [("何曜日", "なんようび"), ("何時", "なんじ"), ("何分", "なんぷん"), ("何度", "なんど"), ("明日", "あした"), ("昨日", "きのう"),
         ("七時", "しちじ"), ("九時", "くじ"), ("四時", "よじ"), ("TV", "てれび"), ("ＴＶ", "てれび")]
MINUTES = {"一": "いっぷん", "二": "にふん", "三": "さんぷん", "四": "よんぷん", "五": "ごふん", "六": "ろっぷん", "七": "ななふん", "八": "はっぷん", "九": "きゅうふん", "十": "じゅっぷん"}

N = "[一二三四五六七八九十]"
KNOWN = re.compile(f"(?P<m>{N}+)分(?P<g>後?)(?![の前])|" + "|".join((f"(?<!{N})" if a[0] in "七九四" else "") + a for a, _ in FIXED))


def kanji_number(n: int) -> str:
    if n < 10:
        return DIGITS[n]
    if n < 100:
        a, b = divmod(n, 10)
        return ("" if a == 1 else DIGITS[a]) + "十" + (DIGITS[b] if b else "")
    if n < 1000:
        a, b = divmod(n, 100)
        return ("" if a == 1 else DIGITS[a]) + "百" + (kanji_number(b) if b else "")
    return str(n)


def hira(s: str) -> str:
    return "".join(chr(ord(c) - 0x60) if "ァ" <= c <= "ヶ" else c for c in s)


def minutes(m: re.Match) -> str:
    head, last = read(m["m"][:-1]), m["m"][-1]
    if last == "十" and head:
        return head + "じゅっぷん"
    return head + MINUTES[last]


def to_kana(text: str) -> str:
    text = re.sub(r"[0-9０-９]+", lambda m: kanji_number(int(m[0])), text)
    out, pos = "", 0
    # 読みを決めてある所で区切り、残りは、まとめて辞書に渡す（送り仮名と切り離すと、読みが変わるため）
    for m in KNOWN.finditer(text):
        out += read(text[pos : m.start()]) + (minutes(m) + ("ご" if m["g"] else "") if m["m"] else dict(FIXED)[m[0]])
        pos = m.end()
    return out + read(text[pos:])


def read(text: str) -> str:
    out = ""
    for w in fugashi_tagger()(text) if text else []:
        k = w.feature.kana
        out += hira(k if k and k != "*" else w.surface)
    return out


_tagger = None


def fugashi_tagger():
    global _tagger
    if _tagger is None:
        import fugashi

        d = Path(__file__).resolve().parent / "kana_dic"
        _tagger = fugashi.Tagger(f'-r "{d}/mecabrc" -d "{d}"' if d.is_dir() else "")
    return _tagger
