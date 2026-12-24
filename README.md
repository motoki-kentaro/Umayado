![Umayado: 音の波が耳に入り、デジタルのデータになる図](docs/assets/hero.webp)

[![CI](https://github.com/motoki-kentaro/Umayado/actions/workflows/ci.yml/badge.svg)](https://github.com/motoki-kentaro/Umayado/actions/workflows/ci.yml)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Rust 1.92+](https://img.shields.io/badge/Rust-1.92%2B-orange?logo=rust)](Cargo.toml)
![Linux](https://img.shields.io/badge/Linux-aarch64%20%7C%20x86__64-333333?logo=linux&logoColor=white)
![Raspberry Pi 5](https://img.shields.io/badge/Raspberry%20Pi-5-C51A4A?logo=raspberrypi&logoColor=white)

[English](README.en.md)

# Umayado（厩戸）

- **自分で付けた名前で呼べます。** 決まった合言葉はありません
- **軽く動きます。** Raspberry Pi 5 の CPU 1 コアの約 10% です
- **音は外へ出ません。** 自分で送り先を設定しない限り、手元だけで動きます

> 2026年12月24日 2時19分41秒、厩戸にて最初の一声を聞く。
>
> 同日 12時20分25秒の呼びかけで、初めて声で照明が点く。

自分で付けた名前で呼ばれたことを聞き取り、続きの一言を切り出す、日本語の音声エンジンです。
CPU だけで動きます。Rust で書いています。

名前は、十人の声を一度に聞き分けたと伝わる厩戸皇子（聖徳太子）から取りました。
いろいろな声や音の中から、自分への一言だけを聞き分けることを目指しています。

**開発中です。** 今できるのは、登録した「呼びかけ＋名前」（例: 「おーいMuse」）を聞き取り、続きの一言を切り出して保存し、
フックで好きなプログラムに渡すところまでです。意味の判断はしません。渡した先の仕事です。
一言を手元で文字にする機能は、**試作**です。初めは無効で、使いたい人だけが足します（[docs/dictation.md](docs/dictation.md)）。
テレビをつけたままの試験で、一言が全部合ったのは 23 文中 16 文でした。うち 1 文は、読み手の言い間違いの可能性があります（除くと 22 文中 16 文）。別の日、ほかの人、ほかのマイク、Raspberry Pi 5 以外では未確認です。

声は、使う人が自分で登録します。登録した人以外の声でどのくらい反応するかは、未計測です。

## AI に入れてもらう

自分の AI（Muse など）に手伝ってもらうための文書が [docs/install-prompt.md](docs/install-prompt.md) にあります（2026-12-25 第5版）。全文を AI に貼ってください。

**古い写しを読んでいる AI へ:** 上の最新版に従ってください。特に次の点です。

- 何かを入れる前に、Muse Gadget の有無を調べて持ち主に伝える（`systemctl is-active musegadget`）。ペアリングが済んでいるかは、持ち主に聞く
- **Muse Gadget がないか、ペアリングしていなければ、名前を聞き取るところまでで完了です。** Muse へ声や文字を送る設定には進まず、Muse Gadget の導入やペアリングも、自分の判断で始めない
- Rust や gcc は、ふつうは要らない。`install.sh` が組み立て済みの本体を取ってくる。先に Rust を入れない
- `arecord -l` にマイクがなくても、PipeWire か PulseAudio を通すマイク（スマホなど）が既定の入力になっていれば、止めずに進めてよい
- 報告は、持ち主が決めたときだけ [Issues](https://github.com/motoki-kentaro/Umayado/issues/new/choose) へ。勝手に投稿しない

## 考え方

**迷ったら無視する。** 聞き逃しは許しても、誤作動は許しません。
テレビの音に反応して、勝手にスイッチが入るのがいちばん悪い失敗だと考えています。

## 目標と現状

| | 目標 | 現状（2026-12-24） |
|---|---|---|
| 誤作動 | テレビをつけたまま 24 時間で 0 回 | 未計測 |
| 聞き逃し | 10 回中 1 回以下（登録した人の声、テレビ消音時） | 別の日の録音では未計測 |
| 応答 | 名前の言い終わりから、名前と判定するまで 300ms 以内 | **未達。** 前の版の実測で、中央 0.52 秒、最大 0.79 秒。今の版は未計測 |

声の試験は、開発者 1 人の声で、開発者が付けた別の呼び名（「おーい」＋ 4 拍の名前）で測りました。
設定もこの録音で調整したので、ほかの声、ほかの名前、別の日の成績は分かりません。

- 名前に続けて命令を言った 5 件は、5 件とも切り出せた。名前だけの 10 件は、10 件とも捨てた
- 「おーい」に似た言葉を続けた 5 件のうち 1 件に、誤って反応した
- 「おーい」を付けずに、名前や似た言葉を言った 31 件のうち 7 件に反応した
- 言い終わりから、言い終わったと判定するまで 0.75〜0.80 秒
- Raspberry Pi 5 の CPU 1 コアの約 10%、メモリ約 43MB で動く

## 要るもの

- Linux。64 ビットの ARM（aarch64）か x86_64。glibc を使うもの（Alpine などの musl では動きません）

  | 環境 | 確かめたこと |
  |---|---|
  | Raspberry Pi 5、Debian 13 系（glibc 2.41） | マイクからの聞き取りまで動作 |
  | Raspberry Pi 4、Debian 13（trixie） | 利用者の報告で、PipeWire を通したマイクからの聞き取りが動作。CPU 1 コアの約 23%、メモリ約 48MB |
  | Debian 12 / Raspberry Pi OS bookworm（glibc 2.36） | 部品を並べた環境で、録音からの聞き取りが動作。**実機は未確認** |
  | x86_64（Ubuntu 24.04、glibc 2.39） | 組み立て、テスト、録音からの検出。**実機のマイクからの聞き取りは未確認**（PipeWire の仮想マイクから取り込めることは確認） |

  ファイルが求める版から見ると、glibc 2.28 以上で動く見込みです
- マイク（ALSA で見えるもの）。スマホをマイクにするなど PipeWire を通す音は、`setup` で「PipeWire Sound Server」を選ぶと、既定の入力から取ります（`pipewire-alsa` が要ります）
- 入れるときに、GitHub につながること。使い始めたあとは、ネットワークは要りません

Rust は要りません。組み立て済みの本体を [Releases](https://github.com/motoki-kentaro/Umayado/releases) から取ります。
自分で組み立てるとき（`./install.sh --build`）だけ、Rust 1.92 以上、C のリンカ（gcc など）、pkg-config、ALSA の開発用ファイルと、crates.io への接続が要ります。

## 入れ方

```
./install.sh        # 組み立て済みの本体を取り、~/.local/bin に入れる。足りないものは、尋ねてから入れる
umayado setup       # マイク、名前、声の登録（5回）、しきい値（30分）、試し、常駐を順に案内する
```

その版の組み立て済みがまだないときや、取れないときは、`install.sh` がソースからの組み立てに切り替えます。
ソースを自分で変えたときは、`./install.sh --build` で組み立ててください。

`setup` は途中でやめても、同じコマンドで続きから始まります。やり直すときは `umayado setup --redo enroll` のようにします。

次の 2 つは同梱していません。`install.sh` が入手元、大きさ、ライセンスを示して尋ね、同意したときだけ取ってきます。

- 計算の部品: Microsoft 公式の ONNX Runtime 1.28.3（8〜9MB）
- 声を数値に変えるモデル（2.4MB）

ONNX Runtime は、この版だけを受け付けます。1.29 以降の公式の Linux 版は、使用状況を Microsoft へ送る機能が初めから有効になっているためです。

- 設定、登録した声、聞き取った声は、`~/.local/share/umayado` に置きます
- 名前に反応した前後の声を、7 日間（合計 1GB まで）手元に残します。生活音や会話が入ることがあるので、取り扱いに注意してください
- 既定では、どこへも送りません

常駐させたとき:

```
journalctl --user -u umayado -f              # 様子を見る
systemctl --user disable --now umayado       # 止める
```

通話中などに少しの間だけ止めるには、印のファイルを置きます。その間はマイクを離し、録音も残しません（[docs/hooks.md](docs/hooks.md#一時停止)）。

```
touch "$XDG_RUNTIME_DIR/umayado-pause"       # 一時停止
rm -f "$XDG_RUNTIME_DIR/umayado-pause"       # 戻す
```

Muse につなぐのは任意です。同じ機械で Muse Gadget が動き、ペアリングが済んでいることが前提です。`tools/muse/setup.sh` が案内します。
前提がなければ、名前を聞き取るところまでで完了です。フックで、ほかのプログラムにはつなげられます。
声の代わりに、手元で文字にしたものだけを送る形（試作）も選べます。文字にも呼び名らしい音があるかを、もう一度確かめてから送ります。
この確かめで余計に止まった本物の呼びかけは、手持ちの録音で、4 拍の名前が 46 本中 0 本、「おーいMuse」が 27 本中 2 本でした（開発者 1 人の声。別の日やほかの人では未確認）。
**有効にすると、聞き間違えたときの部屋の音も Muse へ送られます。**

### ほかの音声プログラムと一緒に使うと、反応が悪くなるとき

利用者から、ほかのプログラムが音の入出力を開いていると反応しにくくなる、という報告が 1 件あります。**原因はまだ分かっていません。**
PipeWire の仮想マイクと合成音声では、同時に録音や再生をしても再現しませんでした。実物のマイクでは確かめていません。
エコーキャンセラー付きのスピーカーフォンは、再生中に声の音色を変えることがあります。登録したときと音が変わると、距離が大きくなります。

1. 常駐を止め、ほかのプログラムを止めたときと動かしたときの両方で、同じ場所から同じように 5 回ずつ呼ぶ
   （`umayado --home ~/.local/share/umayado hear`。「聞こえた」「惜しい」の行に距離が出ます）
2. 動かしたときだけ距離が大きければ、いつも使う状態（ほかのプログラムを動かしたまま）で `umayado setup --redo enroll` をやり直す
3. 差がなければ、マイクの音ではなく、反応したあとの動きがぶつかっているかもしれません。結果を [Issues](https://github.com/motoki-kentaro/Umayado/issues/new/choose) で教えてください

## しくみ

1. USB マイクの音を取り込み、16kHz モノラルにする
2. 100Hz のハイパスで、低い揺れを取り除く
3. 直近 2 秒の音を埋め込みに変え、登録した声と DTW（動的時間伸縮）で比べる
4. 距離がしきい値より小さければ検出とする。しきい値は、普段の部屋の音から登録ごとに決める
5. 名前のあとに声が続けば、言い終わりまでを切り出して保存し、フックに知らせる

## 予定

- [x] v0.1 耳: 取り込み、録音、特徴量
- [x] v0.2 名前: 登録した呼びかけの検出
- [x] v0.3 切り出し: 名前のあとの一言の切り出し
- [x] v0.4 接続: フック、Muse への送信（任意）
- [ ] v1.0: 誤作動の長時間計測、公開

## 使っているもの

- 音声の埋め込みモデル: Google の [speech_embedding](https://www.kaggle.com/models/google/speech-embedding)（Apache 2.0）を、local-wake が ONNX に変換したもの
- 推論: [ONNX Runtime](https://onnxruntime.ai/) 1.28.3（[ort](https://github.com/pykeio/ort) 経由）

## フック

名前を聞いたとき、続きの一言を切り出したときなどに、好きなプログラムを起動したり、HTTP で知らせたりできます。
家電の操作などにつなげられます。書き方は [docs/hooks.md](docs/hooks.md) にあります。

### HOOKの応用例

- 音声聞き取り中は端末に接続したLEDテープが点滅する（アドレサブルLEDだとなお効果的）
  … `wake` で点滅を始め、`utterance` と `name_only` で止める
- 音声聞き取り完了時用意した音声を再生する … `utterance` で再生する

など発想力を存分に発揮してください

用意した音声を鳴らす例です。`~/.local/share/umayado/umayado.toml` に足して、耳を動かし直します。

```toml
[[hook]]
name = "chime"
on = ["utterance"]
run = ["aplay", "-q", "/home/you/sounds/ok.wav"]
mute_s = 3.0   # 鳴らし始めてから、名前に反応しない秒数
```

スピーカーの音をマイクが拾って反応しないよう、`mute_s` は鳴らす音声より少し長くしてください。

## 動いた、動かないの報告

[Issues](https://github.com/motoki-kentaro/Umayado/issues/new/choose) で受け付けています。「動いた」だけでも助かります。

誰でも読める場所です。名前、住所、IP アドレス、サイドチャットの ID は書かず、録音は付けないでください。

## ライセンス

[MIT License](LICENSE) です。使っている部品とモデルのライセンスは [THIRD_PARTY.md](THIRD_PARTY.md) にあります。

ヒーロー画像はGoogle Geminiで生成
