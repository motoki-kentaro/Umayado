# Muse への音声の受け口

厩戸が切り出した声を、musegadget を通して Muse の専用サイドチャットへ送るための、任意の追加部品です。
初めての設定は `tools/muse/setup.sh` が案内します。

**有効にすると、聞き間違えたときの部屋の音や会話も、Muse へ送られます。**

文字を送る形（試作）も選べます。文字は musegadget にもとからある受け口に渡すので、`switch.sh` も管理者の権限も要りません。

## switch.sh が変えるもの
- 足す: `/opt/umayado/run.py`、`/opt/umayado/umayado_service.py`、`/etc/systemd/system/musegadget.service.d/umayado.conf`（起動コマンドの差し替え）
- 変えない: `/opt/musegadget`（SDK）、`/etc/systemd/system/musegadget.service`、ペアリング情報

SDK の側が変わって差し替えられなくなったら、受け口なしの、もとの musegadget として起動します。

## 手順
1. `sudo tools/muse/switch.sh on` … musegadget を1回再起動します。60秒以内に確かめられなければ、自動で戻します
2. `tools/muse/switch.sh status` … 状態を見ます（sudo 不要）
3. `tools/muse/send_one.py 録音.wav --session-id ID --text "[umayado] 時刻 登録近似度=…"` … 見るだけです。`--send` を付けたときだけ送ります
4. 戻す: `sudo tools/muse/switch.sh off`

## 耳からの自動送信（初めは無効）
- `tools/muse/auto_send.sh on 30` … 30分だけ有効（最長60分）。`on forever` なら止めるまで
- `tools/muse/auto_send.sh off` / `status`
- 有効の印は `$XDG_RUNTIME_DIR/umayado-send`。再起動で消えます。ない、期限切れ、読めないときは送りません
- 名前だけの反応と、0.4秒より短い声は送りません。1時間10回、間隔3秒以上。送り直しません。記録は保存先の `hooks.jsonl`
