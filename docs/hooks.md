# フック

厩戸の仕事は「呼ばれたことを聞き分けて、続きの一言を切り出す」までです。その先は、フックに任せます。
できごとが起きるたびに、設定に書いた**プログラムを起動する**か、**HTTP で JSON を送り**ます。

**書かなければ、何も起動せず、音も文字もどこへも出ません。**

```toml
[[hook]]
name = "my_hook"
on = ["utterance"]
run = ["/home/you/bin/my-hook"]
```

## できごと

| 名前 | いつ |
|---|---|
| `ready` | 聞き始めた |
| `stopping` | 終わる |
| `mic_lost` / `mic_back` | マイクが外れた／戻った |
| `paused` / `resumed` | 一時停止した／一時停止を終えた（[下](#一時停止)） |
| `audio_lost` | 音を取りこぼした |
| `heartbeat` | 1分ごと。取りこぼしの数など |
| `wake` | 名前を聞いた直後 |
| `near` | 惜しかった（名前に似ていたが、反応しない） |
| `speech_start` | 名前のあと、続きを話し始めた（マイクのときだけ） |
| `name_only` | 名前だけで、続きがなかった |
| `utterance` | 続きの一言を切り出した |
| `transcript` | 書き起こしのフックか、本体の書き起こし（[dictation.md](dictation.md)、試作）が文字を出した |
| `started` | フックが動き出した |
| `delivered` | フックがうまく終わった |
| `failed` | フックが失敗した（打ち切りを含む） |
| `limited` | 上限や間隔のため、フックを動かさなかった |

1回の呼びかけの流れ: `wake` →（`speech_start`）→ `utterance` か `name_only`

- 終わりの4つは、ほかのフックの結果です。`from = ["muse"]` と書くと、そのフックの分だけになります
- 結果で動いたフックの結果は、知らせません。失敗が失敗を呼び続けないようにするためです
- `wake` の直後に音を鳴らすと、一息で言った命令に重なります。返事の音は `utterance` 以降がおすすめです

## 渡す JSON

`run` では標準入力に1行、`post` では本文に入ります。

| 項目 | 中身 |
|---|---|
| `version` | 形の版。いまは 1。項目が増えるだけなら変わらない |
| `event` | できごとの名前 |
| `eventID` | できごとごとの ID（UUIDv7） |
| `callID` | 同じ呼びかけから出たできごとは、同じ ID（UUIDv7） |
| `ts` | 時刻（秒まで、時差つき） |
| `unix_ms` | 同じ時刻を、UNIX 時刻のミリ秒で。`wake` なら、名前と判定した直後 |
| `name` | 登録した呼び名 |
| `text` | `transcript` では書き起こした文字。ほかでは呼び名 |
| `distance` / `threshold` | 登録した声との距離と、しきい値。小さいほど近い |
| `conf` | 近さの目安。距離 0 で 1、しきい値で 0.5。**確率ではない** |
| `clip` | 録音のファイル名 |
| `path` | 録音の場所（`run` だけ） |
| `level_db` / `quiet` | `near` だけ。登録した声との大きさの差 [dB]／名前には近かったが、小さすぎるので反応しなかったか（[tuning.md](tuning.md)） |
| `length_s` / `speech_s` | 録音の長さ／名前のあとの声の長さ [秒] |
| `truncated` | 最長（15秒）で打ち切ったか |
| `hook` / `cause` | 結果のできごとで、動いたフックの名前と、そのもとのできごと |
| `seconds` / `error` / `reason` | かかった時間／失敗の理由／動かさなかった理由 |
| `data` | `emit` で流したとき、フックが出した JSON の全体 |

できごとによって、ない項目もあります。知らない項目は読み飛ばしてください。
録音は16kHzモノラル16bitのWAVです。`hear.keep_days`（初期値7日）を過ぎると消えます。

## 設定

| 項目 | 初期値 | 中身 |
|---|---|---|
| `name` | （必須） | フックの名前 |
| `on` | （必須） | 動かすできごと。いくつでも |
| `run` / `post` | どちらか一方 | プログラムと引数の配列／`http://` の宛先 |
| `from` | 全部 | 結果のできごとを、どのフックの分だけにするか |
| `enabled` | `true` | `false` なら使わない |
| `timeout_s` | 10 | 打ち切るまでの秒数 |
| `max_per_hour` | 0（なし） | 1時間の上限。失敗も数える。再起動しても続きから数える |
| `min_interval_s` | 0 | 続けて動かす最短の間隔 |
| `min_speech_s` | 0 | 続きの声がこれより短ければ動かさない |
| `queue` | 4 | 動いている間に来た分を、いくつまで待たせるか。溢れたら捨てる |
| `switch` | なし | 有効の印のファイル名（`$XDG_RUNTIME_DIR` の中）。印がある間しか動かない。中身は期限（UNIX時刻、1時間先まで）か `forever` |
| `emit` | なし | 標準出力の JSON を、次のできごととして流す |
| `mute_s` | 0 | 動かしたあと、名前に反応しない秒数。音を鳴らすフック用 |

決まりごと:
- シェルは通しません。`~` や `$HOME`、`|` は使えないので、必要ならスクリプトを1つ作って指定してください
- 終了コードが0なら成功です。HTTPは200番台が成功です
- 失敗しても、やり直しません
- フックが遅くても落ちても、耳は止まりません。同じフックは1つずつ動きます
- 標準出力は64KBまで。標準エラー出力は、厩戸の画面にそのまま出ます
- 記録は、保存先の `hooks.jsonl` に残ります

## 一時停止

通話中など、名前を聞き取ってほしくない間は、印のファイルを置きます。ほかのプログラムからも同じように止められます。

```sh
touch "$XDG_RUNTIME_DIR/umayado-pause"                        # 止める
rm -f "$XDG_RUNTIME_DIR/umayado-pause"                        # 戻す
date -d '+30 minutes' +%s > "$XDG_RUNTIME_DIR/umayado-pause"  # 30分だけ止める
```

- 止めている間は、**マイクを離します**。聞き取りも、録音の保存もしません。ほかのプログラムがマイクを使えます
- 言いかけの一言は捨てます。その呼びかけの `utterance` や `name_only` は来ないので、`wake` で点けた LED などは `paused` でも消してください
- 止める前に切り出した分の書き起こしとフックは、最後まで動きます
- 戻したときにマイクを開けなければ、`mic_lost` を知らせ、開けるまで 3 秒ごとに試します
- 中身が UNIX 時刻（秒）なら、その時刻まで止めます。空やほかの中身なら、消すまで止めます。期限が過ぎた印を `touch` し直したときも、消すまで止めます
- 印は、機械を再起動すると消えます。`$XDG_RUNTIME_DIR` は、ふつう `/run/user/ユーザー番号` です
- ファイル名は、設定の `[hear]` の `pause_switch` で変えられます。空にすると、この仕組みを使いません
- 止まるのは `umayado hear`（常駐）だけです。`listen` などほかのコマンドは止まりません

## 例1: 呼ばれたらLEDを点ける

```toml
[[hook]]
name = "led_on"
on = ["wake"]
run = ["/usr/bin/pinctrl", "set", "17", "op", "dh"]

[[hook]]
name = "led_off"
on = ["utterance", "name_only", "paused"]
run = ["/usr/bin/pinctrl", "set", "17", "op", "dl"]
```

GPIO17につないだLEDの例です。番号は、自分のつなぎ方に合わせてください。

## 例2: Home Assistant に知らせる

Home Assistant でWebhookのオートメーションを作り、そのIDを書きます。

```toml
[[hook]]
name = "home_assistant"
on = ["wake", "utterance"]
post = "http://homeassistant.local:8123/api/webhook/自分で決めたID"
```

オートメーションの中では `trigger.json.event` などで読めます。`https` には対応していないので、必要なら `run` で `curl` を使ってください。

## 例3: 書き起こして、文字を次へ渡す

```toml
[[hook]]
name = "stt"
on = ["utterance"]
run = ["/home/you/bin/my-stt"]
emit = "transcript"
timeout_s = 30.0

[[hook]]
name = "on_text"
on = ["transcript"]
run = ["/home/you/bin/do-something"]
```

`my-stt` は、標準入力の JSON から `path` を読み、書き起こした結果を JSON で1つ出します。

```python
#!/usr/bin/env python3
import json, sys
event = json.load(sys.stdin)
text = transcribe(event["path"])       # 好きな書き起こしに置き換える
print(json.dumps({"text": text}, ensure_ascii=False))
```

- `text` が空か、何も出さなければ、`transcript` は流れません（聞き取れなかったときは、何もしない）
- つなげられるのは4段までです
- 本体の書き起こし（[dictation.md](dictation.md)、試作）を使うなら、`stt` のフックは要りません。`transcript` を受け取るフックだけを書きます

## 同梱のフック: Muse

`hooks/muse.py` は、名前のあとの一言を、Muse の専用サイドチャットへ送ります。声か文字の、どちらか片方です。
`tools/muse/setup.sh` が、選び方から案内します。声を送るには、先に送信口を足します（`tools/muse/README.md`）。

```toml
[[hook]]
name = "muse"
on = ["utterance"]
run = ["python3", "-I", "hooks/muse.py", "--session-id", "専用サイドチャットのID"]
switch = "umayado-send"   # tools/muse/auto_send.sh on の間だけ送る
max_per_hour = 10
min_interval_s = 3.0
min_speech_s = 0.4
queue = 0
timeout_s = 90.0
```

**有効にすると、間違って反応した音も家の外へ出ます。** 最長15秒です。上限と `switch` は外さないことをおすすめします。

文字で送る形（試作。[dictation.md](dictation.md) が先に要ります）は、次のようになります。`setup.sh` が書きます。

```toml
[[hook]]
name = "name_check"
on = ["transcript"]
run = ["…/hooks/venv/bin/python", "-I", "hooks/name_check.py"]
emit = "called"

[[hook]]
name = "muse"
on = ["called"]
run = ["…/hooks/venv/bin/python", "-I", "hooks/muse.py", "--text", "--kana", "--session-id", "専用サイドチャットのID"]
# switch から下は、声と同じ
```

- 声は送りません。`--kana` を外すと、漢字まじりのまま送ります
- 届く文の例: `[umayado] 2026-12-24T20:00:00+09:00 登録近似度=0.63 書き起こし確信度=0.82 声の聞き取り（誤字あり）: おーいみゅーずおんりょうあげて`
- 登録近似度は `conf`、書き起こし確信度は `transcript` の `data.confidence` です。声で送るときは、登録近似度だけが付きます。どちらも、正しい確率ではありません
- 確信度を出さない書き起こしフックを使うと、書き起こし確信度は付きません
- 声と文字のフックを両方書いても、1回の呼びかけで送るのは、先に動いた片方だけです

### 呼び名を、文字でもう一度確かめる

`hooks/name_check.py` は、書き起こした文字の頭が、登録した呼び名に似ているときだけ、次へ流します。
音で名前と判断しても、実はテレビの声だった、というときに止めるためです。文字で送る形では、いつも入ります。
声で送る形でも、書き起こしを入れていれば選べます（`name_check` のあと、`on = ["called"]` で、`--text` を付けずに `muse.py` を動かします）。

- かなの違いが、呼び名のかなの半分までなら通します（`--max 0.5`）。小さくすると厳しくなります
- 名前に漢字や英字があるときは、呼びかけ全体の読みが要ります（`"--name", "おーいみゅーず"`）。`setup.sh` が尋ねます
- 止めたときは、`hooks.jsonl` の `name_check` の行の `output` が空になります
- 開発者 1 人の声で、文字になった本物の呼びかけを余計に止めたのは、4 拍の名前で 46 本中 0 本、「おーいMuse」で 27 本中 2 本。基準もこの録音を見て決めたので、別の日、ほかの人、ほかの名前では未確認です

## 注意

- フックのプログラムは、厩戸と同じ権限で動きます。信用できるものだけを書いてください
- `text` には、よその人やテレビの言葉も入ります。そのままコマンドとして実行しないでください
