# beam-vm-lab

Erlang の軽量プロセス、Supervisor、ホットコード更新を、他の言語から使える VM にどう実装するか。Erlang/OTP 28.5 のソースと実機で振る舞いを調べ、その一部を Rust 標準ライブラリで実装した。VM は独自の命令を解釈し、ネイティブと WebAssembly の両方で同じゲストプログラムを動かせる。

[次にやることと再開手順](TODO.md)

## 最初に動かす

Rust/Cargo だけでデモとテストを実行できる。手元で確認したコンパイラは Rust 1.100.0。

```sh
git clone https://github.com/mizchi/beam-vm-lab.git
cd beam-vm-lab
cargo run --release --locked --manifest-path vm/Cargo.toml -- demo vm/programs
cargo test --locked --manifest-path vm/Cargo.toml
```

デモでは無限ループする子とカウンタが同じスレッドで動く。コード更新時には PID 3 が旧版で 9、新版で 12 と応答する。続けてカウンタを異常終了させると Supervisor が PID 4 を起動し、初期状態から最初の加算に 1 と応答する。[ゲストの Supervisor](vm/programs/supervisor.avm)・[VM の命令と実装範囲](vm/README.md)

WebSocket を実際につなぐ試作は `just gateway-test` で動く。問い合わせ中の窓口を更新し、元の接続に新版から成功または旧 PID の終了理由が届くことを検査する。[ゲートウェイの動かし方](gateway/README.md)・[耐障害性・性能・ホットスワップの評価](gateway/EVALUATION.md)

ゲストのリリースは `just deployment-test` で試せる。manifest を適用し、窓口一つで新版を試してから全体に広げる。アイドル接続と保留要求を維持した連続更新、切り戻しまで実装している。[Deployment の操作と保証](gateway/deploy/README.md)

クラウドで動かす案では、GKE・EKS に既存ゲートウェイを置く場合と、Cloudflare Durable Objects にルームを割り当てる場合を比較した。`just workers-test` では実際の VM を Wasm として動かし、休眠とゲスト更新をまたいで元の WebSocket に返信する。ホストを強制終了した場合も、再接続して同じ要求 ID で結果を回収できる。[配置先の判断基準と試験](gateway/deploy/CLOUD.md#配置先の判断基準)

## 調査で分かったこと

| 問い | 結果 |
| --- | --- |
| どこまで VM が担うと、他言語に監督を持ち出せるか | VM に命令予算、メール配送、子の生成と終了通知を置いた。「子が落ちたら一度だけ再起動する」はゲストの命令で書けた。Python 構文の小さな言語も同じ VM を使う。[設計と実装](vm/README.md) |
| 障害復旧とコード更新で、何を引き継ぐか | OTP の実験では、再起動で PID が変わりカウンタは 41 から 0 に戻った。ホット更新では同じ PID とキューを保ち、状態を整数から map に変換できた。[OTP の実装と再現実験](research_notes/BEAM%20の設計と実測/lifecycle.md) |
| 問い合わせ中に窓口を更新し、問い合わせ先が再起動したら、誰に何が返るか | OTP では元の呼び出し元に旧 PID の終了理由が返り、次の要求が新 PID に届いた。この違いから、返信権と発行済み要求を別々に保持する型を提案する。[OTP と一緒に設計するアクター言語](vm/OTP.md) |
| どこに性能コストが現れるか | OTP の選択受信では、不一致メールが 0 件から 8,192 件になると、一致する 1 件あたりの仕事量が 6 から 8,198 reductions に増えた。自作 VM では単一タグの受信用にタグ別 FIFO を使う。[測定条件と設計判断](vm/PERFORMANCE.md) |
| ハンドラの実装言語をまたいで更新できるか | Rust 製から C 製の Wasm ハンドラへ更新し、キューに残った要求を同じ PID で処理できた。Node.js、Chromium、Firefox で検証した。[Wasm ハンドラ交換の実験](experiments/portable/README.md) |

背景と選択肢は [BEAM の設計と実測](reports/BEAM%20の設計と実測.md) にまとめた。自作 VM の現在の範囲は単一スレッド、64 ビット整数の状態とメッセージ、単一タグの選択受信、親による子の監視と要求単位の終了通知。関数呼び出しフレームや複合値を扱うための課題は [VM の設計メモ](vm/README.md#現在の範囲) に記録している。

## 実験を動かす

リポジトリ直下で `just` を実行すると実験の一覧が出る。各実験は独立して実行できる。

| コマンド | 観測するもの | 確認した環境 |
| --- | --- | --- |
| `just gateway` / `just gateway-test 10000` | WebSocket の待機 1 万接続、更新中の応答・障害、切断後の配送 | Rust/Cargo、Linux（RSS 測定） |
| `just vm` / `just vm-test` | 自作 VM のデモと振る舞いのテスト | Rust/Cargo |
| `just vm-wasm` / `just vm-python` | VM 自体の Wasm 実行と、他言語からの命令生成 | それぞれ Wasmtime と Rust の `wasm32-wasip1` ターゲット、または Rust と Python 3 |
| `just vm-costs` | 整数演算、受信キュー滞留、命令数、負荷時の p99 | Erlang/OTP、Rust/Cargo |
| `just lifecycle` | クラッシュ後の PID、更新前後の状態、待機中の要求、旧コードの回収 | Erlang/OTP 28.5（`escript`） |
| `just otp-contract` | 問い合わせ中の窓口を更新した後、同じ呼び出し元が受け取る正常応答と子の終了理由 | Erlang/OTP 28.5（`escript`） |
| `just processes` | 10,000 プロセスのメモリ、3 種類のメッセージの往復時間 | Erlang/OTP 28.5 |
| `just native` | 同時 1 要求の往復時間と 10,000 待機タスクの RSS 増分 | Rust/Cargo 1.100.0、Tokio（`Cargo.lock` で固定） |
| `just fuel` | 同じ Wasm 関数が、実行予算に応じて完走または trap すること | Wasmtime CLI 51.0.0 |
| `just portable` | Rust → C の状態移行、更新拒否、子の再起動と兄弟の継続 | Node.js 24、Rust の wasm32 ターゲット、Zig の C コンパイラ |

計測には macOS arm64 と just 1.59.0 を使用した。Rust は release ビルドで動かす。RSS は OS プロセス全体の常駐メモリなので、同じマシンで一つずつ実験を動かし、各プロセスの生成前後を比較する。

## 調査ノート

- [軽量プロセスとメッセージ配送](research_notes/BEAM%20の設計と実測/processes.md) に、ERTS のスケジューラ、ヒープ、メッセージコピー、link と monitor のソース箇所と計測条件がある。
- [Supervisor とホットコード更新](research_notes/BEAM%20の設計と実測/lifecycle.md) に、再起動の条件、二世代のコード、状態変換の手順と失敗時の挙動がある。
- [実行環境と言語の選択](research_notes/BEAM%20の設計と実測/alternatives.md) に、Lunatic の公開履歴、ネイティブと Wasm の隔離範囲、更新時の型・メッセージ互換性、次に測る指標がある。
