# 使っている部品とモデルのライセンス

厩戸（Umayado）は [MIT License](LICENSE) です。次のものは、それぞれのライセンスに従います。

## 同梱していないもの

| もの | 使い方 | ライセンス |
|---|---|---|
| Google [speech_embedding](https://www.kaggle.com/models/google/speech-embedding) | 声を数値に変えるモデル。`install.sh` が、同意を得てから取る | Apache License 2.0 |
| [local-wake](https://github.com/st-matskevich/local-wake) 0.1.2 | 上のモデルを ONNX に変えたファイルの配布元。もとと同じ重みかは照合していない | MIT |
| [ONNX Runtime](https://github.com/microsoft/onnxruntime) 1.28.3 | 計算の部品。`install.sh` が、同意を得てから Microsoft 公式の配布物を取る（ライセンスの本文と ThirdPartyNotices も一緒に置く） | MIT |
| [Kanaria](https://huggingface.co/Parakeet-Inc/kanaria) v1.0（Parakeet Inc.） | 書き起こしのモデル（任意、試作）。`tools/dictation/setup.sh` が、同意を得てから取る（LICENSE、NOTICE も一緒に置く） | Apache License 2.0 |
| [ReazonSpeech k2 v2](https://huggingface.co/reazon-research/reazonspeech-k2-v2)（Reazon Human Interaction Lab） | Kanaria のもとになったモデル | Apache License 2.0 |
| [ModernBERT-Ja-70M](https://huggingface.co/sbintuitions/modernbert-ja-70m)（Copyright (c) 2025 SB Intuitions） | Kanaria の一部の初期値になったモデル | MIT |
| [fugashi](https://github.com/polm/fugashi) 1.5.2（MeCab を含む） | Muse へひらがなで送るときの部品（任意、試作）。`tools/muse/get_kana.sh` が、同意を得てから取る | MIT AND BSD-3-Clause |
| [UniDic](https://clrd.ninjal.ac.jp/unidic/)（Copyright (c) 2011-2017, The UniDic Consortium。[unidic-lite](https://github.com/polm/unidic-lite) 1.0.8 の中のもの） | 漢字の読みの辞書（任意、試作）。同じ道具が、ライセンスの本文と一緒に取る | BSD、LGPL、GPL から選ぶ（BSD として使う）。取り出しに使う unidic-lite は MIT |
| ALSA（libasound） | OS のものを使う | LGPL-2.1-or-later |

組み立て済みの本体には、下の Rust の部品と Rust の標準ライブラリのライセンスの本文（`umayado-licenses.txt`）を付けて配ります。
`install.sh` は、本体と一緒に `~/.local/share/umayado` に置きます。

## 本体に入る Rust の部品（67）

`Cargo.lock` の版。

| 部品 | 版 | ライセンス |
|---|---|---|
| [alsa](https://crates.io/crates/alsa) | 0.11.0 | Apache-2.0/MIT |
| [alsa-sys](https://crates.io/crates/alsa-sys) | 0.4.0 | MIT |
| [anstream](https://crates.io/crates/anstream) | 1.0.1 | MIT OR Apache-2.0 |
| [anstyle](https://crates.io/crates/anstyle) | 1.0.15 | MIT OR Apache-2.0 |
| [anstyle-parse](https://crates.io/crates/anstyle-parse) | 1.0.1 | MIT OR Apache-2.0 |
| [anstyle-query](https://crates.io/crates/anstyle-query) | 1.1.6 | MIT OR Apache-2.0 |
| [anyhow](https://crates.io/crates/anyhow) | 1.0.105 | MIT OR Apache-2.0 |
| [audio-codec-algorithms](https://crates.io/crates/audio-codec-algorithms) | 0.8.1 | 0BSD OR Apache-2.0 |
| [audioadapter](https://crates.io/crates/audioadapter) | 5.0.0 | MIT OR Apache-2.0 |
| [audioadapter-buffers](https://crates.io/crates/audioadapter-buffers) | 5.2.0 | MIT OR Apache-2.0 |
| [audioadapter-sample](https://crates.io/crates/audioadapter-sample) | 5.2.0 | MIT OR Apache-2.0 |
| [bitflags](https://crates.io/crates/bitflags) | 2.13.2 | MIT OR Apache-2.0 |
| [block-buffer](https://crates.io/crates/block-buffer) | 0.12.3 | MIT OR Apache-2.0 |
| [cfg-if](https://crates.io/crates/cfg-if) | 1.0.5 | MIT OR Apache-2.0 |
| [clap](https://crates.io/crates/clap) | 4.6.10 | MIT OR Apache-2.0 |
| [clap_builder](https://crates.io/crates/clap_builder) | 4.6.10 | MIT OR Apache-2.0 |
| [clap_lex](https://crates.io/crates/clap_lex) | 1.1.2 | MIT OR Apache-2.0 |
| [colorchoice](https://crates.io/crates/colorchoice) | 1.0.6 | MIT OR Apache-2.0 |
| [const-oid](https://crates.io/crates/const-oid) | 0.10.3 | Apache-2.0 OR MIT |
| [cpal](https://crates.io/crates/cpal) | 0.18.2 | Apache-2.0 |
| [cpufeatures](https://crates.io/crates/cpufeatures) | 0.3.2 | MIT OR Apache-2.0 |
| [crypto-common](https://crates.io/crates/crypto-common) | 0.2.2 | MIT OR Apache-2.0 |
| [dasp_sample](https://crates.io/crates/dasp_sample) | 0.11.0 | MIT OR Apache-2.0 |
| [digest](https://crates.io/crates/digest) | 0.11.3 | MIT OR Apache-2.0 |
| [equivalent](https://crates.io/crates/equivalent) | 1.0.3 | Apache-2.0 OR MIT |
| [hashbrown](https://crates.io/crates/hashbrown) | 0.17.2 | MIT OR Apache-2.0 |
| [hound](https://crates.io/crates/hound) | 3.5.1 | Apache-2.0 |
| [hybrid-array](https://crates.io/crates/hybrid-array) | 0.4.16 | MIT OR Apache-2.0 |
| [indexmap](https://crates.io/crates/indexmap) | 2.15.0 | Apache-2.0 OR MIT |
| [is_terminal_polyfill](https://crates.io/crates/is_terminal_polyfill) | 1.70.2 | MIT OR Apache-2.0 |
| [itoa](https://crates.io/crates/itoa) | 1.0.19 | MIT OR Apache-2.0 |
| [libc](https://crates.io/crates/libc) | 0.2.192 | MIT OR Apache-2.0 |
| [libloading](https://crates.io/crates/libloading) | 0.9.0 | ISC |
| [matrixmultiply](https://crates.io/crates/matrixmultiply) | 0.3.11 | MIT/Apache-2.0 |
| [memchr](https://crates.io/crates/memchr) | 2.8.4 | Unlicense OR MIT |
| [ndarray](https://crates.io/crates/ndarray) | 0.17.2 | MIT OR Apache-2.0 |
| [num-complex](https://crates.io/crates/num-complex) | 0.4.6 | MIT OR Apache-2.0 |
| [num-integer](https://crates.io/crates/num-integer) | 0.1.47 | MIT OR Apache-2.0 |
| [num-traits](https://crates.io/crates/num-traits) | 0.2.19 | MIT OR Apache-2.0 |
| [ort](https://crates.io/crates/ort) | 2.0.0-rc.15 | MIT OR Apache-2.0 |
| [ort-sys](https://crates.io/crates/ort-sys) | 2.0.0-rc.15 | MIT OR Apache-2.0 |
| [pin-project-lite](https://crates.io/crates/pin-project-lite) | 0.2.19 | Apache-2.0 OR MIT |
| [primal-check](https://crates.io/crates/primal-check) | 0.3.4 | MIT OR Apache-2.0 |
| [rawpointer](https://crates.io/crates/rawpointer) | 0.2.1 | MIT/Apache-2.0 |
| [realfft](https://crates.io/crates/realfft) | 3.5.1 | MIT |
| [rubato](https://crates.io/crates/rubato) | 5.1.1 | MIT OR Apache-2.0 |
| [rustfft](https://crates.io/crates/rustfft) | 6.4.1 | MIT OR Apache-2.0 |
| [serde](https://crates.io/crates/serde) | 1.0.230 | MIT OR Apache-2.0 |
| [serde_core](https://crates.io/crates/serde_core) | 1.0.230 | MIT OR Apache-2.0 |
| [serde_json](https://crates.io/crates/serde_json) | 1.0.157 | MIT OR Apache-2.0 |
| [serde_spanned](https://crates.io/crates/serde_spanned) | 1.1.3 | MIT OR Apache-2.0 |
| [sha2](https://crates.io/crates/sha2) | 0.11.3 | MIT OR Apache-2.0 |
| [smallvec](https://crates.io/crates/smallvec) | 1.16.7 | MIT OR Apache-2.0 |
| [strength_reduce](https://crates.io/crates/strength_reduce) | 0.2.4 | MIT OR Apache-2.0 |
| [strsim](https://crates.io/crates/strsim) | 0.11.1 | MIT |
| [toml](https://crates.io/crates/toml) | 1.2.3+spec-1.1.0 | MIT OR Apache-2.0 |
| [toml_datetime](https://crates.io/crates/toml_datetime) | 1.1.3+spec-1.1.0 | MIT OR Apache-2.0 |
| [toml_parser](https://crates.io/crates/toml_parser) | 1.1.7+spec-1.1.0 | MIT OR Apache-2.0 |
| [toml_writer](https://crates.io/crates/toml_writer) | 1.2.0+spec-1.1.0 | MIT OR Apache-2.0 |
| [tracing](https://crates.io/crates/tracing) | 0.1.45 | MIT |
| [tracing-core](https://crates.io/crates/tracing-core) | 0.1.37 | MIT |
| [transpose](https://crates.io/crates/transpose) | 0.2.3 | MIT OR Apache-2.0 |
| [typenum](https://crates.io/crates/typenum) | 1.20.1 | MIT OR Apache-2.0 |
| [utf8parse](https://crates.io/crates/utf8parse) | 0.2.2 | Apache-2.0 OR MIT |
| [windowfunctions](https://crates.io/crates/windowfunctions) | 0.1.1 | MIT |
| [winnow](https://crates.io/crates/winnow) | 1.0.5 | MIT |
| [zmij](https://crates.io/crates/zmij) | 1.0.23 | MIT |

## 組み立てのときだけ使う Rust の部品（11）

| 部品 | 版 | ライセンス |
|---|---|---|
| [autocfg](https://crates.io/crates/autocfg) | 1.5.2 | Apache-2.0 OR MIT |
| [clap_derive](https://crates.io/crates/clap_derive) | 4.6.9 | MIT OR Apache-2.0 |
| [heck](https://crates.io/crates/heck) | 0.5.0 | MIT OR Apache-2.0 |
| [pkg-config](https://crates.io/crates/pkg-config) | 0.3.34 | MIT OR Apache-2.0 |
| [proc-macro2](https://crates.io/crates/proc-macro2) | 1.0.107 | MIT OR Apache-2.0 |
| [quote](https://crates.io/crates/quote) | 1.0.47 | MIT OR Apache-2.0 |
| [serde_derive](https://crates.io/crates/serde_derive) | 1.0.230 | MIT OR Apache-2.0 |
| [syn](https://crates.io/crates/syn) | 2.0.119 | MIT OR Apache-2.0 |
| [syn](https://crates.io/crates/syn) | 3.0.10 | MIT OR Apache-2.0 |
| [unicode-ident](https://crates.io/crates/unicode-ident) | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| [visibility](https://crates.io/crates/visibility) | 0.1.1 | Zlib OR MIT OR Apache-2.0 |
