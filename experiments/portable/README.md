# OTP のプロセスをどこまで他の言語に移せるか

**実行中の子を Rust から C に更新できた。** Node.js、Chromium、Firefox に同じ二つの Wasm ファイルを渡し、同じ PID が更新前の要求を新版で処理すること、子が落ちても兄弟がそれまでの状態で動くことを確かめた。アクターの宛先、待ち行列、再起動方針は JavaScript ホストに置いた。Erlang/OTP、WASI、OS スレッドをゲストの実行に要求しない。[ホスト実装](child.mjs)・[検証コード](verify.mjs)

## 移植する契約

ホストは各子に PID、有界 FIFO、一度に一つのハンドラを割り当てる。モジュールはコンパイル結果を共有し、子ごとにインスタンスを持つ。この実験で PID を表すのは同一ホスト内でのみ比較できる `Symbol`、メールボックスの上限は 2 件。一回の `turn()` が一件を処理する。

| Wasm の export | 意味 |
| --- | --- |
| `abi_version() -> i32` | 呼び出し規約の版。この実験は 1。 |
| `schema() -> i32` | 自分が処理できる状態の現在の形式。Rust 版は 1、C 版は 2。 |
| `step(state: i64, delta: i32) -> i64` | 一件を処理して新状態を返す。初期状態は両版とも 0。 |
| `migrate(from_schema: i32, state: i64) -> i64` | 旧状態から新版用の状態を作る。対応しない形式は trap で拒否する。 |

状態はホストが保持する 64 ビットの値で、ゲストへの import は 0 件。v1 は下位 32 ビットに合計を持つ。v2 は上位 32 ビットに更新後の処理件数を加えた。ホストはビットの意味を解釈せず、メッセージの間で新版をインスタンス化し、移行が成功してから `(コード, 状態)` を一緒に交換する。[Rust 版](counter_v1.rs)・[C 版](counter_v2.c)

## 同じ試験を通した環境

macOS arm64、Rust 1.100.0、Zig 0.17.1 でビルドした。Node.js 24.22.2、Playwright の Chromium 145.0.7632.6 と Firefox 146.0.1 の三環境で以下を観測した。Wasmtime CLI 51.0.0 でも両ファイルの `step` を単体で呼べた。ライフサイクルの検証には JavaScript ホストを使った。

| 操作 | 観測 |
| --- | --- |
| Rust で合計を 7 にし、+2、+3 をキューに入れてから C をロード | 同じ PID が 9、12 の順に返した。C が記録した処理件数は 1、2。 |
| +1 が待つ間に、schema 2 を読めない Rust 版への降格を試す | 移行は trap。同じ PID が C 版を続け、合計 13、処理件数 3。 |
| 負の入力で処理中の C 版を trap させる | 親は終了した PID を観測。旧宛先と旧キューを失効させ、新 PID の C 版は初期状態から +1 を処理。兄弟は 41 から 42 へ進んだ。 |

リポジトリ直下で `just portable` を実行する。ビルドには Rust の `wasm32-unknown-unknown` ターゲット（`rustup target add wasm32-unknown-unknown`）と `zig cc` が必要。ブラウザでは `just portable-build` の後に次のコマンドで静的ファイルを配信し、`http://127.0.0.1:8000/` を開く。同じ検証関数が結果を画面に出す。

```sh
python3 -m http.server 8000 --bind 127.0.0.1 --directory experiments/portable
```

## インスタンスの費用

初期線形メモリの長さを Node.js で直接読んだ。コンパイラ既定のリンク設定では Rust・C とも 1,048,576 B。今回はスカラー演算だけなので、線形メモリ上のスタックサイズを 0 にして全検証を通せた。この設定で初期線形メモリは両方 0 B、Wasm ファイルはそれぞれ 144 B、186 B だった。エンジンのインスタンス管理、実行スタック、JS のキューは別にメモリを使う。ここで測ったバイト数からアクターの常駐量は求められない。

`just portable-build 1048576` と `just portable-build 0` のそれぞれの後で、次のコマンドを実行すると再現できる。スタック上に配列などを置くハンドラには、そのコード用の領域を別途見積もる。

```js
// リポジトリ直下で node --input-type=module に渡す
import { readFile } from "node:fs/promises";
for (const version of ["v1", "v2"]) {
  const bytes = await readFile(`experiments/portable/build/${version}.wasm`);
  const { instance } = await WebAssembly.instantiate(bytes);
  console.log(version, bytes.length, instance.exports.memory.buffer.byteLength);
}
```

## 他の言語・ホストに適用する条件

- **既存の Erlang を持ち出す場合**は AtomVM にブラウザ・Node.js 用の Wasm ポートと組み込み向け実装がある。BEAM 命令と OTP ライブラリの対応範囲は部分的なので、既存アプリで使う `gen_server`、`supervisor`、更新 API を個別に照合する。[実行環境](https://www.atomvm.net/doc/main/getting-started-guide.html#getting-started-with-atomvm-webassembly)・[対応機能](https://www.atomvm.net/doc/main/programmers-guide.html#atomvm-features)
- **他言語でアクターを書く場合**、必要なのは一件の処理を完了して制御を返す関数、状態の単独所有、版をまたいで読めるメッセージと状態である。JVM やネイティブでも同じ契約を直接実装できる。例えば Java / Scala には Apache Pekko の Supervisor がある。各処理系で PID や再起動時のキューの扱いは異なるため、同じ検証シナリオで互換性を決める。複雑な文字列・レコードを言語間で渡す段階では WIT が型の記述に使える。状態の意味と移行関数はアプリケーションが与える。[Apache Pekko の障害処理](https://pekko.apache.org/docs/pekko/current/typed/fault-tolerance.html)・[WIT](https://component-model.bytecodealliance.org/design/wit.html)
- **CPU を明け渡す保証**はホストごとに設計する。ここでは各ハンドラが有限時間で戻る。ブラウザの同期 Wasm 呼び出しが戻らない間、同じスレッド上のタイマーや次の子には制御が回らない。協調的に計算を分割するか、強制停止が必要なら Worker に閉じ込める。Worker を共有すると停止時はその中の全アクターが影響を受ける。Wasmtime ホストでは fuel / epoch による打ち切りや yield を設定できる。[Wasm の JS API](https://www.w3.org/TR/wasm-js-api-2/)・[Worker の終了](https://html.spec.whatwg.org/multipage/workers.html#dom-worker-terminate)・[Wasmtime の割り込み](https://docs.wasmtime.dev/examples-interrupting-wasm.html)

この試作で扱ったのは同期ハンドラ、一つの子を再起動する方針、メッセージ境界の更新である。任意の命令位置にあるスタック、処理中の外部 I/O、GC ヒープのオブジェクト参照を異なる言語へ移すには追加の契約が要る。低コスト化を評価する次の比較は、同じ応答期限を設定し、長い計算を混ぜたときの p99 遅延と、待機中の 1 万体を増やしたときの RSS を測ることになる。
