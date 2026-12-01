use std::process::{self, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::runtime::Builder;
use tokio::sync::mpsc;

fn main() {
    let runtime = Builder::new_current_thread().enable_time().build().unwrap();
    runtime.block_on(async {
        tokio::spawn(echo_benchmark()).await.unwrap();
        idle_benchmark(10_000).await;
    });
}

async fn echo_benchmark() {
    let (requests, mut inbox) = mpsc::channel::<u8>(1);
    let (replies, mut acks) = mpsc::channel::<u8>(1);
    let echo = tokio::spawn(async move {
        while let Some(1) = inbox.recv().await {
            replies.send(2).await.unwrap();
        }
    });
    roundtrips(&requests, &mut acks, 2_000).await;
    let count = 20_000;
    let mut samples = [0.0; 5];
    for sample in &mut samples {
        let start = Instant::now();
        roundtrips(&requests, &mut acks, count).await;
        *sample = start.elapsed().as_nanos() as f64 / count as f64;
    }
    let batch_means = samples.map(|ns| ns.round() as u64);
    samples.sort_by(f64::total_cmp);
    println!(
        "token ns/roundtrip median={:.1} batch_means={batch_means:?}",
        samples[2]
    );
    drop(requests);
    echo.await.unwrap();
}

async fn roundtrips(requests: &mpsc::Sender<u8>, acks: &mut mpsc::Receiver<u8>, count: usize) {
    for _ in 0..count {
        requests.send(1).await.unwrap();
        let ack = tokio::time::timeout(Duration::from_secs(5), acks.recv())
            .await
            .expect("echo timed out");
        assert_eq!(ack, Some(2));
    }
}

async fn idle_benchmark(count: usize) {
    let before = rss_kib();
    let started = Arc::new(AtomicUsize::new(0));
    let mut actors = Vec::with_capacity(count);
    for _ in 0..count {
        let (sender, mut inbox) = mpsc::channel::<u8>(1);
        let first_poll = Arc::clone(&started);
        let handle = tokio::spawn(async move {
            first_poll.fetch_add(1, Ordering::Relaxed);
            drop(first_poll);
            assert_eq!(inbox.recv().await, None);
        });
        actors.push((sender, handle));
    }
    // On this single thread, the last actor reaches its empty recv().await
    // before the measurement task can run again.
    while started.load(Ordering::Relaxed) != count {
        tokio::task::yield_now().await;
    }
    let after = rss_kib();
    println!("idle={count} rss_kib before={before:?} after={after:?}");
    for (sender, handle) in actors {
        drop(sender);
        handle.await.unwrap();
    }
}

fn rss_kib() -> Option<u64> {
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &process::id().to_string()])
        .output()
        .ok()?;
    std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()
}
