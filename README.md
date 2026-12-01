# beam-runtime-lab

多数の軽量プロセスを動かしながら、障害を一つの子に閉じ込め、状態を持ったままコードを更新するには何が必要か。Erlang/OTP を基準に、Rust と WebAssembly で同じ保証を実現するときの費用を調べる。

**[スクラッチ実装のアクター VM](vm/README.md)** はこの問いに対する動く実装である。Rust 標準ライブラリで命令実行、スケジューリング、メール配送、終了通知、コード世代を実装した。Supervisor はゲストプログラムとして動く。`just vm` でネイティブ実行、`just vm-wasm` で同じ VM を Wasm 上で実行できる。

設計と実測の概要は [BEAM の設計と実測](reports/BEAM%20の設計と実測.md) にまとめた。

[BEAM の性能コストと自作 VM の設計判断](vm/PERFORMANCE.md) では、整数表現、メールボックスの滞留、自作 VM の命令数と実行予算を個別に測った。

[OTP を使わずに Rust から C へ更新する実験](experiments/portable/README.md) では、同じ Wasm バイナリを Node.js とブラウザで動かし、PID、待ち行列、状態がどこまで引き継がれるかを検証した。

## 実験を動かす

リポジトリ直下で `just` を実行すると実験の一覧が出る。各実験は独立して実行できる。

| コマンド | 観測するもの | 確認した環境 |
| --- | --- | --- |
| `just lifecycle` | クラッシュ後の PID、更新前後の状態、待機中の要求、旧コードの回収 | Erlang/OTP 28.5（`escript`） |
| `just processes` | 10,000 プロセスのメモリ、3 種類のメッセージの往復時間 | Erlang/OTP 28.5 |
| `just native` | 同時 1 要求の往復時間と 10,000 待機タスクの RSS 増分 | Rust/Cargo 1.100.0、Tokio（`Cargo.lock` で固定） |
| `just fuel` | 同じ Wasm 関数が、実行予算に応じて完走または trap すること | Wasmtime CLI 51.0.0 |
| `just portable` | Rust → C の状態移行、更新拒否、子の再起動と兄弟の継続 | Node.js 24、Rust の wasm32 ターゲット、Zig の C コンパイラ |

計測には macOS arm64 と just 1.59.0 を使用した。Rust は release ビルドで動かす。RSS は OS プロセス全体の常駐メモリなので、同じマシンで一つずつ実験を動かし、各プロセスの生成前後を比較する。

## 調査ノート

- [軽量プロセスとメッセージ配送](research_notes/BEAM%20の設計と実測/processes.md) に、ERTS のスケジューラ、ヒープ、メッセージコピー、link と monitor のソース箇所と計測条件がある。
- [Supervisor とホットコード更新](research_notes/BEAM%20の設計と実測/lifecycle.md) に、再起動の条件、二世代のコード、状態変換の手順と失敗時の挙動がある。
- [実行環境と言語の選択](research_notes/BEAM%20の設計と実測/alternatives.md) に、Lunatic の公開履歴、ネイティブと Wasm の隔離範囲、更新時の型・メッセージ互換性、次に測る指標がある。
