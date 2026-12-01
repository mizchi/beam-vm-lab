# Supervisor とホットコード更新

## 子が異常終了したとき、何が引き継がれるか

### 要点

Supervisor は OTP の Erlang プロセスである。子の起動方法と再起動方針を保持し、リンクで子の終了を知る。再起動後も子仕様の ID は同じだが、プロセスの PID は新しくなり、初期状態は再び `init/1` が作る。[Supervisor の設計](https://www.erlang.org/doc/system/sup_princ.html)・[OTP 28.5 の子 PID 更新](https://github.com/erlang/otp/blob/OTP-28.5/lib/stdlib/src/supervisor.erl#L1459-L1472)

### 資料と実測

- Supervisor は `trap_exit` を有効にし、起動関数がリンクした子からの `{'EXIT', Pid, Reason}` を処理する。観測者が受け取る monitor の `DOWN` と、Supervisor 内で再起動の契機になるリンクの `EXIT` は別の通知である。[初期化](https://github.com/erlang/otp/blob/OTP-28.5/lib/stdlib/src/supervisor.erl#L911)・[終了通知の処理](https://github.com/erlang/otp/blob/OTP-28.5/lib/stdlib/src/supervisor.erl#L1227-L1233)・[観測コード](../../experiments/lifecycle/run.escript)
- `restart` は再起動の要否を決める。`permanent` は通常終了も含めて再起動し、`transient` は理由が `normal`、`shutdown`、`{shutdown, _}` のときに再起動を見送り、`temporary` は一度で終わる。`strategy` は再起動の範囲を選ぶ。`one_for_one` は該当する子、`rest_for_one` はその子と起動順で後続する子、`one_for_all` は子の組全体を対象にする。複数の子を停止するときは起動順の逆にたどる。[理由の判定](https://github.com/erlang/otp/blob/OTP-28.5/lib/stdlib/src/supervisor.erl#L1350-L1379)・[戦略ごとの処理](https://github.com/erlang/otp/blob/OTP-28.5/lib/stdlib/src/supervisor.erl#L1459-L1490)・[Supervisor Behaviour](https://www.erlang.org/doc/system/sup_princ.html)
- 設定した秒数 `period` 内に `intensity` を超えて再起動しようとすると、Supervisor は残った子を終了させて自分も `shutdown` する。上位 Supervisor の子であれば、その子仕様に従って次の復旧判断が行われる。[再起動上限の判定](https://github.com/erlang/otp/blob/OTP-28.5/lib/stdlib/src/supervisor.erl#L1404-L1423)・[再起動の履歴](https://github.com/erlang/otp/blob/OTP-28.5/lib/stdlib/src/supervisor.erl#L2187-L2215)
- **実測** — リポジトリ直下で `escript experiments/lifecycle/run.escript` を実行した。macOS arm64、OTP 28.5、ERTS 16.4 JIT、単一ノード。子を `exit(Pid, kill)` で落とすと monitor の終了理由は `killed`、PID は `<0.90.0>` から `<0.91.0>` に変わり、状態は 41 から 0 へ戻った。子 ID は `counter` のままだった。設定 `intensity=1, period=3600` の下で、同じ時間窓の二度目の終了に対しては Supervisor 自身の `DOWN` の理由が `shutdown` となった。PID 番号は実行ごとに変わり得る。[実験](../../experiments/lifecycle/run.escript)・[子プロセス](../../experiments/lifecycle/lab_counter.erl)

### 設計への推論

再実装では、子の生成を依頼するときに監視関係も登録する。子の業務名や再起動仕様を、新しい生存期間ごとに割り当てる PID から独立させる。障害前のメッセージや状態の復元が要件なら、何を再送・再生できるかをアプリケーションの契約に加える。

### 未検証

この実験は VM 内での終了を発生させる。ノード停止後の復旧、外部ストレージの状態、障害時の要求の重複は扱っていない。

## 実行中のコードをいつ切り替え、古い世代をいつ解放できるか

### 要点

各モジュールに current と old が共存できる。ローカル呼び出しはその世代を使い続け、外部呼び出し `Module:Function(...)` は current の export に解決される。関数の途中でロードが起きても実行中のフレームは元のコードを続行する。[Code Replacement](https://www.erlang.org/doc/system/code_loading.html#code-replacement)

### 資料と実測

- OTP 28.5 の `code:load_binary/3` はバイナリを準備し、code server にロードを依頼する。ERTS は staging 用の code index に準備してから公開する。current と old がすでに埋まっていれば、下位の `finish_loading` は `not_purged` を返せる。[code の入口](https://github.com/erlang/otp/blob/OTP-28.5/lib/kernel/src/code.erl#L652-L672)・[code server と ERTS の境界](https://github.com/erlang/otp/blob/OTP-28.5/lib/kernel/src/code_server.erl#L1338-L1360)・[ERTS の世代チェック](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/beam_bif_load.c#L412-L456)・[staging の完了](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/beam_bif_load.c#L505-L547)
- `code:soft_purge/1` は旧コードの実行位置・戻り先などへの直接参照が残れば解放を見送る。強制 purge は該当プロセスを終了させ得る。特に `load_binary/3` の経路は、すでにロード済みなら次を入れる前に旧世代を強制 purge するため、旧世代を残したままの三世代目のロードにはこの挙動が関わる。[soft と強制 purge の仕様](https://github.com/erlang/otp/blob/OTP-28.5/lib/kernel/src/code.erl#L694-L733)・[code server の事前 purge](https://github.com/erlang/otp/blob/OTP-28.5/lib/kernel/src/code_server.erl#L322-L329)・[ERTS のプロセス走査](https://github.com/erlang/otp/blob/OTP-28.5/erts/preloaded/src/erts_code_purger.erl#L120-L152)
- **実測** — 同じ実験の `probe/0` は v1 で起動する。v2 のロード後もローカル末尾呼び出しを繰り返す間は v1 と応答し、`soft_purge(lab_counter)` は `false`。切替メッセージを受けて `?MODULE:probe()` を末尾呼び出しすると、同じ PID が v2 と応答し、`soft_purge` が `true` になった。[プローブの二つの呼び出し](../../experiments/lifecycle/lab_counter.erl)・[応答確認と解放](../../experiments/lifecycle/run.escript)

### 設計への推論

新しいランタイムでは、処理中のコード世代をハンドラの終了まで保持し、次のメッセージを取り出す位置を更新点にできる。ここに間接呼び出しを一つ置くと、各関数呼び出しに世代チェックを加える必要が減る。中断して再開する計算を許すなら、その継続が指す旧世代も保持対象になる。

### 未検証

プローブでは一つの旧フレームを扱った。長い呼び出し列、旧コード上の多数のプロセス、コード解放時の時間と一時メモリは別の測定が必要である。

## 処理中の状態と到着済みの要求をどう移すか

### 要点

互換性のない状態変更では、OTP の release handler が対象プロセスを特定し、停止、コードのロード、状態変換、再開を調停できる。サーバーの `code_change/3` に状態変換を書く。`.appup` でアプリケーションごとの変更を記述し、それらから生成した `relup` を release handler が実行する。[Release Handling](https://www.erlang.org/doc/system/release_handling.html)・[release_handler_1 の評価器](https://github.com/erlang/otp/blob/OTP-28.5/lib/sasl/src/release_handler_1.erl#L378-L439)

### 資料と実測

- `sys:suspend/1` の停止は、OTP のシステムメッセージをプロセスが受理できる箇所で成立する。長時間返らないコールバックは停止要求への応答を遅らせる。停止状態で `sys:change_code/4` を受けると `gen_server:system_code_change/4` が新しいコールバックモジュールの `code_change(OldVsn, State, Extra)` を呼ぶ。`{ok, NewState}` のときだけ内部状態を更新し、失敗なら旧状態のままエラーを返す。[sys の system messages](https://www.erlang.org/doc/apps/stdlib/sys.html#change_code/5)・[停止状態のコマンド処理](https://github.com/erlang/otp/blob/OTP-28.5/lib/stdlib/src/sys.erl#L950-L955)・[失敗時の処理](https://github.com/erlang/otp/blob/OTP-28.5/lib/stdlib/src/sys.erl#L1075-L1079)・[gen_server のコールバック呼び出し](https://github.com/erlang/otp/blob/OTP-28.5/lib/stdlib/src/gen_server.erl#L2667-L2672)
- **実測** — 状態が整数 7 の子を停止し、非同期に `{add, 2}` を送信して v2 をロードした。未対応バージョンでの `change_code` はエラー、状態は 7 のまま。v1 のバージョンを渡すと状態は `#{count => 7}` に移行した。`resume` 後、保留した要求は `{v2,9}` と応答した。更新前後で `supervisor:which_children/1` が返した PID は共に `<0.91.0>` だった。[メモリ上で二世代をコンパイルする実験](../../experiments/lifecycle/run.escript)・[v2 の状態移行](../../experiments/lifecycle/lab_counter.erl)

### 設計への推論

ホストに PID と mailbox を残して、停止確認後に副作用のない移行を試し、新しいコードと移行済み状態の組を公開する。失敗時に旧組で再開するには、旧状態を消費する前に移行結果を検証し、旧世代を呼べる経路を保持する。移行中に到着する旧形式の要求には、受理可能なメッセージ版または変換規則を別に定義する。ハンドラ実行中の外部 I/O と、移行失敗時の外部副作用はコード切替だけでは取り消せない。

### 未検証

実験が動かすのは単一ノードの `sys` と code server である。実リリースの `.appup` / `relup` 配布、複数モジュールの依存順、複数ノードの新旧混在、移行後の状態からのダウングレードは検証していない。[Release Handling Aspects](https://www.erlang.org/doc/system/release_handling.html#release-handling-aspects)
