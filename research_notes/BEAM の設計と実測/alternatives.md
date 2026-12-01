# 実行環境の選択とホット更新の契約

## Lunatic の何を引き継げるか

### 結論

Lunatic は、Wasm の隔離にメールボックス、監視、実行予算を組み合わせた先例として読む。新規実装が依存できる範囲は、ランタイム本体の公開状況と、個々の機能の保証を分けて判断する。

### 一次資料

- 2026-12-02 JST に GitHub API を確認した。Latest リリースは 2023-05-03 の v0.13.2。Wasmtime 8.0 への更新、process monitoring、spawn 上限を含む。既定ブランチ `main` の先端は 2025-03-29 の `28a2f38` で、Rust 1.80 でのビルド修正を取り込んだ。リポジトリの `archived` は `false`。保守予定を尋ねる issue #232 は open で、確認時の返信は利用者からの一件だった。[リリース](https://github.com/lunatic-solutions/lunatic/releases/tag/v0.13.2)・[main 先端](https://github.com/lunatic-solutions/lunatic/commit/28a2f387ebf6a64ce4b87e2638812e2c032d5049)・[GitHub API](https://api.github.com/repos/lunatic-solutions/lunatic)・[issue #232](https://github.com/lunatic-solutions/lunatic/issues/232)
- Lunatic はプロセス単位の資源アクセス制限と、Wasm ゲストから見たプリエンプティブな実行を掲げる。変更履歴には独立したメールボックス、link、実行時のモジュールロードもある。[README](https://github.com/lunatic-solutions/lunatic/blob/28a2f387ebf6a64ce4b87e2638812e2c032d5049/README.md)・[変更履歴](https://github.com/lunatic-solutions/lunatic/blob/28a2f387ebf6a64ce4b87e2638812e2c032d5049/CHANGELOG.md)

### 設計上の判断

新しい Wasm モジュールをロードできても、稼働中のアクターが持つ状態、処理中の要求、キューの旧メッセージをどこへ渡すかは別の契約になる。新規の実装では Wasmtime を直接組み込み、Lunatic を設計の比較対象にすると、監視や更新の保証を自分たちの試験で固定できる。

### 未確認

公開履歴から保守終了の意思や今後のリリース予定までは確認できない。

## アクターをどこで動かすか

### 結論

既存の OTP がアプリケーションに適合するなら、そのまま採用できる。再実装の実験では、短く終了する信頼済みハンドラをネイティブ実行したときの費用を測り、外部から受け取るコードを隔離する場合だけ Wasmtime の費用を加えて比較する。

### 一次資料

- **Erlang/OTP または Gleam の Erlang ターゲット**。Gleam は OTP 上でアクターやメッセージに型を付けられる。`gleam_otp` には未対応の system message があるので、状態移行を要するプロセスには Erlang の `gen_server` を使う構成も選べる。リリース単位の更新・降格は OTP に `.appup` と `relup` の仕組みがある。[Gleam OTP](https://gleam-otp.hexdocs.pm/index.html)・[OTP Release Handling](https://www.erlang.org/doc/system/release_handling.html)
- **Rust ネイティブ**。Tokio の bounded MPSC は件数上限と送信側への背圧を提供する。Future の 1 回の `poll` 内で CPU ループを続ければ、他のタスクが待たされる。開始済みの `spawn_blocking` は `abort` で止められず、Rust の `catch_unwind` が捕捉できるのは unwind する panic に限る。[Tokio MPSC](https://docs.rs/tokio/1.54.1/tokio/sync/mpsc/)・[協調スケジューリング](https://docs.rs/tokio/1.54.1/tokio/task/coop/)・[spawn_blocking](https://docs.rs/tokio/1.54.1/tokio/task/fn.spawn_blocking.html)・[Rust の panic](https://doc.rust-lang.org/std/panic/fn.catch_unwind.html)
- **Rust ホストと Wasmtime**。Wasm はインスタンスの線形メモリに境界を設け、外部への操作は import に限定する。fuel は Wasm 演算に基づく実行予算、epoch はホストが進めるカウンターによる割り込みで、停止位置はタイミングに依存する。trap ならその呼び出しは終了し、非同期 yield なら再開できる。どちらも同期的に停止しているホスト関数には作用しない。[隔離境界](https://docs.wasmtime.dev/security.html)・[割り込み](https://docs.wasmtime.dev/examples-interrupting-wasm.html)・[Wasmtime 51 の設定](https://docs.rs/wasmtime/51.0.0/wasmtime/struct.Config.html#method.epoch_interruption)
- **Wasm の密度**。`InstancePre` でリンク処理を前倒しし、pooling allocator で領域を再利用できる。プール枯渇時はインスタンス生成が失敗する。`ResourceLimiter` の対象はゲストのメモリ、テーブルなどで、ホストのキューやランタイムの全割り当ては対象外。Wasm の予約仮想アドレス量と常駐メモリは異なる指標になる。[Fast Instantiation](https://docs.wasmtime.dev/examples-fast-instantiation.html)・[ResourceLimiter](https://docs.rs/wasmtime/51.0.0/wasmtime/trait.ResourceLimiter.html)
- **外部 OS プロセス**。Erlang の外部プログラム用 port は、別プロセスとバイト列をやり取りする。ネイティブライブラリの abort や回収不能な同期呼び出しまで隔離する場合は、この境界をワーカー単位に置ける。Rust の子プロセスはハンドルを破棄しても終了しないので、親が終了と回収を担当する。[Erlang ports](https://www.erlang.org/doc/system/ports.html)・[Rust Child](https://doc.rust-lang.org/std/process/struct.Child.html)

### 設計上の判断と小実験

必要な言語特性は、アクターが可変状態を単独で所有できること、値の所有権を移すか不変データを共有できること、処理を中断・再開する境界を表現できること、異なる版が解釈できるメッセージと状態を書けること。型付きメッセージは同じ版の取り違えを減らす。新旧バイナリが混在する期間の互換性は、入力形式の版と移行テストで確認する。ネイティブ側では単一所有の状態と typed enum、巨大な読み取り専用バイト列には必要なときだけ参照カウント付きバッファを使う。

OTP をベースラインに、信頼済み Rust は一度に扱う件数を制限し、長い計算にはハンドラ内の中断点を設ける。ネイティブの型を同一ビルドに閉じれば通常の配送に直列化は不要。ビルドに同梱したハンドラの切替を超えて未知の新版を投入する要件なら、独立にロードできる Wasm を更新単位にするか、別プロセスの新版へ状態を渡す。ネイティブの所有権だけで実行時間・メモリ使用量・FFI の停止を制限することはできない。

Wasm 案の試作には Rust と Cargo、Wasmtime の埋め込み API、ゲストの Wasm コンパイラまたは WAT、非同期 I/O 用 executor があればよい。コア Wasm の小さな export で始め、多言語境界が必要になれば WIT でインターフェイスを書く。コードは一度コンパイルして共有し、可変のインスタンスは隔離単位ごとに持つ。アクターをまとめる場合は、同一インスタンスの障害が及ぶ範囲も広がる。キュー・同時 I/O・インスタンス数・コードキャッシュ・メッセージのバイト数はホストが課金し、同期ブロックする FFI は別プロセスで期限を管理する。[WIT の役割](https://component-model.bytecodealliance.org/design/wit.html)・[Wasmtime の事前コンパイル](https://docs.wasmtime.dev/examples-pre-compiling-wasm.html)

**measured** — ローカルの Wasmtime 51.0.0 で [100 回の有限ループ](../../experiments/fuel.wat) を実行した。fuel が 10,000 のとき戻り値は `100`、終了コードは 0。fuel が 10 のとき `all fuel consumed by WebAssembly` で trap した。ここで確かめたのは計算予算の強制だけで、応答時間と再開可能な yield は測っていない。

```sh
wasmtime run -W fuel=10000 --invoke run experiments/fuel.wat
wasmtime run -W fuel=10 --invoke run experiments/fuel.wat
```

### 未確認

この確認ではネイティブと Wasm のメモリ差、短いメッセージの配送時間、負荷時の公平性は分からない。上限の数値や採用方式はワークロードの計測から決める。

## 再起動と更新をどう区別して検証するか

### 結論

ホストに宛先、メールボックス、監視を持たせ、実装と状態をメッセージ処理の境界で一緒に切り替える。再起動ではプロセスの世代を進め、更新では同じプロセスとメールボックスを保つ。

### 一次資料

- OTP の release handling は稼働中のシステムの更新・降格を扱い、必要に応じてプロセスを suspend して状態変換を呼び、resume する。`gen_server:code_change/3` は新しい内部状態を返す。WIT は入出力型や resource を記述する言語であり、古い状態の意味を新しい構造へ写す規則はアプリケーションが与える。[OTP Release Handling](https://www.erlang.org/doc/system/release_handling.html)・[gen_server:code_change/3](https://www.erlang.org/doc/apps/stdlib/gen_server.html#c:code_change/3)・[WIT](https://component-model.bytecodealliance.org/design/wit.html)

### 設計上の判断

| ホストの契約案 | 具体的な振る舞い |
| --- | --- |
| 宛先と通知 | `Pid = (slot, generation)` と子の論理名を分ける。監視を起動と同時に登録し、終了した世代の `Down(pid, reason)` を一度通知する。古い宛先へ送ったメッセージを新しい子へ誤配しない。 |
| メールボックス | まず FIFO、一度に実行するハンドラは一つ。送信者ごとの順序を維持し、件数・バイト数の上限に達したら `Full` を返す。待機する送信タスクの数にも上限を置く。システム通知にはデータキューと別の配送経路を持つ。 |
| 通常終了と異常終了 | Supervisor は `ChildSpec` と時間窓ごとの再起動回数を持つ。初期版は `one_for_one`。障害では対象の状態と未処理メールを破棄し、初期状態または最後に確定したチェックポイントで再起動する。上限超過は親へ伝播する。 |
| 版とデータ | `MessageVersion`、`StateVersion`、`CodeVersion` は別。通常処理中はアクター固有の表現を保ち、`snapshot` と副作用のない `migrate` は更新時だけ使う。ソケットやタイマーなどの所有者はホストにして、ゲストは失効を検査できるハンドルで参照する。 |

更新手順の案は次の通り。

1. 新しいコードを先にロードし、import、対応する状態・メッセージの版、旧形式の変換を検査する。容量には移行中に並存する二世代分を含める。
2. 一つのアクターの受付を維持したまま、次のメールの取り出しを止める。処理中の一件が完了した境界を選ぶ。期限までに完了しなければ更新を延期する。外部要求の完了通知には要求 ID と世代を付け、旧仕様を解釈できる期間を決める。
3. 旧状態を保持したまま、新インスタンスでスナップショットから新状態を構築する。変換失敗や trap なら候補を破棄し、同じキューを旧版で再開。成功時だけ所有者が `(code, state)` を一度に交換し、同じ PID で配送を再開する。メールごとの旧版参照や旧コード内のスタックがなくなってから、旧版を回収する。
4. 新版が最初の外部副作用を確定した後の降格には、新版で増えた状態の逆変換と外部側の互換性が必要になる。スナップショットを戻すだけでは送信済みの応答や DB 書き込みは戻らない。必要な操作に限り操作 ID による重複排除や outbox を使い、回復可能な境界を明示する。

最初に比較する負荷は、同時に待つ一万アクター、固定回数の小さな往復、大きなバッファの転送、CPU を占有する一体と周期的な短い要求の組合せ、キューが埋まる最中の障害・更新。ワーカー数とメッセージサイズを揃え、ウォームアップ後の往復分位点、単位時間あたりの配送完了数、アイドル時の RSS 増分 / 体、spawn から最初の応答まで、更新中の最大停止時間と二世代分のメモリピークを別々に記録する。Wasm は pool 有無、cold compile と事前コンパイル、fuel と epoch を固定・明記する。キューあふれ時は拒否件数も数える。正しさは障害後の PID の変化、更新後の同一 PID と状態継承、移行中に受けたメッセージの順序、移行失敗時の旧版継続で検証する。

### 未確認

上記の契約は提案である。多ノードでのメッセージ配送、永続化済み更新とホスト全体のクラッシュの整合性、複数アクターの一斉切替は、単一ノードの実験に追加の設計と検証を要する。
