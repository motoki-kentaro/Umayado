# 組み立て済みの本体を配る

`install.sh` は、`Cargo.toml` の `version` と同じ版のリリース（`v0.4.0` など）から、組み立て済みの本体を取ります。
その版のリリースがまだなければ、ソースから組み立てます。

## 出し方

1. 本体を変えたら、`Cargo.toml` の `version` を上げて main に取り込む。`Cargo.lock` の3か所も変わる（`cargo check` で直る）
   上げ忘れると、`install.sh` は前の版の本体を入れます
2. GitHub の Actions で「配布物」を開き、main で「Run workflow」を押す。15分ほどで、**下書き**のリリースができる
3. [Releases](https://github.com/motoki-kentaro/Umayado/releases) で下書きの中身を見て、「Publish release」を押す。**ここで初めて公開される**

公開した版の中身は差し替えず、直すときは版を上げます。

## 配るもの

| ファイル | 中身 |
|---|---|
| `umayado-aarch64-unknown-linux-gnu` | 64 ビットの ARM（Raspberry Pi など）用の本体 |
| `umayado-x86_64-unknown-linux-gnu` | x86_64 用の本体 |
| `umayado-licenses.txt` | 本体に入っている部品のライセンスの本文 |
| `SHA256SUMS` | 上の3つの SHA-256。`install.sh` が確かめる |

モデルと ONNX Runtime は入れません。`install.sh` が、同意を得てから取ります。

## 自動で確かめていること

- 本体は glibc 2.28 の環境（AlmaLinux 8）で組み立て、それより新しい glibc を求めていないことを確かめる
- Rust も gcc もない Debian 12、Debian 13、AlmaLinux 8 のコンテナ（ARM と x86_64）で、`install.sh` から入って起動する
- SHA-256 が合わない本体は入れない

マイクからの聞き取りと `umayado setup` は、確かめていません。実機で試してください。
