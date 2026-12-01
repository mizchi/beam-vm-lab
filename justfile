default:
    @just --list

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
