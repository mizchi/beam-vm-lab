# BEAM の軽さと堅牢性をどこまで再実装するか

三つの性質を今日のサービスで使うなら、第一候補は Erlang/OTP である。CPU を譲らない Erlang コードにも実行予算を課せて、監督ツリーと状態を保ったコード更新を同じ環境で使える。再実装を試すなら、**信頼済みの短い処理を Rust で直接実行し、後から届くコードを隔離して動かす箇所を Wasmtime に載せる**構成から始めたい。PID、メールボックス、終了通知をホストが所有すれば、どちらの実装でも「クラッシュした子を作り直す」と「生きている子を更新する」に同じテストを適用できる。以下の実測は単一ノードで行った。Rust と Wasm を組み合わせたランタイムは設計案である。

## BEAM はプロセスごとにメモリと CPU の使用を管理する

BEAM の各プロセスは、再開位置、スタック、ヒープ、メールボックスを持つ。待機中はスケジューラの実行対象から外れ、メッセージが届くと再び実行できる。OTP 28.5 の初期ヒープはスタックを含めて 233 ワードで、GC は各プロセスのヒープを回収する。CPU を使い続けるプロセスには、処理系が *reduction* と呼ぶ仕事量の予算を課す。予算を使い切ると、処理系は次の検査点で他の実行可能なプロセスに CPU を渡せる。通常のネイティブ関数（NIF）が長く戻らない場合は処理を分割するか、専用スケジューラへ移す。メモリ破壊を伴う NIF の障害は VM 全体に及び得る。[プロセスの実装](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/erl_process.h#L1044-L1150)・[JIT の予算検査](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/jit/arm/instr_common.cpp#L3079-L3112)・[初期ヒープとスタック](https://github.com/erlang/otp/blob/OTP-28.5/system/doc/efficiency_guide/eff_guide_processes.md#L44-L90)・[NIF](https://www.erlang.org/doc/apps/erts/erl_nif.html)

ヒープを独立させると、通常のリストやタプルを別プロセスへ送るたびにコピーが要る。同一ノードなら、大きな参照カウント付きバイナリやモジュールのリテラルは本体を共有できる。受信側がパターンに合うメッセージだけを取り出す `receive` は、先頭から一致までの件数にも時間を使う。Rust で単一所有の値を移譲し、固定の FIFO を使う設計なら、この二つの費用を減らせる。その代わり、受信条件に合わない要求をどこに留めるかはアプリケーションが決める。[OTP の送受信と selective receive](https://github.com/erlang/otp/blob/OTP-28.5/system/doc/efficiency_guide/eff_guide_processes.md#L117-L178)

**実測。** Apple M5 上で通常スケジューラを 1 本にした OTP 28.5 と、Tokio 1.54.1 の単一スレッド・release ビルドを順に動かした。要求は同時に 1 件、2,000 往復でウォームアップし、20,000 往復のバッチを 5 回測った。下表の時間はバッチ平均の中央値である。[計測条件と記録](../research_notes/BEAM%20の設計と実測/processes.md)・[BEAM のコード](../experiments/processes.escript)・[Rust のコード](../experiments/native/src/main.rs)

| 実行環境 | 小さい要求と ACK の往復 | 10,000 個の受信待ちを追加したときの OS プロセスの RSS 増分 |
| --- | ---: | ---: |
| BEAM（`just processes`） | 1.585 µs | 24,912 KiB |
| Rust/Tokio（`just native`） | 0.148 µs | 9,936 KiB |

BEAM は要求ごとに返信先 PID と atom を運ぶ。Tokio は要求と応答に固定の容量 1 のチャネルを使う。RSS の差分にはハンドルやアロケータの影響も入る。BEAM 内で `process_info(Pid, memory)` を直接読むと、空のメールボックスで待つ 10,000 個のプロセスはすべて **2,616 B** だった。Rust 側に監督・強制的な実行予算・動的更新を加えた場合の費用は、これから測る値である。[実測の内訳](../research_notes/BEAM%20の設計と実測/processes.md)

## 再起動は新しい PID を作り、更新は同じ PID に次の処理を渡す

Supervisor は子の起動手順と再起動方針を持つ Erlang プロセスである。子と link を張り、異常終了を `EXIT` として受け、方針に従って子を起動し直す。`one_for_one` は該当する子だけを再起動し、一定時間の再起動回数が上限を超えると Supervisor 自身が終了して上位へ復旧を委ねる。片方向の monitor を張った観測者は、同じ障害を `DOWN` として知る。`just lifecycle` で状態 41 の子を落とすと、同じ子仕様から**新しい PID が生まれ、状態は初期値 0 に戻った**。[Supervisor の終了処理](https://github.com/erlang/otp/blob/OTP-28.5/lib/stdlib/src/supervisor.erl#L1227-L1233)・[再起動戦略](https://www.erlang.org/doc/system/sup_princ.html)・[再現実験](../experiments/lifecycle/run.escript)

コードのロードと状態の移行には別々の仕組みがある。BEAM はモジュールごとに current と old の二世代を保持する。旧版にいるプロセスはローカル呼び出しで旧版を使い続け、`Module:Function(...)` という外部呼び出しで current に入る。実験では旧コード内にプロセスが残る間、`soft_purge` は `false` を返し、そのプロセスが新版へ移ると `true` を返した。状態の型まで変える場合は、OTP がプロセスを停止し、アプリケーションの `code_change/3` を呼んで再開する。実験では整数 7 を `#{count => 7}` に変換し、**同じ PID** が停止中に届いた加算要求に `{v2,9}` と返した。リリース全体でこの順序を調停するために OTP は `.appup` と `relup` を用意している。[コード世代](https://www.erlang.org/doc/system/code_loading.html#code-replacement)・[リリース更新](https://www.erlang.org/doc/system/release_handling.html)・[状態移行の実験](../experiments/lifecycle/lab_counter.erl)

## 実行環境はコードの出所と必要な停止保証で選ぶ

Erlang/OTP なら既存の `gen_server`、Supervisor、リリース更新を使える。静的な型を望む場合は Gleam の Erlang ターゲットでも同じ VM に載る。Gleam のアクターライブラリには未対応の OTP システムメッセージがあるので、状態移行を必要とするアクターを Erlang の `gen_server` として実装する選択肢がある。[Gleam OTP](https://gleam-otp.hexdocs.pm/index.html)・[gen_server](https://www.erlang.org/doc/apps/stdlib/gen_server.html)

**設計案。** 信頼済みコードでは Rust の所有権で可変状態を一つのアクターに閉じ、短いハンドラに型付きメッセージを直接渡す。通常の配送にシリアライズを挟まず、大きな不変バッファだけ共有する。Tokio タスクは協調的に動くので、CPU を長く使う処理にはループ内の中断・再開点が要る。[Tokio の協調スケジューリング](https://docs.rs/tokio/1.54.1/tokio/task/coop/)

同梱済みのハンドラは関数の切替で試せる。起動後に届く信頼済みの新版なら、ネイティブ共有ライブラリとしてロードする手もある。Rust ABI はビルド間の安定性を保証しないため、境界には版番号付きの C ABI 関数テーブルを置き、状態はホストが所有してハンドルで渡す。旧版の関数ポインタ、実行中のフレーム、未完了のコールバックがすべて消えるまで旧ライブラリを保持する。この方式ではライブラリのメモリ破壊や abort がホストにも及ぶ。それらを隔離するなら、新版を別の OS プロセスで起動する。[Rust Reference の呼出規約](https://doc.rust-lang.org/reference/items/external-blocks.html#abi)・[C 互換のデータ配置](https://doc.rust-lang.org/reference/type-layout.html#the-c-representation)・[外部プロセスとの通信](https://www.erlang.org/doc/system/ports.html)

未知のコードを同じホストで動かす案では、Rust に Wasmtime を組み込み、ゲストに許す I/O を import に限定する。コンパイル済みコードは共有し、可変メモリは隔離単位ごとに持つ。`just fuel` では Wasmtime 51.0.0 の同じ有限ループが fuel 10,000 で 100 を返し、fuel 10 で trap した。これはゲスト計算を打ち切れるという実測である。処理を再開するには yield の設定が必要で、同期ブロックしたホスト関数には別の時間制限が要る。Wasm の速度・密度は未測定である。先例の Lunatic は 2026-12-02 確認時点で未アーカイブ、最新リリースは 2023-05-03、`main` の最終変更は 2025-03-29 のビルド修正だった。[Wasmtime の割り込み](https://docs.wasmtime.dev/examples-interrupting-wasm.html)・[Lunatic リリース](https://github.com/lunatic-solutions/lunatic/releases/tag/v0.13.2)・[main の変更](https://github.com/lunatic-solutions/lunatic/commit/28a2f387ebf6a64ce4b87e2638812e2c032d5049)・[公開状態](https://api.github.com/repos/lunatic-solutions/lunatic)

## メッセージ境界で更新し、負荷をかけて方式を決める

**最小の契約案。** ホストが `Pid = (slot, generation)`、件数・バイト数に上限のあるメールボックス、子の起動と同時に登録した監視を持つ。再起動で世代を進め、古い宛先への要求を失効させる。更新では世代を保ったまま、一件の処理が完了した所で次の取り出しを止める。旧状態を保持して副作用のない移行を試し、成功時だけコードと状態を一組で入れ替える。失敗時は旧組で同じキューの処理を再開する。コード・状態・メッセージの版を個別に持たせ、待機中の旧形式メッセージの変換も更新前に検査する。送信済みの応答や DB 書き込みの巻き戻しには、アプリケーション側の重複排除や補償が要る。[更新手順と失敗時の扱い](../research_notes/BEAM%20の設計と実測/alternatives.md)

次に一つだけ試すなら、**一つのワーカーで CPU を占有する子を動かし、別の子への定期的な要求の p99 と最大遅延を測る**。送信予定時刻を外部で刻み、未応答と期限超過も数えれば、停止していた時間を見落とさずに済む。BEAM の reduction、分割した Rust ハンドラ、Wasmtime の非同期 yield を、同じ入力・並列度で比べる。その負荷の最中にカウンタを更新し、同一 PID、状態と要求順の継承、失敗時の旧版再開を検査する。要求した応答期限を守れた構成について、スループット、待機時 RSS、更新停止時間と二世代共存時の最大 RSS を比べれば、欲しい保証を満たすために払う費用が分かる。
