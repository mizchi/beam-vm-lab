mod deployment;
use actor_vm::{Image, Pid, Request, Response, Vm};
use deployment::Deployment;
use futures_util::{SinkExt, StreamExt};
use std::{cell::RefCell, collections::HashMap, error::Error, num::NonZeroUsize, rc::Rc};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Notify, oneshot},
    task::{LocalSet, spawn_local, yield_now},
};
use tokio_tungstenite::{
    accept_hdr_async_with_config,
    tungstenite::{Message, handshake::server, protocol::WebSocketConfig},
};

type AnyError = Box<dyn Error>;
const BROKER: u16 = 10;
const SUPERVISOR: u16 = 12;
const COUNTER_SLOT: u16 = 1;
const V2: &str = include_str!("../programs/broker-v2.avm");

struct Gateway {
    vm: Vm,
    supervisor: Pid,
    counter: Pid,
    clients: HashMap<Request, oneshot::Sender<Response>>,
    upgraded: bool,
    deployment: Option<Deployment>,
}

impl Gateway {
    fn new(spin: bool, deployment: Option<Deployment>) -> Result<Self, AnyError> {
        let mut vm = Vm::new(NonZeroUsize::new(64).unwrap());
        if deployment.is_none() {
            vm.install(Image::parse(include_str!("../programs/broker-v1.avm"))?)?;
        }
        for source in [
            include_str!("../programs/counter.avm"),
            include_str!("../programs/supervisor.avm"),
        ] {
            vm.install(Image::parse(source)?)?;
        }
        let supervisor = vm.spawn(SUPERVISOR)?;
        vm.dispatch();
        let counter = vm
            .take_output()
            .first()
            .ok_or("supervisor did not start a counter")?
            .peer;
        assert!(vm.bind(COUNTER_SLOT, counter));
        if spin {
            vm.install(Image::parse(include_str!("../../vm/programs/spinner.avm"))?)?;
            vm.spawn(3)?;
        }
        let mut host = Self {
            vm,
            supervisor,
            counter,
            clients: HashMap::new(),
            upgraded: false,
            deployment,
        };
        host.reconcile()?;
        Ok(host)
    }

    fn reconcile(&mut self) -> Result<(), AnyError> {
        if let Some(controller) = &mut self.deployment {
            controller.tick(&mut self.vm)?;
        }
        Ok(())
    }

    fn open_broker(&mut self) -> Result<Pid, &'static str> {
        match &mut self.deployment {
            Some(controller) => controller.spawn(&mut self.vm),
            None => self.vm.spawn(BROKER),
        }
    }

    fn close_broker(&mut self, pid: Pid) {
        if let Some(controller) = &mut self.deployment {
            controller.forget(pid);
        }
        self.vm.kill(pid);
    }

    // Limit each batch so the network reactor runs even with an always-ready guest.
    fn pump(&mut self) -> bool {
        let mut full_batch = true;
        for _ in 0..32 {
            if self.vm.dispatch().is_none() {
                full_batch = false;
                break;
            }
        }
        for output in self.vm.take_output() {
            if output.from == self.supervisor
                && output.tag == 1
                && self.vm.bind(COUNTER_SLOT, output.peer)
            {
                self.counter = output.peer;
            }
        }
        if let Some(controller) = &mut self.deployment {
            for (pid, reason) in self.vm.take_pinned_exits() {
                controller.broker_exited(pid, reason);
                controller.forget(pid);
            }
        }
        for response in self.vm.take_responses() {
            if let Some(client) = self.clients.remove(&response.request) {
                let _ = client.send(response);
            }
        }
        full_batch
    }

    fn upgrade(&mut self) -> Result<usize, AnyError> {
        if self.upgraded {
            return Ok(0);
        }
        self.vm.install(Image::parse(V2)?)?;
        self.upgraded = true;
        Ok(self
            .clients
            .keys()
            .filter(|request| self.vm.upgrade_pending(request.target))
            .count())
    }

    fn control(&mut self, broker: Pid, command: &str) -> Result<String, AnyError> {
        let pid = self.counter;
        Ok(match command {
            "who" => format!("broker {}", broker.number()),
            "counter" => format!("counter {}", pid.number()),
            "pending" => format!("pending {}", self.vm.outstanding(pid)),
            "hold" if self.vm.pause(pid) => format!("held {}", pid.number()),
            "release" if self.vm.resume(pid) => format!("released {}", pid.number()),
            "crash" if self.vm.kill(pid) => format!("killed {}", pid.number()),
            "upgrade" if self.deployment.is_some() => "error use deployctl apply".into(),
            "upgrade" => {
                let start = std::time::Instant::now();
                let migrated = self.upgrade()?;
                format!("upgraded {migrated} {}", start.elapsed().as_nanos())
            }
            _ => "error unknown or unavailable command".into(),
        })
    }
}

struct Session {
    broker: Pid,
    gateway: Rc<RefCell<Gateway>>,
    wake: Rc<Notify>,
}

impl Session {
    fn command(
        &self,
        text: &str,
        pending: &mut Option<oneshot::Receiver<Response>>,
    ) -> Result<Option<String>, AnyError> {
        let mut host = self.gateway.borrow_mut();
        let reply = if let Some(n) = text.strip_prefix("add ") {
            if pending.is_some() {
                return Ok(Some("busy".into()));
            }
            let Ok(delta) = n.parse::<i64>() else {
                return Ok(Some("error expected i64".into()));
            };
            let request = host.vm.request(self.broker, 1, delta)?;
            let (sender, receiver) = oneshot::channel();
            host.clients.insert(request, sender);
            *pending = Some(receiver);
            None
        } else {
            Some(host.control(self.broker, text)?)
        };
        self.wake.notify_one();
        Ok(reply)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.gateway.borrow_mut().close_broker(self.broker);
        self.wake.notify_one();
    }
}

fn format_response(response: Response) -> String {
    match response.result {
        Ok(value) => format!("ok v{} {value}", response.tag),
        Err(failure) => format!(
            "down v{} {} {:?}",
            response.tag,
            failure.pid.number(),
            failure.reason
        ),
    }
}

async fn serve(
    stream: TcpStream,
    gateway: Rc<RefCell<Gateway>>,
    wake: Rc<Notify>,
) -> Result<(), AnyError> {
    stream.set_nodelay(true)?;
    let config = WebSocketConfig::default()
        .read_buffer_size(1024)
        .write_buffer_size(0)
        .max_write_buffer_size(8192)
        .max_message_size(Some(1024))
        .max_frame_size(Some(1024));
    let mut ws = accept_hdr_async_with_config(
        stream,
        |req: &server::Request, resp: server::Response| {
            if req.headers().contains_key("origin") {
                let mut denied = server::ErrorResponse::new(Some("local CLI only".into()));
                *denied.status_mut() = 403.try_into().unwrap();
                return Err(denied);
            }
            Ok(resp)
        },
        Some(config),
    )
    .await?;
    let broker = gateway.borrow_mut().open_broker()?;
    let session = Session {
        broker,
        gateway,
        wake,
    };
    session.wake.notify_one();
    let mut pending: Option<oneshot::Receiver<Response>> = None;
    loop {
        let mut broker_dead = false;
        let text = tokio::select! {
            frame = ws.next() => match frame.transpose()? {
                Some(Message::Text(command)) => {
                    match session.command(&command, &mut pending)? {
                        Some(text) => text,
                        None => continue,
                    }
                }
                Some(Message::Close(_)) | None => { let _ = ws.flush().await; break; }
                Some(Message::Ping(_)) => { ws.flush().await?; continue; }
                Some(Message::Pong(_)) => continue,
                _ => "error expected text".into(),
            },
            response = async { pending.as_mut().unwrap().await }, if pending.is_some() => {
                pending = None;
                let response = response?;
                broker_dead = response.result.is_err_and(|e| e.pid == broker);
                format_response(response)
            }
        };
        ws.send(Message::text(text)).await?;
        if broker_dead {
            ws.close(None).await?;
            break;
        }
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), AnyError> {
    let mut args = std::env::args().skip(1);
    let port: u16 = args.next().as_deref().unwrap_or("8080").parse()?;
    let mut spin = false;
    let mut directory = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--spin" => spin = true,
            "--deployment-dir" if directory.is_none() => {
                directory = Some(std::path::PathBuf::from(
                    args.next().ok_or("expected deployment directory")?,
                ));
            }
            _ => return Err("expected [PORT] [--spin] [--deployment-dir DIR]".into()),
        }
    }
    let managed = directory.is_some();
    let host = Rc::new(RefCell::new(Gateway::new(
        spin,
        directory.map(Deployment::open).transpose()?,
    )?));
    let wake = Rc::new(Notify::new());
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    println!("ws://{}", listener.local_addr()?);
    LocalSet::new()
        .run_until(async {
            if managed {
                let controller = host.clone();
                spawn_local(async move {
                    let mut tick = tokio::time::interval(std::time::Duration::from_millis(100));
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    loop {
                        tick.tick().await;
                        if let Err(error) = controller.borrow_mut().reconcile() {
                            eprintln!("deployment: {error}");
                        }
                    }
                });
            }
            let vm = host.clone();
            let notified = wake.clone();
            spawn_local(async move {
                loop {
                    if vm.borrow_mut().pump() {
                        yield_now().await;
                    } else {
                        notified.notified().await;
                    }
                }
            });
            loop {
                let (stream, _) = match listener.accept().await {
                    Ok(connection) => connection,
                    Err(error) => break Err(error.into()),
                };
                let host = host.clone();
                let wake = wake.clone();
                spawn_local(async move {
                    if let Err(err) = serve(stream, host, wake).await {
                        eprintln!("connection: {err}");
                    }
                });
            }
        })
        .await
}
