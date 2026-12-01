# OTP と一緒に設計するアクター言語

カウンタに加算を依頼した直後、返答を待っている窓口のコードを更新したい。窓口の PID が同じでも、「誰に返すか」と「どの要求を待っているか」の片方を失えば、元のクライアントには結果が届かない。この二つを状態として表せることを、言語と標準ライブラリの最初の設計条件にする。

## OTP で観測した契約

`just otp-contract` は Erlang/OTP 28.5 上で、ひとつの `one_for_one` Supervisor の子として、窓口の `gen_statem` とカウンタの `gen_server` を起動する。両者は兄弟で、カウンタの再起動を決めるのは Supervisor。窓口は加算を依頼し、その結果をクライアントへ返す。[窓口の実装](../experiments/otp-contract/lab_broker.erl)・[再現手順とアサーション](../experiments/otp-contract/run.escript)

1. カウンタを停止状態にし、クライアントから窓口に `+7` を頼む。窓口はカウンタの名前を PID に解決して `send_request` を発行する。クライアントが待ち時間 0 で `wait_response` すると `timeout` になる。同じ要求を後で待ち直せる。窓口はこの間も別の呼び出しに `busy` と返す。未完了の加算を一つに限るのはこの窓口の方針である。
2. 窓口を `sys:suspend` し、新版をロードする。未対応の旧版を指定した `sys:change_code` はエラーになり、窓口は旧状態を保持した。正しい旧版を指定すると、待ち状態のタプルを map に変換できた。呼び出し元の `From` とカウンタへの要求 ID はそれぞれ移行前と同じ値だった。
3. 以下の二通りを独立に実行した。どちらも窓口は同じ PID のまま再開し、クライアントは更新前に得た要求 ID で結果を受け取った。

| カウンタに起きたこと | 元の `+7` の結果 | 続けて `+1` した結果 |
| --- | --- | --- |
| 同じ PID で再開 | 新版の窓口が `{ok, v2, 7}` を返す | 同じカウンタで `8` |
| 処理前に強制終了し、Supervisor が同名の子を再起動 | 新版の窓口が `{error, v2, 旧PID, killed}` を返す | 新しい PID のカウンタで `1` |

最後に Supervisor を停止すると、窓口と稼働中のカウンタの両方で終了理由 `shutdown` を観測した。カウンタ一体の障害では窓口が残り、監督木の停止では両者が終了する。

応答形式の `v2` と `busy` はこのアプリの仕様である。OTP が提供する部品は、後から返信できる `From`、応答または送信先の終了を識別する要求 ID、実行中の状態機械を停止・移行・再開する手順である。[gen_server の要求 API](https://www.erlang.org/doc/apps/stdlib/gen_server.html#send_request/2)・[gen_statem の code_change](https://www.erlang.org/doc/apps/stdlib/gen_statem.html#c:code_change/4)

## VM・言語・標準ライブラリの分担案

| 層 | この例に必要な契約 | 理由 |
| --- | --- | --- |
| VM | プロセス固有の PID、私有状態、命令予算、順序を保つ配送、要求を識別する一意な参照、終了理由つきの monitor、コード世代の保持 | 生成直後や監視登録直前に終了した相手でも待ち手を取り残さず、再起動後の同名プロセスと区別する |
| 言語とゲスト ABI | 型つきの `Pid<P>`、一度だけ使える返信権 `Reply<R>`、発行済み要求 `Pending<R>`、直和型の状態、状態移行関数 | 型検査で二重返信や応答型の食い違いを見つける。どの相手を待っているかを更新時に引き継げる |
| OTP 相当の標準ライブラリ | `Server` が call/cast と応答照合、`Statem` がイベントと状態遷移、`Supervisor` が子の生存期間と再起動方針、`Application` がルートの起動・終了を担当 | 同じ VM 命令で「一件だけ処理し、残りに busy を返す窓口」と「複数件を並行して待つ窓口」の両方を記述できる |

### 一件の要求を言語で表す

以下は提案する型と遷移の擬似コード。窓口の `state` はこのアクターだけが更新できる。ハンドラは一件のイベントを処理して次の状態を返し、その間にも VM は命令予算で他の PID に CPU を渡せる。

```text
protocol Broker  { Add(Int) -> Result<Int, WorkError> }
protocol Counter { Add(Int) -> Int }
type WorkError = Busy | Unavailable | WorkerExited(Pid<Counter>, ExitReason)

state Idle
    | Waiting { client: Reply<Result<Int, WorkError>>, child: Pending<Int> }

Idle on Add(n, client):
    match lookup(counter_name):              # Option<Pid<Counter>>
        Some(pid) -> Waiting(client, request(pid, Add(n)))
        None      -> do
            reply(client, Err(Unavailable))
            Idle

Waiting(client, child) on Completed(child, outcome):
    reply(client, outcome.map_error(WorkerExited))
    Idle

Waiting(client, child) on Add(_, other):
    reply(other, Err(Busy))
    Waiting(client, child)
```

`Reply<R>` は受けた要求への返信権で、状態に移せる。返信操作はその値を消費する。型が保証するのは高々一回の使用であり、返信前のクラッシュはあり得る。`Pending<R>` は自分が発行した一件を指す。この例の `Completed(child, …)` は保存した要求 ID と一致したときだけ発火する。送信先 PID が同じでも別の要求の応答は混ぜない。名前を引き直すのは次の要求を発行するときで、古い要求を新しい子に再送するには、アプリ側で再試行と重複排除の方針を決める必要がある。

ABI では要求 ID と返信権を VM 管理の不透明なハンドルにし、所有者・有効性を使用時に照合する。これなら Rust や Wasm のアダプタにも同じ規則を適用できる。ソース言語がコピー可能な整数でハンドルを表しても、二度目の返信は VM で拒否する。最初のフロントエンドでは、イベントをまたいで保持する値を `Waiting` のフィールドとして表す。任意の `await` の途中でコードを更新する方式では、コンパイラが生成した継続のレイアウトまで移行対象になる。

この契約を試す順序は、まず既存の小さなフロントエンドで窓口を一つ書き、同じプロトコルのカウンタを外部言語で実装する形がよい。専用言語では状態ごとの受信パターンと返信権の使い切り方を検査できる。外部言語にはイベント一件を処理する関数と状態移行関数の ABI を渡す。長い関数から CPU を取り戻すには、バックエンドに中断・再開の仕組みが必要になる。現行の Rust/C の Wasm 実験が確認した範囲は、有限時間で戻るハンドラの交換である。[既存フロントエンド](examples/python/compile.py)・[Rust/C の Wasm 実験](../experiments/portable/README.md)

### 監視・監督・更新の境界

- **要求の終了。** ライブラリは送信前に対象 PID の monitor を登録する。既に終了した PID の監視にも VM が終了通知を返す。保留表に要求 ID と監視参照を対応づけ、返信と終了通知のうち有効な最初の一件で完了させる。同じ送信元からの返信とそれに続く終了が逆転しない配送順が必要になる。完了後は監視を解除し、遅れた通知を捨てる。待ち時間の満了、待ち手による放棄、サーバーに送るキャンセル要求は別の操作とする。既に行った加算や送信は取り消せない。[OTP のシグナル順序](https://www.erlang.org/doc/system/ref_man_processes.html#signals)・[gen_server の wait_response](https://www.erlang.org/doc/apps/stdlib/gen_server.html#wait_response/2)
- **監督木。** monitor は観測者が相手の終了を知る一方向の関係。OTP の Supervisor は子と link し、終了シグナルを受けて方針を適用する。自作側も監督下での生成と親子関係の設定を一体にし、親の終了が子に伝わる経路を用意する。`ChildSpec` には論理 ID、起動処理、再起動条件（常時・異常終了時・なし）、終了の猶予を持たせる。初版は `one_for_one` を対象に、起動成功を初期化完了で通知し、一定時間内の再起動回数が上限を超えたら Supervisor 自身が終了する。アプリの終了時はルートから子を起動順の逆に止める。[OTP の監督原則](https://www.erlang.org/doc/system/sup_princ.html)
- **更新。** CPU を譲る命令境界と、状態の意味が確定するハンドラの終了境界を分ける。運用側は更新対象を後者で止め、通常のメールと完了通知を保持する。新版の純粋な移行関数が成功したときだけ、状態とコード参照を一緒に差し替える。拒否時はその PID の旧状態・旧コード参照で再開できるようにする。上の実験で失敗時に確認したのは、OTP が停止中の旧状態を保持したこと。ロード済みモジュール全体を戻す操作は別途必要になる。更新点に到達しないハンドラには期限を設け、期限超過を運用側に返す。[OTP のリリース更新](https://www.erlang.org/doc/system/release_handling.html)
- **互換性。** 状態スキーマ、キューに残るメッセージ、既に約束した応答の型はそれぞれ寿命が違う。新版は古い要求に旧クライアントが読める形式で返す必要がある。移行関数は保持中のハンドルを同じ VM 内で引き継ぐ。これをストレージに保存して VM の再起動後に復元する場合は、別の識別子と配送契約が必要になる。

## 自作 VM で次に実証すること

現在の VM は命令予算、単一タグ FIFO、親だけが監視する `spawn_watch`、整数状態のコード更新を実装している。`recv` と `spawn_watch` は同じ相手レジスタ `peer` を上書きするため、最初の送信元と、後から待つ要求を同時に保持できない。[VM 実装](src/lib.rs)・[命令一覧](README.md)

最初の実装単位は、上の二つの実行結果を自作 VM の外側から同じように検証できるところまでとする。そのために明示的な宛先、ハンドルを格納できる状態、兄弟間の monitor、返信・終了・次の要求を一つの受信ループで扱う順序規則を追加する。OTP 側は `just otp-contract` を比較基準にできる。自作 VM 側ではさらに、同じ PID に対する二件の応答の照合、放棄後の遅延返信、親の終了・初期化失敗、再起動回数の上限をテストする。

要求のないアクターには保留表を割り当てず、要求を発行したときだけ監視と照合の費用を払う設計とする。性能を判断する測定は、待機一体あたりの追加メモリ、同時保留件数を増やしたときの応答 p99、障害通知の滞留件数、更新停止時間。現行の整数メッセージでの計測を基準値にし、監視や型つきハンドルを追加した差分を同じワークロードで測る。[現行 VM の測定条件](PERFORMANCE.md)
