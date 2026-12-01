//! Measurement paths only. The gateway and guest images are the published prototype.
use super::{AnyError, Server, Socket, command, connect, receive, wait_pending};
use futures_util::{SinkExt, StreamExt, future::try_join_all};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

async fn sockets(url: &str, count: usize) -> Result<Vec<Socket>, AnyError> {
    let mut clients = Vec::with_capacity(count);
    for _ in 0..count {
        clients.push(connect(url).await?);
    }
    Ok(clients)
}

// One in-flight add per socket. Latency starts before send and ends on receipt.
async fn traffic(
    path: &Path,
    concurrency: usize,
    spin: bool,
    workload: &str,
) -> Result<(), AnyError> {
    let (server, url) = Server::start(path, spin)?;
    let mut clients = sockets(&url, concurrency).await?;
    let expected = try_join_all(clients.iter_mut().map(|ws| async {
        let expected = if workload == "who" {
            let id = command(ws, "who").await?;
            assert!(id.starts_with("broker "));
            id
        } else {
            "ok v1 0".to_owned()
        };
        for _ in 0..8 {
            assert_eq!(command(ws, workload).await?, expected);
        }
        Ok::<_, AnyError>(expected)
    }))
    .await?;
    const TOTAL: usize = 16_384;
    let rounds = TOTAL / concurrency;
    let start = Instant::now();
    let batches = try_join_all(
        clients
            .iter_mut()
            .zip(expected)
            .map(|(ws, expected)| async move {
                let mut times = Vec::with_capacity(rounds);
                for _ in 0..rounds {
                    let sent = Instant::now();
                    assert_eq!(command(ws, workload).await?, expected);
                    times.push(sent.elapsed().as_micros());
                }
                Ok::<_, AnyError>(times)
            }),
    )
    .await?;
    let elapsed = start.elapsed();
    let mut times: Vec<_> = batches.into_iter().flatten().collect();
    times.sort_unstable();
    assert_eq!(times.len(), TOTAL);
    println!(
        "traffic cmd={workload:?} clients={concurrency} spin={spin} replies={TOTAL} req_s={:.0} p50_us={} p99_us={}",
        TOTAL as f64 / elapsed.as_secs_f64(),
        times[TOTAL.div_ceil(2) - 1],
        times[(TOTAL * 99).div_ceil(100) - 1]
    );
    drop(server);
    Ok(())
}

async fn wait_for_replacement(control: &mut Socket, old: &str) -> Result<(), AnyError> {
    timeout(Duration::from_secs(5), async {
        while command(control, "counter").await? == old {
            tokio::task::yield_now().await;
        }
        Ok::<_, AnyError>(())
    })
    .await?
}

async fn fanout(path: &Path, count: usize, crash: bool) -> Result<(), AnyError> {
    let (server, url) = Server::start(path, true)?;
    let mut control = connect(&url).await?;
    let old = command(&mut control, "counter").await?;
    let old_pid = old.strip_prefix("counter ").ok_or("missing counter PID")?;
    let mut clients = sockets(&url, count).await?;
    let brokers = try_join_all(clients.iter_mut().map(|ws| command(ws, "who"))).await?;
    assert_eq!(
        command(&mut control, "hold").await?,
        format!("held {old_pid}")
    );
    // Positive, distinct deltas let us verify the reply went to the right socket
    // even when the VM handles the inputs in a different order.
    for (index, ws) in clients.iter_mut().enumerate() {
        ws.send(Message::text(format!("add {}", index + 1))).await?;
    }
    wait_pending(&mut control, count).await?;
    let started = Instant::now();
    let upgrade = command(&mut control, "upgrade").await?;
    let upgrade_rtt_us = started.elapsed().as_micros();
    let install_ns: u64 = upgrade
        .strip_prefix(&format!("upgraded {count} "))
        .ok_or("incomplete migration")?
        .parse()?;
    let round_start = Instant::now();
    if crash {
        assert_eq!(
            command(&mut control, "crash").await?,
            format!("killed {old_pid}")
        );
    } else {
        assert_eq!(
            command(&mut control, "release").await?,
            format!("released {old_pid}")
        );
    }
    let results = try_join_all(clients.iter_mut().map(receive)).await?;
    let last_us = round_start.elapsed().as_micros();
    let next_count = if crash {
        let failure = format!("down v2 {old_pid} Killed");
        assert!(results.iter().all(|reply| reply == &failure));
        wait_for_replacement(&mut control, &old).await?;
        1
    } else {
        let mut ordered = Vec::with_capacity(count);
        for (index, reply) in results.iter().enumerate() {
            let value: usize = reply
                .strip_prefix("ok v2 ")
                .ok_or("expected v2 reply")?
                .parse()?;
            ordered.push((value, index + 1));
        }
        ordered.sort_unstable();
        let mut sum = 0;
        for (value, delta) in ordered {
            sum += delta;
            assert_eq!(value, sum);
        }
        assert_eq!(command(&mut control, "counter").await?, old);
        sum + 1
    };
    let after = try_join_all(clients.iter_mut().map(|ws| command(ws, "who"))).await?;
    assert_eq!(after, brokers);
    assert_eq!(
        command(&mut control, "add 1").await?,
        format!("ok v2 {next_count}")
    );
    println!(
        "swap pending={count} crash={crash} install_ns={install_ns} upgrade_rtt_us={upgrade_rtt_us} terminal_replies={} last_observed_us={last_us}",
        results.len()
    );
    drop(server);
    Ok(())
}

async fn failures(path: &Path) -> Result<(), AnyError> {
    let (server, url) = Server::start(path, true)?;
    let mut client = connect(&url).await?;
    let mut control = connect(&url).await?;
    let broker = command(&mut client, "who").await?;
    for _ in 0..32 {
        let old = command(&mut control, "counter").await?;
        let pid = old.strip_prefix("counter ").ok_or("missing PID")?;
        assert_eq!(
            command(&mut client, "add 9223372036854775807").await?,
            "ok v1 9223372036854775807"
        );
        assert_eq!(
            command(&mut client, "add 1").await?,
            format!("down v1 {pid} Overflow")
        );
        wait_for_replacement(&mut control, &old).await?;
        assert_eq!(command(&mut client, "add 0").await?, "ok v1 0");
    }
    assert_eq!(command(&mut client, "who").await?, broker);
    assert_eq!(command(&mut client, "add 9").await?, "ok v1 9");
    assert!(command(&mut control, "hold").await?.starts_with("held "));
    client.send(Message::text("add 7")).await?;
    wait_pending(&mut control, 1).await?;
    drop(server); // Stops only the child spawned for this test.
    for ws in [&mut client, &mut control] {
        let frame = timeout(Duration::from_secs(5), ws.next()).await?;
        assert!(matches!(
            frame,
            None | Some(Err(_)) | Some(Ok(Message::Close(_)))
        ));
    }
    let (fresh, url) = Server::start(path, true)?;
    let mut client = connect(&url).await?;
    assert_eq!(command(&mut client, "add 1").await?, "ok v1 1");
    println!(
        "faults overflow_restarts=32 same_broker=true host_exit_closed_sockets=2 fresh_count=1"
    );
    drop(fresh);
    Ok(())
}

pub(super) async fn run(path: &Path) -> Result<(), AnyError> {
    failures(path).await?;
    for count in [1, 128] {
        traffic(path, count, false, "who").await?;
        for spin in [false, true] {
            traffic(path, count, spin, "add 0").await?;
        }
    }
    for count in [1, 128, 10_000] {
        for crash in [false, true] {
            fanout(path, count, crash).await?;
        }
    }
    Ok(())
}
