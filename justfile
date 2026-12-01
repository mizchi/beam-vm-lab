default:
    @just --list

# ローカルの WebSocket ゲートウェイを起動する
gateway port="8080":
    cargo run --quiet --locked --release --manifest-path gateway/Cargo.toml -- {{port}}

# ルームごとに Durable Object を割り当て、実 VM の Wasm で加算するローカル試験
workers-test $workerd_bin="workerd":
    mkdir -p experiments/workers/build
    rustc --edition=2024 --target wasm32-unknown-unknown --crate-type rlib --crate-name actor_vm -C opt-level=s vm/src/lib.rs -o experiments/workers/build/libactor_vm.rlib
    rustc --edition=2024 --target wasm32-unknown-unknown --crate-type cdylib -C opt-level=s -C strip=symbols --extern actor_vm=experiments/workers/build/libactor_vm.rlib experiments/workers/counter.rs -o experiments/workers/build/vm.wasm
    "$workerd_bin" test experiments/workers/test.capnp

# ローカルの desired.json を監視してゲストを段階更新する
gateway-managed $directory port="8080":
    cargo run --quiet --locked --release --manifest-path gateway/Cargo.toml -- {{port}} --deployment-dir "$directory"

# 宣言の適用、カナリア、連続更新・切り戻しを実接続で検証する
deployment-test: (gateway-test "deployment")

# 実接続で更新・障害・切断を再現する。引数は追加の待機接続数
gateway-test idle="0":
    cargo build --quiet --locked --release --manifest-path gateway/Cargo.toml --target-dir gateway/target --bins --examples
    gateway/target/release/examples/probe gateway/target/release/actor-gateway {{idle}}

# 連続障害、通信中の負荷、1 万件の保留要求の一斉更新を測定する
gateway-eval: (gateway-test "evaluate")

# 問い合わせ中の窓口を更新し、元の呼び出し元への成功・障害の配送を実 OTP で確認する
otp-contract:
    escript experiments/otp-contract/run.escript reply
    escript experiments/otp-contract/run.escript crash

# OTP JIT と native の整数演算、受信走査、自作 VM の命令数と応答遅延を測る
vm-costs:
    escript experiments/beam_costs.escript
    cargo run --quiet --locked --release --manifest-path vm/Cargo.toml --example costs

# 自作 VM で命令の中断、監督、コード世代の切り替えを検証する
vm:
    cargo run --quiet --locked --release --manifest-path vm/Cargo.toml -- demo vm/programs

# VM の公開 API から配送・障害・更新の振る舞いを検証する
vm-test:
    cargo test --locked --manifest-path vm/Cargo.toml

# 受信待ち 1 万体を追加したときのネイティブ VM の常駐メモリを測る
vm-idle:
    cargo run --quiet --locked --release --manifest-path vm/Cargo.toml --example idle

# 同じ VM を Wasm にコンパイルし、同じ命令ファイルを実行する
vm-wasm:
    cargo build --locked --release --manifest-path vm/Cargo.toml --target-dir vm/target --target wasm32-wasip1
    wasmtime run --dir vm/programs::programs vm/target/wasm32-wasip1/release/actor-vm.wasm demo programs

# Python 構文で書いた受信とループを VM 命令に変換して実行する
vm-python:
    mkdir -p vm/target
    python3 vm/examples/python/compile.py 2 vm/examples/python/countdown.py > vm/target/countdown.avm
    cargo run --quiet --locked --release --manifest-path vm/Cargo.toml -- run 1 64 vm/examples/python/client.avm vm/target/countdown.avm

# OTP でプロセスのメモリとメッセージ往復時間を測る
processes:
    escript experiments/processes.escript

# クラッシュ、再起動、状態移行、旧コードの回収を検証する
lifecycle:
    escript experiments/lifecycle/run.escript

# Rust/Tokio の待機タスクとメッセージ往復を同じ件数で測る
native:
    cargo run --release --locked --manifest-path experiments/native/Cargo.toml

# 同じ Wasm 関数の正常終了と fuel 枯渇による trap を検証する
fuel:
    #!/bin/sh
    set -eu
    result=$(wasmtime run -W fuel=10000 --invoke run experiments/fuel.wat)
    echo "fuel=10000: $result"
    test "$result" = 100
    if error=$(wasmtime run -W fuel=10 --invoke run experiments/fuel.wat 2>&1); then
        echo "fuel=10: expected a trap, got $error" >&2
        exit 1
    fi
    if ! echo "$error" | grep -Fq 'wasm trap: all fuel consumed by WebAssembly'; then
        echo "$error" >&2
        exit 1
    fi
    echo 'fuel=10: wasm trap: all fuel consumed by WebAssembly'

# Rust と C のハンドラを Core Wasm にコンパイルする
portable-build $stack_bytes="0":
    mkdir -p experiments/portable/build
    rustc --edition=2024 --target wasm32-unknown-unknown --crate-type=cdylib -C opt-level=s -C panic=abort -C strip=symbols -C "link-arg=-zstack-size=$stack_bytes" experiments/portable/counter_v1.rs -o experiments/portable/build/v1.wasm
    zig cc -target wasm32-freestanding -nostdlib -Os -Wl,--no-entry -Wl,--strip-all "-Wl,-z,stack-size=$stack_bytes" -Wl,--export=abi_version -Wl,--export=schema -Wl,--export=migrate -Wl,--export=step experiments/portable/counter_v2.c -o experiments/portable/build/v2.wasm

# 言語をまたぐ更新・移行拒否・子の再起動を Node.js で検証する
portable: portable-build
    node --input-type=module -e 'import { readFile } from "node:fs/promises"; import { verify } from "./experiments/portable/verify.mjs"; console.log(await verify(readFile));'
