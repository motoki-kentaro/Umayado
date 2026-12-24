#!/usr/bin/env python3
"""配る本体に入る Rust の部品と、Rust の標準ライブラリの、ライセンスの本文を1つにまとめて標準出力に書く。"""
import html
import json
import re
import subprocess
import sys
from pathlib import Path

TARGETS = ("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu")
NAMES = ("LICEN", "COPY", "NOTICE", "UNLICENSE")
ROOT = Path(__file__).resolve().parents[2]


def run(*cmd):
    return subprocess.run(cmd, cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True).stdout


packages = {}
for target in TARGETS:
    meta = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target))
    for p in meta["packages"]:
        if p["source"]:  # 厩戸自身は LICENSE を別に載せる
            packages[p["name"], p["version"]] = p

# 同じ本文は1回だけ載せ、使っている部品をまとめて書く。
texts = {}
missing = []
for (name, version), p in sorted(packages.items()):
    files = sorted(f for f in Path(p["manifest_path"]).parent.iterdir() if f.is_file() and f.name.upper().startswith(NAMES))
    label = f"{name} {version} ({p['license']})"
    if not files:
        missing.append(f"{label} by {', '.join(p['authors']) or 'unknown'}, {p['repository']}")
    for f in files:
        texts.setdefault(f.read_text(encoding="utf-8", errors="replace").strip(), []).append(f"{label}: {f.name}")

copyright_html = Path(run("rustc", "--print", "sysroot").strip(), "share/doc/rust/COPYRIGHT-library.html")
if not copyright_html.is_file():
    sys.exit(f"Rust の標準ライブラリの著作権表示がない: {copyright_html}")
std = re.sub(r"<(style|script)\b.*?</\1>", "", copyright_html.read_text(encoding="utf-8"), flags=re.S)
std = html.unescape(re.sub(r"<[^>]+>", "", std))
std = re.sub(r"\n\s*\n\s*\n+", "\n\n", std).strip()

line = "=" * 78
print("Umayado (https://github.com/motoki-kentaro/Umayado)\n")
print((ROOT / "LICENSE").read_text(encoding="utf-8").strip())
print(f"\n{line}\nThis binary contains the following third-party software.\n")
for text, users in texts.items():
    print(f"{line}\n" + "\n".join(users) + f"\n{line}\n\n{text}\n")
if missing:
    print(f"{line}\nThese packages ship no license file. The texts of MIT and Apache-2.0 are above.\n{line}\n")
    print("\n".join(missing) + "\n")
print(f"{line}\nRust standard library\n{line}\n\n{std}")
