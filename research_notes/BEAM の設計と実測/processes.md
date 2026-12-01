# BEAM の軽量プロセス

## どこに実行状態を置き、いつ CPU を明け渡すのか

### 要点

ERTS は多くの Erlang プロセスを少数のスケジューラに割り当てる。プロセスごとに小さなスタックとヒープ、再開位置、実行予算を持つ。アプリケーションが明示的に待機しない計算でも、処理系が実行予算を検査する箇所で他のプロセスに CPU が回る。[OTP 28.5 の Process 構造体](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/erl_process.h#L1044-L1150)・[AArch64 JIT の予算検査](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/jit/arm/instr_common.cpp#L3079-L3112)

### 実装と実測

- 通常のスケジューラはそれぞれ run queue を持つ。実行中のプロセスが待機するか予算を使い切ると、次に実行できる仕事を選ぶ。空のキューを持つ通常スケジューラは他のキューから仕事を取れる。開始時の通常予算を表す OTP 28.5 の定数 `CONTEXT_REDS` は 4,000。reduction は処理系が数える仕事量で、CPU 命令数や一定の経過時間とは対応しない。[スケジューラ](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/erl_process.c#L9584-L9644)・[仕事を取る分岐](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/erl_process.c#L9883-L9920)・[予算定数](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/erl_vm.h#L53)
- スタックと若い世代のヒープは同じメモリ領域の両端から伸びる。世代別コピー GC はプロセスごとに実行する。デフォルトの初期ヒープはスタック込みで 233 ワード。末尾再帰のループは待機するたびにスタックフレームを積み残さない。[ERTS の GC 解説](https://www.erlang.org/doc/apps/erts/garbagecollection.html)・[OTP 28.5 の初期ヒープと末尾再帰](https://github.com/erlang/otp/blob/OTP-28.5/system/doc/efficiency_guide/eff_guide_processes.md#L44-L90)・[GC の分岐](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/erl_gc.c#L795-L840)
- ネイティブ関数 NIF はスケジューラを占有できる。公式文書は通常 NIF におおむね 1 ms 以内で戻ることを求め、長い処理を分割するか、CPU と I/O を区別した dirty scheduler に載せるよう説明する。dirty scheduler を使ってもネイティブコードのメモリ破壊・クラッシュは VM 全体に及びうる。[OTP 28.5 NIF の障害範囲](https://github.com/erlang/otp/blob/OTP-28.5/erts/doc/references/erl_nif.md#L36-L52)・[長時間処理の扱い](https://github.com/erlang/otp/blob/OTP-28.5/erts/doc/references/erl_nif.md#L389-L447)
- **measured**　Apple M5、macOS 26.6.2、OTP 28.5 / ERTS 16.4、64-bit JIT、通常スケジューラ 1 本。リンクなしで 10,000 プロセスを生成し、全てが `status=waiting`、`message_queue_len=0` であることを確かめた。各プロセスの `process_info(Pid, memory)` は全件 **2,616 B**。同じ VM の `ps -o rss=` は生成前 63,328 KiB、生成後 88,240 KiB（差 24,912 KiB）だった。RSS は ping-pong 測定後の VM 全体が概算で占めた物理メモリで、親の PID リスト、アロケータが保持している常駐ページも含む。個々のプロセスの使用量を求めるには前者を見る。下記はリポジトリ直下で再現できる。[計測コード](../../experiments/processes.escript)・[process_info の定義](https://www.erlang.org/doc/apps/erts/erlang.html#process_info/2)

```sh
escript experiments/processes.escript
```

### 設計への示唆

**inferred**　信頼できるコードを静的にコンパイルする案では、受信待ちを小さな状態構造体で表せる。CPU を使い続けるハンドラにも応答性を求めるなら、ループの後方分岐や再帰に予算検査を挿入し、どの位置で状態を保存・再開できるかをコンパイラと実行環境の契約に含める。ブロッキングするホスト呼び出しには別プールと同時実行数の上限が要る。[JIT の検査位置](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/jit/arm/instr_common.cpp#L3079-L3112)・[dirty scheduler の設計理由](https://github.com/erlang/otp/blob/OTP-28.5/erts/doc/references/erl_nif.md#L431-L447)

### 未測定

1 本のスケジューラでの空プロセスを測った。複数コアでのキュー競合、CPU 占有中の応答遅延、稼働中ヒープの GC 停止時間はこの結果から見積もれない。[実験の条件](../../experiments/processes.escript)

## メッセージのサイズと受信条件は何に効くのか

### 要点

通常のリストやタプルを別プロセスへ送るとヒープ間のコピーが生じる。大きな参照カウント付きバイナリとモジュールのリテラルは同一ノード内で本体を共有できる。受信側でかかるコストはペイロードだけでなく、目的のメッセージまでに何件調べるかにも左右される。[OTP 28.5 の送受信ガイド](https://github.com/erlang/otp/blob/OTP-28.5/system/doc/efficiency_guide/eff_guide_processes.md#L117-L178)

### 実装と実測

- 同一ノード内の別プロセスへの送信では、OTP の通常経路が必要なワード数を計算しコピー先を確保する。バイナリ本体を共有できても、封筒のタプルや参照を保持する領域は別に必要。ノードをまたぐ送信は外部形式への符号化も必要になる。[メッセージの割り当てとコピー](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/erl_message.c#L821-L861)・[ローカル送信と分散送信](https://github.com/erlang/otp/blob/OTP-28.5/system/doc/efficiency_guide/eff_guide_processes.md#L117-L126)
- `message_queue_data=on_heap` なら受信側ヒープへの直接割り当てをまず試み、ロックを取れなければ heap fragment を使う。`off_heap` なら未受信ペイロードを個別の fragment に置き、長いキューでの GC 負荷を抑えられる。その分、短いキューでも割り当てが発生する。[ERTS のメッセージ割り当て戦略](https://www.erlang.org/doc/apps/erts/garbagecollection.html#message-allocating-strategies)
- selective receive はキューを順に調べ、先頭から最初に合うメッセージを取る。目的のメッセージの前に不一致が N 件あれば、その N 件を調べる。新しく生成した reference に全節で照合する場合、コンパイラが以前のメッセージを読み飛ばせることがある。[OTP 28.5 の具体例](https://github.com/erlang/otp/blob/OTP-28.5/system/doc/efficiency_guide/eff_guide_processes.md#L129-L180)
- **measured**　上記マシンで 2 プロセス間に同時 1 件の要求を送り、応答は常に同じ atom とした。要求には `{送信者PID, Payload}` を使い、各条件で 2,000 回ウォームアップ後、20,000 往復のバッチを 5 回計測した。表は各バッチの経過時間を往復数で割り、5 個の平均値の中央値を求めたもの。単発のメッセージ遅延の p50 とは異なる。要求待ちの `after 5000` も含む。[計測コード](../../experiments/processes.escript)

| 要求の Payload | バッチ平均 5 個（ns/往復、四捨五入） | バッチ平均の中央値（µs/往復） |
| --- | --- | ---: |
| atom | 1585, 1649, 1729, 1580, 1571 | 1.585 |
| 実行時に作った 256 B binary | 1600, 1619, 1592, 8251, 2190 | 1.619 |
| 実行時に作った 256 要素の整数リスト | 9434, 17879, 16604, 6426, 3723 | 9.434 |

### Rust/Tokio で同じ負荷を与えるとどうなるか

**measured**　同じマシン上で Erlang 版に続けて Rust 1.100.0、Tokio 1.54.1 の `release` バイナリを実行した。通常のユーザーコードを実行するスレッドを 1 本にし、2 タスク間で小さい要求を 1 件ずつ送り、5 秒の受信タイムアウト付きで小さい ACK を待つ。ウォームアップ、往復数、バッチ数は Erlang 版と同じ。リポジトリ直下で次のコマンドで計測できる。[Rust の実験コード](../../experiments/native/src/main.rs)・[依存バージョン](../../experiments/native/Cargo.lock)・[Tokio の current_thread](https://docs.rs/tokio/1.54.1/tokio/runtime/struct.Builder.html#method.new_current_thread)

```sh
cargo run --release --locked --manifest-path experiments/native/Cargo.toml
```

| 実装と要求 | バッチ平均 5 個（ns/往復、四捨五入） | バッチ平均の中央値（µs/往復） | 待機 10,000 個の追加前 → 後の OS RSS（KiB） | RSS 増分（KiB） |
| --- | --- | ---: | --- | ---: |
| Erlang/OTP、atom | 1585, 1649, 1729, 1580, 1571 | 1.585 | 63,328 → 88,240 | 24,912 |
| Rust/Tokio、`u8` | 148, 140, 135, 161, 227 | 0.148 | 1,840 → 11,776 | 9,936 |

同じ端末で `just lifecycle processes native fuel` を通した再計測では、BEAM の atom は 1.616 µs（RSS 増分 24,256 KiB）、Tokio は 0.304 µs（9,952 KiB）だった。特に短い Tokio の往復は実行間の揺れが大きい。ランタイムの機能を足したときの細かい差を評価するには、実行順を入れ替えた複数回の計測が必要になる。

Rust 側の RSS は task の future、容量 1 の有界 mpsc チャネル 10,000 個、親が保持する送信端と `JoinHandle` のベクタ、アロケータも含む。生成後に各タスクが一度実行され、空の受信で待機したところで `ps` を読む。単一スレッドなので、最後のタスクも待機に入るまで計測タスクは再開しない。両実装ともウォームアップ後のプロセス内での RSS 差分であり、Tokio タスク 1 個の専有バイト数は測っていない。[Rust の待機確認](../../experiments/native/src/main.rs)・[Tokio のチャネル割り当て](https://github.com/tokio-rs/tokio/blob/tokio-1.54.1/tokio/src/sync/mpsc/mod.rs#L89-L101)

Rust 側は固定の要求・返信チャネルを 1 本ずつ確保し、各方向に 1 バイトのトークンを送る。Erlang 側は各要求に返信先 PID を入れ、型の異なるメッセージも受けられる汎用 mailbox を使う。Rust 版には選択受信・強制的な予算検査・link / monitor・Supervisor・コード世代がない。この表が比較するのは、小さい要求 1 件をさばく 2 経路の実測時間と、各実装で待機数を増やしたときの OS RSS である。Supervisor やコード更新を実装した場合の増分は未測定。[Erlang の実験コード](../../experiments/processes.escript)・[Rust の実験コード](../../experiments/native/src/main.rs)・[Tokio の協調スケジューリング](https://github.com/tokio-rs/tokio/blob/tokio-1.54.1/tokio/src/task/mod.rs#L18-L37)

### 設計への示唆

**inferred**　小さな値を封筒内に置き、大きな immutable buffer を共有する経路を分けて比較したい。型が所有権の一意性を保証するなら、送信時に所有権を移せる。ただし受け渡した値が送信者のヒープに依存する設計では、送信者が終了しても受信者が値を読めるように寿命を管理する必要がある。リクエストの負荷試験では受信条件と滞留件数も揃える。[BEAM のコピーと受信走査](https://github.com/erlang/otp/blob/OTP-28.5/system/doc/efficiency_guide/eff_guide_processes.md#L117-L178)

### 未測定

ここでの往復時間には送受信、待機、スケジューリング、コピー、GC が一緒に入る。型別の差をコピー単体の時間には帰属できない。mailbox を滞留させる負荷、送信者が複数の場合、同じメッセージ表現を使った場合は別の実験が要る。[実験の条件](../../experiments/processes.escript)

## どの障害がプロセス内にとどまり、誰に伝わるか

### 要点

各プロセスが状態を自分のヒープに保ち、終了理由をランタイムが通知する。障害を知った側がどう回復するかは OTP の Supervisor に持たせられる。[Process 構造体](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/erl_process.h#L1044-L1150)・[Erlang のエラー処理](https://www.erlang.org/doc/system/ref_man_processes.html#error-handling)

### 実装と仕様

- link は双方向で、終了時の exit signal はリンク相手に届く。既定では相手の異常終了が自身の終了を引き起こす。正常終了 `normal` のリンク通知は通常は無視される。`trap_exit=true` ならリンクからの終了を `{'EXIT', Pid, Reason}` として受け取れる。相手へ明示的に送る `exit(Pid, kill)` は捕捉できない。[リンクと exit の条件表](https://github.com/erlang/otp/blob/OTP-28.5/system/doc/reference_manual/ref_man_processes.md#L588-L716)・[終了シグナルの送信実装](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/erl_proc_sig_queue.c#L2515-L2625)
- monitor は一方向。監視者が参照ごとに `{'DOWN', Ref, process, Pid, Reason}` を受け取り、観測しただけで一緒に終了することはない。対象がすでに消えていても `noproc` を受け取れる。生成時から終了を知る必要があれば、一体化した `spawn_monitor` または `spawn_link` を使える。[モニタの仕様](https://github.com/erlang/otp/blob/OTP-28.5/system/doc/reference_manual/ref_man_processes.md#L718-L740)・[spawn_monitor](https://www.erlang.org/doc/apps/erts/erlang.html#spawn_monitor/1)・[DOWN の生成](https://github.com/erlang/otp/blob/OTP-28.5/erts/emulator/beam/erl_proc_sig_queue.c#L2814-L2847)
- シグナルの到着順の保証は同じ送信元と同じ宛先の組に限られ、複数の送信者にまたがる全順序は保証されない。到着と `receive` で取り出す順序は別に考える。OTP 28 が導入した priority message を受信側が有効にすると、優先メッセージは普通のメッセージを追い越してキューに入る。[到着順の保証](https://github.com/erlang/otp/blob/OTP-28.5/system/doc/reference_manual/ref_man_processes.md#L500-L516)・[優先メッセージと取り出し順](https://github.com/erlang/otp/blob/OTP-28.5/system/doc/reference_manual/ref_man_processes.md#L352-L395)

### 設計への示唆

**inferred**　プロセスの停止と監視者への通知をランタイムの操作としてまとめ、古い PID に宛てたメッセージが再起動後の別個体に届かないよう世代を区別する。シグナルを受け付ける経路は、アプリケーションの mailbox が満杯のときにも終了通知を失わず、約束した順序を保てるよう設計する。未信頼ネイティブコードを動かすなら OS プロセスなどの保護境界が別に要る。[シグナル順序](https://github.com/erlang/otp/blob/OTP-28.5/system/doc/reference_manual/ref_man_processes.md#L500-L516)・[NIF の障害範囲](https://github.com/erlang/otp/blob/OTP-28.5/erts/doc/references/erl_nif.md#L36-L52)

### 未測定

この実験は単一ノードの通常時を測る。ノード全体の停止、外部ストレージへの書き込み、OOM 後の再起動には別の観測が要る。ノード間で `noconnection` を受けた場合には、相手のプロセスが実際には生きている場合もある。[分散リンクで失われる情報](https://github.com/erlang/otp/blob/OTP-28.5/system/doc/reference_manual/ref_man_processes.md#L622-L654)
