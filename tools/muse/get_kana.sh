#!/usr/bin/env bash
# ひらがなにするための部品（fugashi と UniDic）を取る。tools/muse/setup.sh が、同意を得てから使う。
#   tools/muse/get_kana.sh 置き場所
# 決まった版だけを取り、SHA-256 を確かめる。部品は専用の venv に入れ、この機械のほかの Python は変えない。
set -euo pipefail
D="${1:?置き場所が要ります}"
URL="${UMAYADO_UNIDIC_URL:-https://files.pythonhosted.org/packages/55/2b/8cf7514cb57d028abcef625afa847d60ff1ffbf0049c36b78faa7c35046f/unidic-lite-1.0.8.tar.gz}"
SHA=db9d4572d9fdd4d00a97949d4b0741ec480ee05a7e7e2e32f547500dae27b245
command -v curl >/dev/null || { echo "curl がありません。"; exit 1; }
T="$(mktemp -d "$D/.new.XXXX")"; trap 'rm -rf "$T"' EXIT
if [ ! -f "$D/kana_dic/sys.dic" ]; then
    curl -fL --proto '=https,file' --max-time 1800 -o "$T/u.tar.gz" "$URL"
    printf '%s  %s\n' $SHA "$T/u.tar.gz" | sha256sum -c --quiet - || { echo "★ 辞書の中身（SHA-256）が違うので、使いません。"; exit 1; }
    mkdir "$T/u"; tar -xzf "$T/u.tar.gz" -C "$T/u" --strip-components=1 --no-same-owner
    cp "$T/u"/LICENSE* "$T/u/unidic_lite/dicdir/"
    rm -rf "$D/kana_dic"; mv "$T/u/unidic_lite/dicdir" "$D/kana_dic"
fi
if ! "$D/venv/bin/python" -I -c 'import fugashi' 2>/dev/null; then
    python3 -m venv --clear "$D/venv" || { echo "Python の venv が作れません（Debian なら python3-venv が要ります）。"; exit 1; }
    cat > "$T/req.txt" <<R
fugashi==1.5.2 --hash=sha256:809db19725a623b5f3f47c7c11909143bb14781569caa3211e6c813608a9a213 --hash=sha256:6464f747c38a1043c9a2da81975db8f2c9724ef59389754d8dae7328ed60a698 --hash=sha256:516d61660c7b2262047e531b0a99275ce63fd2256f30282fc5066160435478a6 --hash=sha256:ff899e1767024ba8bc53d8a2cf90bca19a6a54b14ddf05a75d04169f7acb262c --hash=sha256:ffe760c93e21896cc74066bc5e7dbee6e41a26199807c850b486e2e29b8a3131 --hash=sha256:83bc7bf08f81a3c3992bf10b8c681720898a826c6c3dffa80e1296e005f4bfb8 --hash=sha256:32e01a394011270078efb6c71ef188c327255544d953692cd82f7f726d59ecc4 --hash=sha256:0e79d3f09d847d07eddf8e62ad9840b11331102bc31ecd66455c62581af11638 --hash=sha256:79cf4b79809e7e9016dc179e35789bb6a0b9df44e03993835c23d5cb31994de2 --hash=sha256:71c0027aa11747adcb3753d31663290c53fea8007371f0b080c53c192918ceb9 --hash=sha256:deca2ff8310d482b802721814b61eeecc8596af396e346b70389ae3f912790c7 --hash=sha256:4b586b8dcdbff7bb95d36ff8c9ac7b041ed95ce4d8e734c383b3c4817e94f992
R
    "$D/venv/bin/python" -m pip install -q --disable-pip-version-check --no-deps --only-binary :all: --require-hashes -r "$T/req.txt"
fi
cd "$D" && [ "$("$D/venv/bin/python" -I -c 'import sys; sys.path.insert(0, "."); from kana import to_kana; print(to_kana("照明を消して"))')" = しょうめいをけして ] || { echo "★ 部品が正しく動きません。"; exit 1; }
