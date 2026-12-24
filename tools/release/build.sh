#!/usr/bin/env bash
# 配る本体を組み立てる。古い glibc（2.28）の AlmaLinux 8 のコンテナの中で、.github/workflows/release.yml から動かす。
#   /src … このリポジトリ（読むだけ）、/rust … Rust の道具一式（読むだけ）、/out … 出来上がりの置き場所
# 新しい OS で組み立てると、Raspberry Pi OS bookworm（glibc 2.36）などで動かなくなるため、コンテナを使う。
set -euo pipefail
export PATH="/rust/bin:$PATH" CARGO_HOME=/tmp/cargo CARGO_TARGET_DIR=/tmp/target
dnf install -y -q gcc pkgconf-pkg-config alsa-lib-devel
cd /src
cargo build --release --locked --bin umayado --config 'profile.release.strip="debuginfo"'

max=$(sed -n 's/^NEED_GLIBC=\([0-9.]*\).*/\1/p' install.sh)
need=$(objdump -T /tmp/target/release/umayado | grep -oE 'GLIBC_[0-9.]+' | sed 's/GLIBC_//' | sort -Vu | tail -1)
echo "本体が求める glibc: $need（install.sh の下限: $max）"
[ "$(printf '%s\n%s\n' "$need" "$max" | sort -V | tail -1)" = "$max" ]

/tmp/target/release/umayado --version
install -m 0755 /tmp/target/release/umayado "/out/umayado-$(uname -m)-unknown-linux-gnu"
