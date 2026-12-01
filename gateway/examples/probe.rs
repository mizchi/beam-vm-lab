//! Run against a fresh gateway process per scenario. All sockets use the public protocol.
#[path = "probe/deployment.rs"]
mod deployment;
#[path = "probe/evaluation.rs"]
mod evaluation;

use futures_util::{SinkExt, StreamExt};
use std::{
    error::Error,
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream,
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

type AnyError = Box<dyn Error>;
type Socket = WebSocketStream<TcpStream>;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Server {
    fn start(path: &Path, spin: bool) -> Result<(Self, String), AnyError> {
        let mut child = Command::new(path);
        child.arg("0");
        if spin {
            child.arg("--spin");
        }
        Self::launch(child)
    }

    fn launch(mut child: Command) -> Result<(Self, String), AnyError> {
        let mut server = Server(child.stdout(Stdio::piped()).spawn()?);
        let mut url = String::new();
        BufReader::new(server.0.stdout.take().unwrap()).read_line(&mut url)?;
        if !url.starts_with("ws://127.0.0.1:") {
            return Err("gateway did not announce its listener".into());
        }
        Ok((server, url.trim().to_owned()))
    }

    fn rss_kib(&self) -> Option<usize> {
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.0.id())).ok()?;
        status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    }
}

async fn connect(url: &str) -> Result<Socket, AnyError> {
    let stream = TcpStream::connect(url.strip_prefix("ws://").unwrap()).await?;
    stream.set_nodelay(true)?;
    let config = WebSocketConfig::default()
        .read_buffer_size(1024)
        .write_buffer_size(0);
    Ok(client_async_with_config(url, stream, Some(config)).await?.0)
}

async fn receive(ws: &mut Socket) -> Result<String, AnyError> {
    let frame = timeout(Duration::from_secs(5), ws.next())
        .await?
        .ok_or("connection closed")??;
    Ok(frame.into_text()?.to_string())
}

async fn command(ws: &mut Socket, text: &str) -> Result<String, AnyError> {
    ws.send(Message::text(text.to_owned())).await?;
    receive(ws).await
}

async fn wait_pending(control: &mut Socket, count: usize) -> Result<(), AnyError> {
    let expected = format!("pending {count}");
    timeout(Duration::from_secs(5), async {
        while command(control, "pending").await? != expected {
            sleep(Duration::from_millis(1)).await;
        }
        Ok::<_, AnyError>(())
    })
    .await?
}

async fn scenario(path: &Path, idle: usize, crash: bool) -> Result<(), AnyError> {
    let (server, url) = Server::start(path, true)?;
    let mut client = connect(&url).await?;
    let mut control = connect(&url).await?;
    let broker = command(&mut client, "who").await?;
    let original = command(&mut control, "counter").await?;
    let old_pid = original.strip_prefix("counter ").ok_or("missing counter")?;
    let baseline = server.rss_kib();
    let mut parked = Vec::with_capacity(idle);
    for _ in 0..idle {
        parked.push(connect(&url).await?);
    }
    // A barrier on the last established connection includes the server-side actor.
    if let Some(last) = parked.last_mut() {
        assert!(command(last, "who").await?.starts_with("broker "));
    }
    let loaded = server.rss_kib();
    assert_eq!(
        command(&mut control, "hold").await?,
        format!("held {old_pid}")
    );
    client.send(Message::text("add 7")).await?;
    wait_pending(&mut control, 1).await?;
    assert_eq!(command(&mut client, "add 100").await?, "busy");
    let upgrade = command(&mut control, "upgrade").await?;
    let pause_ns: u64 = upgrade
        .strip_prefix("upgraded 1 ")
        .ok_or("pending broker was not migrated")?
        .parse()?;
    let expected = if crash {
        assert_eq!(
            command(&mut control, "crash").await?,
            format!("killed {old_pid}")
        );
        format!("down v2 {old_pid} Killed")
    } else {
        assert_eq!(
            command(&mut control, "release").await?,
            format!("released {old_pid}")
        );
        "ok v2 7".to_owned()
    };
    assert_eq!(receive(&mut client).await?, expected);
    assert_eq!(command(&mut client, "who").await?, broker);
    if crash {
        timeout(Duration::from_secs(5), async {
            while command(&mut control, "counter").await? == original {
                sleep(Duration::from_millis(1)).await;
            }
            Ok::<_, AnyError>(())
        })
        .await??;
    }
    let expected_count = if crash { 1 } else { 8 };
    let next = format!("ok v2 {expected_count}");
    assert_eq!(command(&mut client, "add 1").await?, next);
    let mut rtt = Vec::with_capacity(1000);
    for _ in 0..1000 {
        let start = Instant::now();
        assert_eq!(command(&mut client, "add 0").await?, next);
        rtt.push(start.elapsed().as_micros());
    }
    rtt.sort_unstable();
    println!(
        "{}: {broker}, pending=[{expected}], next={expected_count}, idle={idle}, p99_us={}, install_migrate_ns={pause_ns}, server_rss_kib={baseline:?}->{loaded:?}",
        if crash { "crash" } else { "reply" },
        rtt[989]
    );
    // Dropping a waiting socket retires its reply address; the worker still processes its +3.
    let mut leaving = connect(&url).await?;
    let old_broker = command(&mut leaving, "who").await?;
    command(&mut control, "hold").await?;
    leaving.send(Message::text("add 3")).await?;
    wait_pending(&mut control, 1).await?;
    leaving.close(None).await?;
    wait_pending(&mut control, 0).await?;
    let mut newcomer = connect(&url).await?;
    let new_broker = command(&mut newcomer, "who").await?;
    assert_ne!(old_broker, new_broker);
    newcomer.send(Message::text("add 0")).await?;
    wait_pending(&mut control, 1).await?;
    command(&mut control, "release").await?;
    assert_eq!(
        receive(&mut newcomer).await?,
        format!("ok v2 {}", expected_count + 3)
    );
    assert_eq!(command(&mut newcomer, "who").await?, new_broker);
    drop(server);
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), AnyError> {
    let mut args = std::env::args().skip(1);
    let executable = args
        .next()
        .ok_or("expected GATEWAY_BINARY [IDLE_CONNECTIONS]")?;
    let mode = args.next();
    if mode.as_deref() == Some("deployment") {
        return deployment::run(Path::new(&executable)).await;
    }
    if mode.as_deref() == Some("evaluate") {
        return evaluation::run(Path::new(&executable)).await;
    }
    let idle = mode.as_deref().unwrap_or("0").parse()?;
    for crash in [false, true] {
        scenario(Path::new(&executable), idle, crash).await?;
    }
    Ok(())
}
