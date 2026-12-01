# 接続を保ったままゲストをリリースする

`Deployment` に窓口のイメージと配布方針を書き、`apply` する。起動中のゲートウェイがその宣言を読み、各接続の窓口を段階的に移行する。カウンタ、ソケット、移行できた窓口の PID はそのまま使える。ローカルで一連の操作を実行するには、リポジトリ直下で `just deployment-test` を実行する。

## v2 を一接続で試してから昇格する

Rust/Cargo、just、Python 3.9 以上を使う。最初に安定版を登録し、そのディレクトリを指定してゲートウェイを起動する。

```sh
state="$PWD/gateway/target/deployment"
python3 gateway/deployctl.py --dir "$state" apply gateway/deploy/v1.json
just gateway-managed "$state" 8080
```

別の端末で同じディレクトリを指定する。WebSocket CLI で `ws://127.0.0.1:8080` に二つ以上の接続を開いたままにすると、カナリアと安定版を比較できる。既存の試験用 WebSocket コマンドは [ゲートウェイの使い方](../README.md) を参照。

```sh
state="$PWD/gateway/target/deployment"
ctl() { python3 gateway/deployctl.py --dir "$state" "$@"; }

ctl apply gateway/deploy/v2.json
ctl status --wait 10
# phase=Canary、updatedReplicas=1。最も古い接続の add 0 は v2、残りは v1。
ctl promote
ctl status --wait 10
# phase=Complete。新規の接続も v2 を使う。
ctl apply gateway/deploy/v3.json
ctl status --wait 10
ctl undo
ctl status --wait 10
# v3 完了後の undo で直前の安定版 v2 に戻る。
```

[v2 の manifest](v2.json) はブローカーのモジュール 10、返信タグ 2、カナリア 1 体、一回の処理で最大 16 体の移行を指定する。イメージのパスは manifest の位置を基準に解決する。`apply` はバイト列を SHA-256 で識別し、`spec.sha256` がある場合は一致を検査してから `images/<digest>` に保存する。現在の望ましい状態と内容が一致すれば、再適用しても generation は増えない。新しい .avm はホストの再ビルドなしで配布できる。

## Kubernetes から借りた仕組み

| 概念 | このゲートウェイで管理するもの |
| --- | --- |
| Deployment の spec | ブローカーの望ましいイメージ、確認する返信タグ、バッチの上限、任意のカナリア数、進捗の期限 |
| ReplicaSet に相当するまとまり | 同じイメージを使う生存中の窓口。接続が開閉されるたびに所属と数が変わる。窓口の総数はクライアントが決める |
| Controller / status | 100 ms ごとに宣言と実際の版を照合する。`observedGeneration`、`stable`、`previous`、`target`、版別の窓口数 `revisions`、停止理由を記録する |
| Readiness | 隔離した VM で候補版の起動、旧安定版からの移行、正常応答、問い合わせ先の終了通知を予算内で検査する。失敗すると実接続への配布を開始しない |

Kubernetes の Deployment は Pod テンプレートの変更を ReplicaSet を介して反映する。この版では一台の Rust ホストが制御し、既存の窓口を安全な命令境界で同じ PID のまま移行する。`canary`、`batchSize` とこの manifest の API は本リポジトリで定義した。[Kubernetes Deployment](https://kubernetes.io/docs/concepts/workloads/controllers/deployment/)・[Kubernetes ReplicaSet](https://kubernetes.io/docs/concepts/workloads/controllers/replicaset/)

## 途中経過と失敗時の操作

- **通常配布**では一回につき最大 `batchSize` 体を調べる。アイドルの窓口は入口の受信タグが一致すればその場で移り、返答待ちの窓口は返信権・要求 ID を保持して新版の再開位置を使う。実行中のハンドラは次の移行点まで旧版で進む。配布中の新規接続には安定版を割り当て、移行対象に加える。
- **カナリア**は指定数の生存する窓口が新版に移るまで待つ。接続が足りない間は `WaitingForSessions`、指定数に達すると `Canary`。実際の通信を観察して `promote` を実行する。`pause` と `resume` は移行を停止・再開し、カナリアの上限を保持する。`status --wait 秒` は要求した generation の `Canary`、`Paused`、`Complete`、`Failed` のいずれかを待つ。`Failed` と待機期限の超過は非ゼロ終了となる。
- **配布の停止**は、プローブ不合格、状態移行の拒否、配布中の候補プロセスの終了、移行点に到達できず進展が止まった場合に起きる。進捗期限は `progressDeadlineSeconds`（既定 10 秒）。`Failed` は同じ generation に対する配布を止める。移行済みの正常な窓口はその版で応答を続ける。落ちた PID の返信や接続の継続は保証できない。
- **切り戻し**は明示的な `undo` で行う。配布途中・失敗時は最後の安定版、配布完了後は一つ前の安定版を新しい配布先にする。旧版が新版の状態を読めることが条件で、逆移行に失敗すれば再び `Failed` になる。以前に送った返信や加算などの副作用は残る。一時的な問題を解消した後に同じ候補でやり直すには `retry` を使う。
- **ホスト再起動**ではディスクに記録した安定版から新規接続を受け、最新の宣言との照合を再開する。同じ generation の記録済みの失敗は保持する。停止中に読む status は最後の観測値であり、ホストの生存確認には別途接続確認が要る。切れたソケットやアクターのメモリは復元できない。

## 所有範囲と確認方法

制御ディレクトリは運用者専用のローカル領域とする。`deployctl` が宣言を、ゲートウェイが観測状態を一時ファイルから rename で置換する。書き手はロックで直列化し、一つのディレクトリを所有できるゲートウェイは一つ。管理モードでは WebSocket の旧 `upgrade` を無効にし、リリース操作にはディレクトリへの書き込み権限を使う。履歴イメージはディスクに残る。

実接続ではカナリアと安定版の併存、途中の切り戻し、アイドル・返答待ちのままの v2 → v3、実トラフィックでのカナリア異常終了、進捗期限、ホスト再起動後の切り戻しを検査する。制御ループの単体試験では 6 体から開始し、バッチ上限 2 のときに途中で 1 体を切断して、更新済みの数が 2 → 4 → 5 と進むことを確認する。[実接続の試験](../examples/probe/deployment.rs)・[コントローラと単体試験](../src/deployment.rs)

複数ホスト間の調停、リモートレジストリからの取得、署名の検証、完了後の障害率による自動切り戻しは今後の対象。バッチ上限は一回に試みる窓口の数に対する制限で、ファイル読み込み、プローブ、対象列挙を含む制御ループの停止時間上限は未測定である。

複数ホストでのカナリアの割り当て、ゾーン喪失時の容量、Durable Objects の休眠をまたぐ状態の扱いは [GCP・AWS・Cloudflare の配置設計](CLOUD.md) にまとめた。
