use super::{Message, Pid, Reason, Step, Tag, Vm};
use std::collections::HashMap;

/// A single call to one incarnation of an actor.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Request {
    id: u64,
    pub target: Pid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub pid: Pid,
    pub reason: Reason,
}

#[derive(Clone, Copy, Debug)]
pub struct Response {
    pub request: Request,
    pub tag: u16,
    pub result: Result<i64, Failure>,
}

impl Vm {
    pub fn outstanding(&self, target: Pid) -> usize {
        self.callers.get(&target).map_or(0, HashMap::len)
    }

    fn new_request(&mut self, target: Pid) -> Result<Request, &'static str> {
        self.last_request = self
            .last_request
            .checked_add(1)
            .ok_or("request IDs exhausted")?;
        Ok(Request {
            id: self.last_request,
            target,
        })
    }

    fn submit(&mut self, request: Request, from: Pid, tag: u16, value: i64) {
        self.callers
            .entry(request.target)
            .or_default()
            .insert(request.id, from);
        if !self.deliver(
            request.target,
            Tag::User(tag),
            Message {
                from,
                value,
                request: Some(request),
            },
        ) {
            self.finish_request(
                request,
                0,
                Err(Failure {
                    pid: request.target,
                    reason: Reason::NoProcess,
                }),
            );
        }
    }

    pub fn request(&mut self, target: Pid, tag: u16, value: i64) -> Result<Request, &'static str> {
        let request = self.new_request(target)?;
        self.submit(request, Pid::HOST, tag, value);
        Ok(request)
    }

    pub fn take_responses(&mut self) -> Vec<Response> {
        std::mem::take(&mut self.responses)
    }

    fn remove_request(&mut self, request: Request) -> Option<Pid> {
        let entries = self.callers.get_mut(&request.target)?;
        let caller = entries.remove(&request.id);
        if entries.is_empty() {
            self.callers.remove(&request.target);
        }
        caller
    }

    pub(super) fn finish_request(
        &mut self,
        request: Request,
        tag: u16,
        result: Result<i64, Failure>,
    ) {
        if let Some(caller) = self.remove_request(request) {
            self.notify_caller(
                caller,
                Response {
                    request,
                    tag,
                    result,
                },
            );
        }
    }

    fn notify_caller(&mut self, caller: Pid, response: Response) {
        if caller == Pid::HOST {
            self.responses.push(response);
            return;
        }
        let Some(process) = self.processes.get_mut(&caller) else {
            return;
        };
        if process.pending != Some(response.request) {
            return;
        }
        process.pending = None;
        let (ok, down) = process.code.on_response.expect("validated request handler");
        process.failure = response.result.err();
        match response.result {
            Ok(value) => {
                process.acc = value;
                process.pc = ok;
            }
            Err(failure) => {
                process.acc = failure.reason as i64;
                process.pc = down;
            }
        }
        if !process.paused {
            self.ready.push_back(caller);
        }
    }

    /// Switch at a declared response boundary. A rejected migration leaves both handles intact.
    pub fn upgrade_pending(&mut self, pid: Pid) -> bool {
        let Some(process) = self.processes.get_mut(&pid) else {
            return false;
        };
        if process.pinned {
            return false;
        }
        let latest = &self.modules[&process.code.module].current;
        process.pending.is_some() && latest.on_response.is_some() && process.adopt(latest)
    }

    pub(super) fn request_from(&mut self, pid: Pid, slot: u16, tag: u16, value: i64) -> Step {
        let Some(&target) = self.services.get(&slot) else {
            return Step::Exit(Reason::NoProcess);
        };

        let Ok(request) = self.new_request(target) else {
            return Step::Exit(Reason::Fail);
        };
        self.processes.get_mut(&pid).unwrap().pending = Some(request);
        self.upgrade_pending(pid);
        self.submit(request, pid, tag, value);
        Step::Wait
    }

    pub(super) fn fail_calls(&mut self, pid: Pid, pending: Option<Request>, reason: Reason) {
        if let Some(request) = pending {
            self.remove_request(request);
        }
        if let Some(callers) = self.callers.remove(&pid) {
            for (id, caller) in callers {
                let request = Request { id, target: pid };
                self.notify_caller(
                    caller,
                    Response {
                        request,
                        tag: 0,
                        result: Err(Failure { pid, reason }),
                    },
                );
            }
        }
    }
}
