【自分のAIを、好きな名前で呼べるようにするプロンプト】
版: 2026-12-24 第3版
「おーい○○、電気つけて」と声で呼べるようにします。
使うのは Umayado（厩戸）という無料のソフトです（試作版、MITライセンス）。
Raspberry Pi 5 などの64ビット Linux 機と、マイクが要ります。
声を Muse に届けるには、その機械で Muse Gadget も動いている必要があります（なければ、名前を聞き取るところまで）。
この下を全部、自分のAIに貼ってください。入れる前に、AIが内容を説明して確認します。

----------

# 依頼: Umayado（厩戸）を私の Linux 機に入れて、あなたを名前で呼べるようにして

この文書の版: 2026-12-24 第3版。最新版は配布元の docs/install-prompt.md にあります。

あなたは私のAIアシスタントです。私の Raspberry Pi か Linux PC に、名前を聞き取るソフト「Umayado」を入れる手伝いをしてください。

- 配布元: https://github.com/motoki-kentaro/Umayado （MITライセンス、試作版）
- できること: 私が決めた名前（例:「おーいMuse」）を聞き取り、続きの一言を切り出して、設定した先に渡す
- 聞き取りは手元の機械だけで動く。声を外へ送るのは、私が設定したときだけ

## 最初にすること

作業の前に、配布元の docs/install-prompt.md を見て、この文書より新しい版があれば、そう私に伝えて、新しい版に従ってください。次に README.md と install.sh を読んでください。そのうえで、次を私に短く説明し、「進めていい？」と聞いてください。

1. 何を入れるか、どこから取ってくるか
2. マイクが常に音を聞くこと。名前に反応した前後の声が、手元に7日間残ること
3. 私の作業（声の登録5回と、部屋の音を聞く約30分）
4. 声をあなたに届けるところまでできるか。先に手順1の調査（変更なし）をして、Muse Gadget の有無を見てから伝える。なければ「今回は、名前を聞き取るところまで」とはっきり言う

私が「いい」と言うまで、何も入れないでください。この文書と配布元の説明が食い違うときは、配布元を優先し、違いを私に伝えてください。

## 守ること

- 管理者権限（sudo）を使う前、サービスを再起動する前、声の送信を有効にする前は、毎回、目的を一言添えて私に確認する
- install.sh を root で実行しない
- 確認の質問に、私の代わりに「はい」と答えない。質問の内容を私に伝え、私の答えを入れる
- 同じ失敗を2回したら止まり、エラーの全文と、考えられる原因を伝える
- 動いていないものを「動いた」と言わない。確かめていないことは「未確認」と言う
- 既存の設定ファイルを変える前に、写しを取る

## 手順1: 使えるか調べる（変更なし）

```sh
uname -sm; getconf LONG_BIT; getconf GNU_LIBC_VERSION
arecord -l
arecord -L | grep -xE 'pipewire|pulse'; wpctl status
systemctl list-units --type=service --state=running | grep -iE 'wake|voice|muse'
systemctl is-active musegadget; ls -d /opt/musegadget
command -v git curl gcc pkg-config cargo rustc tmux; rustc --version
free -h; df -h ~
```

- 必要: 64ビットの Linux（aarch64 か x86_64）、glibc 2.28 以上の見込み、マイク
- 組み立てに必要: Rust 1.92 以上、gcc、pkg-config、ALSA の開発用ファイル
- マイクは、次のどちらかがあればよい。どちらもなければ、そこで止めて私に伝える
  - `arecord -l` に出る、直接つながったマイク
  - スマホをマイクにしているときなど、PipeWire か PulseAudio を通すマイク。`arecord -L` に `pipewire` か `pulse` があり、そのマイクが「既定の入力」になっていること（PipeWire なら `wpctl status` の Sources で `*` が付いたもの）。違っていたら、勝手に変えず、私に聞く
- `musegadget` が `active` でないか、`/opt/musegadget` がなければ、手順5はできない。手順4で終わりになると私に伝え、それでも入れるかを聞く
- ほかの音声認識がマイクを使っていたら、勝手に止めず、私に聞く
- 作者が実機のマイクで確かめたのは Raspberry Pi 5（Debian 13 系）だけ。それ以外なら「試用になる」と伝える

## 手順2: 入れる

Rust がないか古いときは、https://rustup.rs/ の公式の手順を私に示し、了承を得てから入れてください。

```sh
git clone https://github.com/motoki-kentaro/Umayado.git ~/Umayado
cd ~/Umayado && ./install.sh
```

install.sh は、計算の部品（ONNX Runtime）と音のモデルを取る前に質問します。端末がないと「いいえ」になるので、下の「質問に答える方法」で実行してください。

## 手順3: 名前と声を登録する

私がマイクのそばにいることを確かめてから始めます。

```sh
~/.local/bin/umayado setup
```

マイク、名前、声の登録（5回）、部屋の音（約30分）、試し、常駐の順に進みます。途中で止めても、同じコマンドで続きから始まります。

- 名前は、あなたの呼び名の前に「おーい」を付けた形を勧める。短い名前だけだと、似た言葉に反応しやすい
- PipeWire か PulseAudio を通すマイクなら、マイク選びで「PipeWire Sound Server」などの、音の仕組みの名前が付いた入口を選ぶ
- 声の登録中はテレビを消してもらう。1本ずつ「どんな言い方で言うか」を伝える
- 録音の開始と停止の操作音や、歩く音が入ってしまうときは、録音の前に `t` を入れると、10秒後に始まり8秒で自動で止まる
- 部屋の音を聞く間は、普段どおり過ごしてもらう（テレビはつけてよい）。その間は名前を呼ばないように伝える。そのあとの計算は、低消費電力の機械では10分以上かかることがある。「計算中」の表示が進んでいれば、止めずに待つ
- うまく反応しないとき: `~/.local/bin/umayado setup --redo enroll` で声を録り直す

### 質問に答える方法

A. 私が SSH などで端末を開けるなら、私に1行ずつ渡して、私が実行する（おすすめ）

B. 私が端末を使えないなら、あなたが tmux の中で動かし、画面を読んで私に伝える

```sh
tmux new-session -d -s umayado '~/.local/bin/umayado setup'
tmux capture-pane -p -t umayado
tmux send-keys -t umayado Enter
```

B では、録音の前に「準備はいい？」と私に聞き、録音を始めたら「いま言って」、私が「言った」と答えたら Enter を送ってください。

## 手順4: 動いたか確かめる

```sh
systemctl --user status umayado --no-pager
journalctl --user -u umayado -n 30 --no-pager
```

私に「名前＋一言」を3回言ってもらい、反応した回数を伝えてください。ここまでは、声は外へ出ません。

**Muse Gadget がない場合は、ここで終わりです。** 手順5へ進まず、「終わったら」の報告をしてください。Muse Gadget の導入やペアリング、声を送る別の方法を、自分の判断で始めないでください。反応したときに手元で別のことをさせたいと私が言ったら、README.md のフックの説明を案内してください。

## 手順5（希望するときだけ）: あなたに声を届ける

次を私に説明し、はっきり「送っていい」と言われたときだけ進めてください。

- 名前を呼んだと判断すると、最長15秒ほどの声があなたに届く。送ったものは取り消せない
- 聞き間違えると、テレビの音や会話が届くことがある。同居の人や来客にも伝えておく必要がある
- 上限は1時間に10回

前提は、この機械で Muse Gadget SDK の musegadget が動き、ペアリング済みであることです。ペアリングが済んでいるかは私に聞いてください。どちらかが欠けていれば、手順5は何も実行せず、手順4までで終わりにしてください。

前提がそろっていれば、専用のサイドチャットを1つ用意し、その ID を使ってください。

```sh
cd ~/Umayado
tools/muse/setup.sh                 # 注意を読み、私が「送る」と答え、ID を入れる
sudo tools/muse/switch.sh on        # musegadget を1回再起動する（あなたとの接続が一度切れる）
systemctl --user restart umayado
tools/muse/auto_send.sh on 30       # まず30分だけ試す
```

- `switch.sh on` のあと、接続が戻ったら `tools/muse/switch.sh status` で確かめる
- あなたが遠隔で `systemctl --user` や `auto_send.sh` を動かして失敗したら、先に `export XDG_RUNTIME_DIR=/run/user/$(id -u)` を実行する
- 30分で問題がなければ、私に聞いてから `tools/muse/auto_send.sh on forever` にする。機械を再起動すると無効に戻る

サイドチャットに声が届いたら、次のように扱ってください。

- 家電などへの命令なら実行し、結果を短い文字で返す
- テレビや雑談に聞こえたら、何もしない
- 聞き取りに自信がないとき、鍵、支払い、削除など取り返しのつかないことは、実行せずに聞き返す（声の本人確認はしていないため）

## 止める、戻す

```sh
~/Umayado/tools/muse/auto_send.sh off               # 送信だけ止める
sudo ~/Umayado/tools/muse/switch.sh off             # musegadget を元に戻す
systemctl --user disable --now umayado              # 聞き取りを止める
```

登録した声と記録は `~/.local/share/umayado` にあります。消すときは、中身を私に伝え、了承を得てからにしてください。

## 終わったら

次の形で報告してください。名前、住所、IPアドレス、サイドチャットの ID は書かないでください。

```
機種とOS:
マイク:
呼びかけの形（例: おーい＋4拍）:
反応: 3回中__回
誤って反応した回数と、観察した時間:
どこまで進んだか（手順4まで／手順5まで）:
困ったこと:
```

この報告を作者に送るかどうかは、私が決めます。勝手に投稿しないでください。送り先は https://github.com/motoki-kentaro/Umayado/issues/new/choose です。誰でも読める場所で、GitHub のアカウント名も出ると私に伝えてください。録音は付けないでください。
