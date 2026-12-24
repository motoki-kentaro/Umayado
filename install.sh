#!/usr/bin/env bash
# 厩戸（Umayado）を入れる。組み立て済みの本体を使うか、ソースから組み立てる。
#   ./install.sh                 組み立て済みを取って ~/.local/bin に入れる（Rust は要らない）
#                                dist/ に組み立て済みがあれば、それを使う。どちらもなければ組み立てる
#   ./install.sh --build         必ずソースから組み立てる（ソースを自分で変えたときはこちら）
#   ./install.sh --prebuilt 場所  組み立て済みを使う（フォルダか https:// の場所。SHA256SUMS で確かめる）
# 足りないパッケージがあるときだけ、理由を出して、尋ねてから sudo を使う。
# 置き場所を変える: UMAYADO_BIN（既定 ~/.local/bin）、UMAYADO_HOME（既定 ~/.local/share/umayado）
set -euo pipefail
cd "$(dirname "$0")"
BIN="${UMAYADO_BIN:-$HOME/.local/bin}"
DATA="${UMAYADO_HOME:-$HOME/.local/share/umayado}"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)"
RELEASE_URL=https://github.com/motoki-kentaro/Umayado/releases/download/v$VERSION
NEED_RUST=1.92          # ort 2.0.0-rc.15 が求める版
NEED_GLIBC=2.28         # 公式の ONNX Runtime 1.28.3 に要る版は 2.27。Rust の本体と合わせ、少し余裕を持たせる
ORT_VER=1.28.3          # 1.29 以降の公式の Linux 版は、使用状況を送る機能が初めから有効なので使わない
ORT_URL=https://github.com/microsoft/onnxruntime/releases/download/v$ORT_VER
MODEL_URL=https://raw.githubusercontent.com/st-matskevich/local-wake/v0.1.2/lwake/models/speech-embedding.onnx
MODEL_SHA=0140c2b1455c016783f9b859e16f47b5187c69079503cd053f406b86f9094560

say() { printf '%s\n' "$*"; }
die() { printf '★ %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }
older() { [ "$1" != "$2" ] && [ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | head -1)" = "$1" ]; }
yes() { # 答えられないとき（端末がないとき）は「いいえ」
    local a=""
    read -r -p "$1 [y/N] " a || true
    case "$a" in y|Y|yes|はい) return 0 ;; *) return 1 ;; esac
}

mode=auto; from=dist
case "${1:-}" in
    "") ;;
    --build) mode=build ;;
    --prebuilt) mode=prebuilt; from="${2:?--prebuilt には場所が要ります}" ;;
    *) sed -n '2,8p' "$0"; exit 2 ;;
esac

# --- この機械で動くか ---
[ "$(uname -s)" = Linux ] || die "Linux だけで動きます（いまは $(uname -s)）。"
[ "$(id -u)" != 0 ] || die "root では実行しないでください。必要なときだけ、尋ねてから sudo を使います。"
arch="$(uname -m)"
case "$arch" in
    x86_64)
        ort_name="onnxruntime-linux-x64-$ORT_VER"; ort_size=9.1MB
        ort_tgz_sha=db14e4863bd37893fc59729d986ab2a0d043d10b7d44da1913c4982b7e3d009c
        ort_so_sha=5a1ce74e56e8c4b278d5a9e9d12b7192d9f70811084dde9616da4fa1710efc5a ;;
    aarch64)
        [ "$(getconf LONG_BIT)" = 64 ] || die "OS が 32 ビットです。64 ビット版の OS が要ります。"
        ort_name="onnxruntime-linux-aarch64-$ORT_VER"; ort_size=8.1MB
        ort_tgz_sha=6c6b1ae96d7b0be9f555092857c6a4f2b0b5587a5298d732d9e52e8253038ce7
        ort_so_sha=c17d9c3b522c69594ef2b077d7f27a92ff0635d9df0c68c8997b7cad7bf71c61 ;;
    *) die "この CPU（$arch）には対応していません。x86_64 か、64 ビットの ARM（aarch64）が要ります。" ;;
esac
glibc="$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}' || true)"
[ -n "$glibc" ] || die "glibc が見つかりません（Alpine などの musl には対応していません）。"
if older "$glibc" "$NEED_GLIBC"; then
    die "glibc $glibc では動きません。$NEED_GLIBC 以上が要ります。"
fi
say "この機械: Linux $arch、glibc $glibc … 対応しています"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
name="umayado-$arch-unknown-linux-gnu"

place() { # 使っている最中でも置き換えられるよう、別名で写してから入れ替える
    mkdir -p "$BIN"
    install -m 0755 "$1" "$BIN/.umayado.new"
    if ! "$BIN/.umayado.new" --version; then
        rm -f "$BIN/.umayado.new"
        return 1
    fi
    [ ! -e "$BIN/umayado" ] || cp -p "$BIN/umayado" "$BIN/umayado.old"
    mv "$BIN/.umayado.new" "$BIN/umayado"
}

fetch() { # 場所/ファイル名 → $tmp
    case "$from" in
        https://*) have curl || return 1
            curl -fsSL --proto '=https' --connect-timeout 20 --max-time 600 -o "$tmp/$1" "$from/$1" ;;
        *://*) die "https:// だけに対応しています: $from" ;;
        *) [ -f "$from/$1" ] && cp "$from/$1" "$tmp/$1" ;;
    esac
}

check() { # ファイル名。$tmp の中身を SHA256SUMS と比べる
    local want
    want="$(awk -v n="$1" '$2 == n || $2 == "*" n {print $1}' "$tmp/SHA256SUMS")"
    [ -n "$want" ] || die "SHA256SUMS に $1 がないので、使いません。"
    printf '%s  %s\n' "$want" "$tmp/$1" | sha256sum -c --quiet - || die "$1 の中身が SHA256SUMS と違うので、使いません。"
}

alsa_runtime() { # 組み立て済みを動かすのに要る ALSA の部品。なければ、尋ねてから入れる
    if ! have ldd || ! ldd "$1" 2>/dev/null | grep -q 'libasound\.so\.2 => not found'; then return 0; fi
    local cmd=()
    if have apt-get; then
        # Debian 13、Ubuntu 24.04 からは名前が違う
        if apt-cache show libasound2t64 >/dev/null 2>&1; then cmd=(sudo apt-get install -y libasound2t64)
        else cmd=(sudo apt-get install -y libasound2); fi
    elif have dnf; then cmd=(sudo dnf install -y alsa-lib)
    elif have pacman; then cmd=(sudo pacman -S --needed alsa-lib)
    else die "ALSA の部品（libasound.so.2）がありません。入れてから、もう一度実行してください。"
    fi
    say "マイクの音を取り込む部品（ALSA）が足りません。管理者の権限（sudo）で、次を実行します:"
    say "  ${cmd[*]}"
    yes "実行してよいですか？" || die "入れませんでした。上のものを入れてから、もう一度実行してください。"
    "${cmd[@]}"
}

licenses=
prebuilt() {
    fetch "$name" || return 1
    fetch SHA256SUMS || die "組み立て済みはありますが、SHA256SUMS を取れないので使いません。"
    check "$name"
    say "組み立て済みを使います（$from/$name、中身は確認済み）"
    if fetch umayado-licenses.txt; then
        check umayado-licenses.txt
        licenses="$tmp/umayado-licenses.txt"
    fi
    alsa_runtime "$tmp/$name"
    place "$tmp/$name" || die "組み立て済みが、この機械では動きませんでした。./install.sh --build で組み立ててください。"
}

packages() { # 組み立てに足りないものを調べて、尋ねてから入れる
    local miss=() why=() pkgs=() cmd=()
    if ! have cc; then miss+=(cc); why+=("C のリンカ（Rust の本体をつなぐ）"); fi
    if ! have pkg-config; then miss+=(pc); why+=("pkg-config（ALSA の場所を調べる）"); fi
    if ! have pkg-config || ! pkg-config --exists alsa; then miss+=(alsa); why+=("ALSA の開発用ファイル（マイクの音を取り込む）"); fi
    [ ${#miss[@]} -gt 0 ] || return 0
    say "組み立てに、次のものが足りません:"
    printf '  - %s\n' "${why[@]}"
    local m
    if have apt-get; then
        cmd=(sudo apt-get install -y)
        for m in "${miss[@]}"; do case $m in cc) pkgs+=(gcc libc6-dev) ;; pc) pkgs+=(pkg-config) ;; alsa) pkgs+=(libasound2-dev) ;; esac; done
    elif have dnf; then
        cmd=(sudo dnf install -y)
        for m in "${miss[@]}"; do case $m in cc) pkgs+=(gcc) ;; pc) pkgs+=(pkgconf-pkg-config) ;; alsa) pkgs+=(alsa-lib-devel) ;; esac; done
    elif have pacman; then
        cmd=(sudo pacman -S --needed)
        for m in "${miss[@]}"; do case $m in cc) pkgs+=(gcc) ;; pc) pkgs+=(pkgconf) ;; alsa) pkgs+=(alsa-lib) ;; esac; done
    else
        die "上のものを入れてから、もう一度実行してください。"
    fi
    say "管理者の権限（sudo）で、次を実行します:"
    say "  ${cmd[*]} ${pkgs[*]}"
    yes "実行してよいですか？" || die "入れませんでした。上のものを入れてから、もう一度実行してください。"
    "${cmd[@]}" "${pkgs[@]}"
}

build() {
    packages
    if ! have cargo && [ -x "$HOME/.cargo/bin/cargo" ]; then PATH="$HOME/.cargo/bin:$PATH"; fi
    have cargo && have rustc || die "Rust がありません。https://rustup.rs/ の手順で入れてから、もう一度実行してください（$NEED_RUST 以上）。"
    local rust
    rust="$(rustc --version | awk '{print $2}')"
    if older "${rust%%-*}" "$NEED_RUST"; then
        die "Rust $rust は古すぎます。$NEED_RUST 以上が要ります（rustup なら rustup update）。"
    fi
    say "組み立てます（Rust $rust）。部品を crates.io から取ります。"
    # 同じ機械で動いているものの邪魔をしないよう、優先度を下げる。
    nice cargo build --release --locked --bin umayado
    place "${CARGO_TARGET_DIR:-target}/release/umayado" || die "組み立てた本体が動きませんでした。"
}

case "$mode" in
    build) build ;;
    prebuilt) prebuilt || die "$from に $name が見つからないか、取れませんでした。" ;;
    auto)
        [ -f "$from/$name" ] || from="$RELEASE_URL"
        prebuilt || {
            say "組み立て済み（$from）を取れませんでした。まだ配っていない版か、curl がないか、ネットワークの問題です。"
            say "代わりに、ソースから組み立てます。"
            build
        } ;;
esac
say "入れました: $BIN/umayado"

# --- 置き場所。声を置くので、新しく作るときは本人だけが読めるようにする ---
[ -d "$DATA" ] || (umask 077; mkdir -p "$DATA")
mkdir -p "$DATA/models" "$DATA/lib" "$DATA/hooks"
install -m 0644 hooks/muse.py hooks/kana.py hooks/name_check.py "$DATA/hooks/"
[ -z "$licenses" ] || install -m 0644 "$licenses" "$DATA/umayado-licenses.txt"

# --- ONNX Runtime（計算の部品）。同梱していない。尋ねて、同意があったときだけ取る ---
ort="$DATA/lib/libonnxruntime.so"
same() { [ -f "$2" ] && printf '%s  %s\n' "$1" "$2" | sha256sum -c --quiet - >/dev/null 2>&1; }
ort_by_hand() {
    say "自分で置くには、次を取って展開し、lib/libonnxruntime.so.$ORT_VER を $ort という名前で置いてください。"
    say "  $ORT_URL/$ort_name.tgz"
    say "  中身は、使うときに SHA-256 を確かめます。"
}
if same "$ort_so_sha" "$ort"; then
    say "ONNX Runtime: 確認済み"
else
    [ ! -e "$ort" ] || say "★ $ort の中身が、求めているものと違います。"
    say ""
    say "計算の部品（ONNX Runtime）が要ります。厩戸には同梱していません。"
    say "  入手元:     Microsoft 公式の配布物 $ORT_VER（MIT License）"
    say "              $ORT_URL/$ort_name.tgz"
    say "  大きさ:     $ort_size（展開後は約 20〜24MB）"
    say "  置き場所:   $DATA/lib/"
    if ! have curl; then
        say "curl がないので、取れません。"; ort_by_hand
    elif yes "この条件で、取ってきてよいですか？"; then
        if ! curl -fL --proto '=https' --max-time 600 -o "$tmp/ort.tgz" "$ORT_URL/$ort_name.tgz"; then
            say "★ 取れませんでした。"; ort_by_hand
        elif ! same "$ort_tgz_sha" "$tmp/ort.tgz"; then
            say "★ 取ったものの中身（SHA-256）が違うので、使いません。"
        else
            tar xzf "$tmp/ort.tgz" -C "$tmp"
            same "$ort_so_sha" "$tmp/$ort_name/lib/libonnxruntime.so.$ORT_VER" || die "展開した中身（SHA-256）が違うので、使いません。"
            [ ! -e "$ort" ] || mv "$ort" "$ort.old"
            install -m 0644 "$tmp/$ort_name/LICENSE" "$DATA/lib/onnxruntime-LICENSE"
            install -m 0644 "$tmp/$ort_name/ThirdPartyNotices.txt" "$DATA/lib/onnxruntime-ThirdPartyNotices.txt"
            install -m 0755 "$tmp/$ort_name/lib/libonnxruntime.so.$ORT_VER" "$ort"
            say "ONNX Runtime を置きました（SHA-256 は確認済み）。"
        fi
    else
        say "取りませんでした。"; ort_by_hand
    fi
fi

# --- モデル。同梱していない。尋ねて、同意があったときだけ取る ---
model="$DATA/models/speech-embedding.onnx"
by_hand() {
    say "自分で置くには、次を実行してください。中身は、このあとの設定で SHA-256 を確かめます。"
    say "  curl -fL -o '$model' $MODEL_URL"
}
if same "$MODEL_SHA" "$model"; then
    say "モデル: 確認済み"
else
    [ ! -e "$model" ] || say "★ $model の中身が、求めているものと違います。"
    say ""
    say "声を数値に変えるモデルが要ります。厩戸には同梱していません。"
    say "  もと:       Google の speech_embedding（Apache License 2.0）"
    say "  入手元:     local-wake 0.1.2 が ONNX に変えたもの（local-wake は MIT License）"
    say "              $MODEL_URL"
    say "  大きさ:     2.4MB"
    say "  置き場所:   $model"
    if ! have curl; then
        say "curl がないので、取れません。"; by_hand
    elif yes "この条件で、取ってきてよいですか？"; then
        if ! curl -fL --proto '=https' --max-time 300 -o "$tmp/model" "$MODEL_URL"; then
            say "★ 取れませんでした。"; by_hand
        elif ! same "$MODEL_SHA" "$tmp/model"; then
            say "★ 取ったものの中身（SHA-256）が違うので、使いません。"
        else
            [ ! -e "$model" ] || mv "$model" "$model.old"
            install -m 0644 "$tmp/model" "$model"
            say "モデルを置きました（SHA-256 は確認済み）。"
        fi
    else
        say "取りませんでした。"; by_hand
    fi
fi

say ""
say "次は、マイクと名前の設定です（40分ほど。途中でやめても続きからできます）:"
case ":$PATH:" in *":$BIN:"*) run=umayado ;; *) run="$BIN/umayado" ;; esac
[ "$DATA" = "$HOME/.local/share/umayado" ] || run="$run --home '$DATA'"
say "  $run setup"
