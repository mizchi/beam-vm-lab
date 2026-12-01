mod call;
mod image;

pub use call::{Failure, Request, Response};

pub use image::{Image, ModuleId};
use image::{Op, Tag};
use std::collections::{HashMap, VecDeque};
use std::num::NonZeroUsize;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialOrd, PartialEq)]
pub struct Pid(u32);

impl Pid {
    pub const HOST: Self = Self(0);

    pub fn number(self) -> u32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Output {
    pub from: Pid,
    pub peer: Pid,
    pub tag: u16,
    pub value: i64,
}

#[derive(Debug)]
pub struct Slice {
    pub pid: Pid,
    pub instructions: usize,
}

#[derive(Clone, Copy)]
struct Message {
    from: Pid,
    value: i64,
    request: Option<Request>,
}

struct Process {
    code: Rc<Image>,
    pinned: bool,
    pc: usize,
    state: i64,
    acc: i64,
    peer: Pid,
    watcher: Option<Pid>,
    // recv has exactly one tag; a FIFO per tag avoids searching unrelated mail.
    mail: HashMap<Tag, VecDeque<Message>>,
    waiting: Option<Tag>,
    incoming: Option<Request>,
    pending: Option<Request>,
    failure: Option<Failure>,
    paused: bool,
}

struct Versions {
    current: Rc<Image>,
    old: Option<Rc<Image>>,
}

#[repr(i64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Normal = 0,
    Fail = 1,
    Overflow = 2,
    SpawnFailed = 3,
    Killed = 4,
    NoProcess = 5,
}

enum Step {
    Continue,
    Wait,
    Exit(Reason),
}

pub struct Vm {
    quantum: NonZeroUsize,
    modules: HashMap<ModuleId, Versions>,
    processes: HashMap<Pid, Process>,
    ready: VecDeque<Pid>,
    last_pid: u32,
    output: Vec<Output>,
    services: HashMap<u16, Pid>,
    // Only actors with outstanding calls have an entry. Target exit visits its own callers.
    callers: HashMap<Pid, HashMap<u64, Pid>>,
    last_request: u64,
    responses: Vec<Response>,
    pinned_exits: Vec<(Pid, Reason)>,
}

impl Vm {
    pub fn new(quantum: NonZeroUsize) -> Self {
        Self {
            quantum,
            modules: HashMap::new(),
            processes: HashMap::new(),
            ready: VecDeque::new(),
            last_pid: 0,
            output: Vec::new(),
            services: HashMap::new(),
            callers: HashMap::new(),
            last_request: 0,
            responses: Vec::new(),
            pinned_exits: Vec::new(),
        }
    }

    pub fn install(&mut self, image: Image) -> Result<(), &'static str> {
        let id = image.module;
        let new = Rc::new(image);
        if let Some(versions) = self.modules.get_mut(&id) {
            if versions
                .old
                .as_ref()
                .is_some_and(|old| Rc::strong_count(old) > 1)
            {
                return Err("old code is still running");
            }
            versions.old = Some(std::mem::replace(&mut versions.current, new));
        } else {
            self.modules.insert(
                id,
                Versions {
                    current: new,
                    old: None,
                },
            );
        }
        Ok(())
    }

    pub fn soft_purge(&mut self, id: ModuleId) -> bool {
        let Some(v) = self.modules.get_mut(&id) else {
            return true;
        };
        if v.old.as_ref().is_some_and(|old| Rc::strong_count(old) > 1) {
            return false;
        }
        v.old = None;
        true
    }

    /// Withdraw the current image if no live process is using it.
    pub fn revert_if_unused(&mut self, id: ModuleId) -> bool {
        let Some(versions) = self.modules.get_mut(&id) else {
            return false;
        };
        if Rc::strong_count(&versions.current) != 1 {
            return false;
        }
        let Some(previous) = versions.old.take() else {
            return false;
        };
        versions.current = previous;
        true
    }

    pub fn spawn(&mut self, id: ModuleId) -> Result<Pid, &'static str> {
        self.spawn_with_watcher(id, None)
    }

    fn spawn_with_watcher(
        &mut self,
        id: ModuleId,
        watcher: Option<Pid>,
    ) -> Result<Pid, &'static str> {
        let code = self
            .modules
            .get(&id)
            .ok_or("unknown module")?
            .current
            .clone();
        self.spawn_image(code, watcher, false)
    }

    /// The release controller alone selects the code generation for this actor.
    pub fn spawn_pinned(&mut self, code: Rc<Image>) -> Result<Pid, &'static str> {
        self.spawn_image(code, None, true)
    }

    fn spawn_image(
        &mut self,
        code: Rc<Image>,
        watcher: Option<Pid>,
        pinned: bool,
    ) -> Result<Pid, &'static str> {
        self.last_pid = self.last_pid.checked_add(1).ok_or("PID space exhausted")?;
        let pid = Pid(self.last_pid);
        self.processes.insert(
            pid,
            Process {
                pinned,
                pc: 0,
                state: code.initial,
                code,
                acc: 0,
                peer: Pid::HOST,
                watcher,
                mail: HashMap::new(),
                waiting: None,
                incoming: None,
                pending: None,
                failure: None,
                paused: false,
            },
        );
        self.ready.push_back(pid);
        Ok(pid)
    }

    pub fn send(&mut self, to: Pid, tag: u16, value: i64) -> bool {
        self.deliver(
            to,
            Tag::User(tag),
            Message {
                from: Pid::HOST,
                value,
                request: None,
            },
        )
    }

    fn deliver(&mut self, to: Pid, tag: Tag, message: Message) -> bool {
        let Some(process) = self.processes.get_mut(&to) else {
            return false;
        };
        process.mail.entry(tag).or_default().push_back(message);
        if process.waiting == Some(tag) {
            process.waiting = None;
            if !process.paused {
                self.ready.push_back(to);
            }
        }
        true
    }

    pub fn take_output(&mut self) -> Vec<Output> {
        std::mem::take(&mut self.output)
    }

    pub fn live_processes(&self) -> usize {
        self.processes.len()
    }

    pub fn bind(&mut self, slot: u16, pid: Pid) -> bool {
        if !self.processes.contains_key(&pid) {
            return false;
        }
        self.services.insert(slot, pid);
        true
    }

    /// An idle actor can restart at a matching entry receive. A pending call
    /// resumes at the new response handler; its request ID and reply address survive.
    pub fn migrate_pinned(&mut self, pid: Pid, next: &Rc<Image>) -> Result<bool, &'static str> {
        let process = self.processes.get_mut(&pid).ok_or("actor exited")?;
        if !process.pinned || process.code.module != next.module {
            return Err("module or deployment ownership mismatch");
        }
        if process.pending.is_some() {
            if next.on_response.is_none() {
                return Err("missing response handlers");
            }
        } else if process.pc == 0 && process.incoming.is_none() {
            if !matches!((process.code.ops.first(), next.ops.first()),
                (Some(Op::Receive(a)), Some(Op::Receive(b))) if a == b)
            {
                return Err("incompatible entry receive");
            }
        } else {
            return Ok(false); // A later scheduler slice can reach a migration boundary.
        }
        if !process.adopt(next) {
            return Err("state migration rejected");
        }
        Ok(true)
    }

    pub fn pause(&mut self, pid: Pid) -> bool {
        let Some(process) = self.processes.get_mut(&pid) else {
            return false;
        };
        process.paused = true;
        self.ready.retain(|ready| *ready != pid);
        true
    }

    pub fn resume(&mut self, pid: Pid) -> bool {
        let Some(process) = self.processes.get_mut(&pid) else {
            return false;
        };
        if process.paused && process.waiting.is_none() && process.pending.is_none() {
            self.ready.push_back(pid);
        }
        process.paused = false;
        true
    }

    pub fn kill(&mut self, pid: Pid) -> bool {
        if !self.processes.contains_key(&pid) {
            return false;
        }
        self.ready.retain(|ready| *ready != pid);
        self.exit(pid, Reason::Killed);
        true
    }

    pub fn take_pinned_exits(&mut self) -> Vec<(Pid, Reason)> {
        std::mem::take(&mut self.pinned_exits)
    }

    fn exit(&mut self, pid: Pid, reason: Reason) {
        let dead = self.processes.remove(&pid).unwrap();
        if dead.pinned {
            self.pinned_exits.push((pid, reason));
        }
        self.fail_calls(pid, dead.pending, reason);
        if let Some(watcher) = dead.watcher {
            self.deliver(
                watcher,
                Tag::Down,
                Message {
                    from: pid,
                    value: reason as i64,
                    request: None,
                },
            );
        }
    }

    /// Run at most one quantum, even if the program contains an infinite jump.
    pub fn dispatch(&mut self) -> Option<Slice> {
        let pid = self.ready.pop_front()?;
        for spent in 1..=self.quantum.get() {
            match self.step(pid) {
                Step::Continue => continue,
                Step::Wait => (),
                Step::Exit(reason) => self.exit(pid, reason),
            }
            return Some(Slice {
                pid,
                instructions: spent,
            });
        }
        self.ready.push_back(pid);
        Some(Slice {
            pid,
            instructions: self.quantum.get(),
        })
    }

    fn step(&mut self, pid: Pid) -> Step {
        let process = self.processes.get_mut(&pid).unwrap();
        let op = process.code.ops[process.pc];
        process.pc += 1;
        match op {
            Op::Const(n) => process.acc = n,
            Op::Load => process.acc = process.state,
            Op::Store => process.state = process.acc,
            Op::Add => {
                let Some(sum) = process.state.checked_add(process.acc) else {
                    return Step::Exit(Reason::Overflow);
                };
                process.state = sum;
                process.acc = sum;
            }
            Op::AddImmediate(n) => {
                let Some(sum) = process.acc.checked_add(n) else {
                    return Step::Exit(Reason::Overflow);
                };
                process.acc = sum;
            }
            Op::Receive(tag) => {
                let message = process.mail.get_mut(&tag).and_then(VecDeque::pop_front);
                let Some(message) = message else {
                    process.pc -= 1;
                    process.waiting = Some(tag);
                    return Step::Wait;
                };
                process.acc = message.value;
                process.peer = message.from;
                if let Some(request) = message.request {
                    if process.incoming.is_some() {
                        return Step::Exit(Reason::Fail);
                    }
                    process.incoming = Some(request);
                    process.failure = None;
                }
            }
            Op::Request(slot, tag) => {
                let value = process.acc;
                return self.request_from(pid, slot, tag, value);
            }
            Op::Reply(tag) | Op::ReplyDown(tag) => {
                let Some(request) = process.incoming.take() else {
                    return Step::Exit(Reason::Fail);
                };
                let result = if matches!(op, Op::ReplyDown(_)) {
                    let Some(failure) = process.failure.take() else {
                        return Step::Exit(Reason::Fail);
                    };
                    Err(failure)
                } else {
                    Ok(process.acc)
                };
                self.finish_request(request, tag, result);
            }
            Op::Send(tag) => {
                let peer = process.peer;
                let value = process.acc;
                if peer == Pid::HOST {
                    self.output.push(Output {
                        from: pid,
                        peer,
                        tag,
                        value,
                    });
                } else {
                    self.deliver(
                        peer,
                        Tag::User(tag),
                        Message {
                            from: pid,
                            value,
                            request: None,
                        },
                    );
                }
            }
            Op::Emit(tag) => {
                self.output.push(Output {
                    from: pid,
                    peer: process.peer,
                    tag,
                    value: process.acc,
                });
            }
            Op::SpawnWatch(id) => {
                let Ok(child) = self.spawn_with_watcher(id, Some(pid)) else {
                    return Step::Exit(Reason::SpawnFailed);
                };
                let parent = self.processes.get_mut(&pid).unwrap();
                parent.peer = child;
                parent.acc = i64::from(child.0);
            }
            Op::Jump(pc) => process.pc = pc,
            Op::JumpZero(pc) => {
                if process.acc == 0 {
                    process.pc = pc;
                }
            }
            Op::Current => {
                if !process.pinned {
                    let next = &self.modules[&process.code.module].current;
                    process.adopt(next);
                }
                process.pc = 0;
            }
            Op::Halt => return Step::Exit(Reason::Normal),
            Op::Fail => return Step::Exit(Reason::Fail),
        }
        Step::Continue
    }
}

impl Process {
    fn adopt(&mut self, next: &Rc<Image>) -> bool {
        if Rc::ptr_eq(&self.code, next) {
            return true;
        }
        let state = if self.code.schema == next.schema {
            Some(self.state)
        } else {
            next.migration
                .filter(|(from, _)| *from == self.code.schema)
                .and_then(|(_, offset)| self.state.checked_add(offset))
        };
        let Some(state) = state else { return false };
        self.state = state;
        self.code = Rc::clone(next);
        true
    }
}
