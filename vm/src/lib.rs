mod image;

pub use image::{Image, ModuleId};
use image::{Op, Tag};
use std::collections::{HashMap, VecDeque};
use std::num::NonZeroUsize;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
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
}

struct Process {
    code: Rc<Image>,
    pc: usize,
    state: i64,
    acc: i64,
    peer: Pid,
    watcher: Option<Pid>,
    // recv has exactly one tag; a FIFO per tag avoids searching unrelated mail.
    mail: HashMap<Tag, VecDeque<Message>>,
    waiting: Option<Tag>,
}

struct Versions {
    current: Rc<Image>,
    old: Option<Rc<Image>>,
}

#[repr(i64)]
enum Reason {
    Normal = 0,
    Fail = 1,
    Overflow = 2,
    SpawnFailed = 3,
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
        let code = &self.modules.get(&id).ok_or("unknown module")?.current;
        self.last_pid = self.last_pid.checked_add(1).ok_or("PID space exhausted")?;
        let pid = Pid(self.last_pid);
        self.processes.insert(
            pid,
            Process {
                code: Rc::clone(code),
                pc: 0,
                state: code.initial,
                acc: 0,
                peer: Pid::HOST,
                watcher,
                mail: HashMap::new(),
                waiting: None,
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
            self.ready.push_back(to);
        }
        true
    }

    pub fn take_output(&mut self) -> Vec<Output> {
        std::mem::take(&mut self.output)
    }

    pub fn live_processes(&self) -> usize {
        self.processes.len()
    }

    /// Run at most one quantum, even if the program contains an infinite jump.
    pub fn dispatch(&mut self) -> Option<Slice> {
        let pid = self.ready.pop_front()?;
        for spent in 1..=self.quantum.get() {
            match self.step(pid) {
                Step::Continue => continue,
                Step::Wait => (),
                Step::Exit(reason) => {
                    let dead = self.processes.remove(&pid).unwrap();
                    if let Some(watcher) = dead.watcher {
                        self.deliver(
                            watcher,
                            Tag::Down,
                            Message {
                                from: pid,
                                value: reason as i64,
                            },
                        );
                    }
                }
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
                    self.deliver(peer, Tag::User(tag), Message { from: pid, value });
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
                let next = &self.modules[&process.code.module].current;
                if !Rc::ptr_eq(&process.code, next) {
                    let migrated = if process.code.schema == next.schema {
                        Some(process.state)
                    } else {
                        next.migration
                            .filter(|(from, _)| *from == process.code.schema)
                            .and_then(|(_, offset)| process.state.checked_add(offset))
                    };
                    if let Some(state) = migrated {
                        process.state = state;
                        process.code = Rc::clone(next);
                    }
                }
                process.pc = 0;
            }
            Op::Halt => return Step::Exit(Reason::Normal),
            Op::Fail => return Step::Exit(Reason::Fail),
        }
        Step::Continue
    }
}
