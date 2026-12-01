//! Single-host reconciliation for connection-owned broker PIDs.
use super::{AnyError, BROKER, COUNTER_SLOT};
use actor_vm::{Image, Pid, Reason, Vm};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::ErrorKind,
    num::{NonZeroU64, NonZeroUsize},
    ops::Bound::{Excluded, Unbounded},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Template {
    digest: Rc<str>,
    reply_tag: u16,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Desired {
    generation: NonZeroU64,
    template: Template,
    batch_size: NonZeroUsize,
    canary: Option<NonZeroUsize>,
    paused: bool,
    progress_deadline_seconds: NonZeroU64,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
enum Phase {
    Progressing,
    Paused,
    Canary,
    WaitingForSessions,
    Complete,
    Failed,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    observed_generation: u64,
    phase: Phase,
    reason: Option<String>,
    stable: Template,
    previous: Option<Template>,
    target: Template,
    replicas: usize,
    updated_replicas: usize,
    revisions: BTreeMap<Rc<str>, usize>,
}

fn digest(source: &[u8]) -> String {
    use std::fmt::Write;
    let mut actual = String::with_capacity(64);
    for byte in Sha256::digest(source) {
        write!(actual, "{byte:02x}").unwrap();
    }
    actual
}

fn load(dir: &Path, template: &Template) -> Result<Rc<Image>, AnyError> {
    let hash: &str = &template.digest;
    if hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid image digest".into());
    }
    let source = fs::read(dir.join("images").join(hash))?;
    if digest(&source) != hash {
        return Err("image digest mismatch".into());
    }
    let image = Image::parse(std::str::from_utf8(&source)?)?;
    if image.module_id() != BROKER {
        return Err("Deployment requires broker module 10".into());
    }
    Ok(Rc::new(image))
}

fn settle(vm: &mut Vm) -> Result<(), AnyError> {
    for _ in 0..64 {
        if vm.dispatch().is_none() {
            return Ok(());
        }
    }
    Err("readiness: instruction budget exceeded".into())
}

// Run both public response paths against an isolated counter before touching live PIDs.
// A bounded dispatch count also rejects a candidate that never returns.
fn readiness(initial: &Rc<Image>, next: &Rc<Image>, tag: u16) -> Result<(), AnyError> {
    let mut vm = Vm::new(NonZeroUsize::new(16).unwrap());
    vm.install(Image::parse(include_str!("../programs/counter.avm"))?)?;
    let worker = vm.spawn(11)?;
    vm.bind(COUNTER_SLOT, worker);
    let idle = vm.spawn_pinned(initial.clone())?;
    if !vm.migrate_pinned(idle, next)? {
        return Err("readiness: unsupported idle migration".into());
    }
    vm.kill(idle);
    for fail in [false, true] {
        let broker = vm.spawn_pinned(initial.clone())?;
        vm.pause(worker);
        let request = vm.request(broker, 1, 7)?;
        settle(&mut vm)?;
        if vm.outstanding(worker) != 1 || !vm.migrate_pinned(broker, next)? {
            return Err("readiness: broker did not park at the expected request boundary".into());
        }
        if fail {
            vm.kill(worker);
        } else {
            vm.resume(worker);
        }
        settle(&mut vm)?;
        if vm.take_pinned_exits().iter().any(|(pid, _)| *pid == broker) {
            return Err("readiness: broker exited".into());
        }
        let responses = vm.take_responses();
        let [response] = responses.as_slice() else {
            return Err("readiness: missing or duplicate response".into());
        };
        let matches = if fail {
            response
                .result
                .is_err_and(|error| error.pid == worker && error.reason == Reason::Killed)
        } else {
            response.result == Ok(7)
        };
        if response.request != request || response.tag != tag || !matches {
            return Err("readiness: wrong reply tag, value or failure".into());
        }
    }
    Ok(())
}

pub struct Deployment {
    directory: PathBuf,
    _lock: File,
    stable: Template,
    stable_code: Rc<Image>,
    previous: Option<Template>,
    desired: Option<Desired>,
    candidate: Option<Rc<Image>>,
    members: BTreeMap<Pid, Rc<str>>,
    remaining: BTreeSet<Pid>,
    cursor: Pid,
    counts: BTreeMap<Rc<str>, usize>,
    phase: Phase,
    reason: Option<String>,
    last_progress: Instant,
    dirty: bool,
}

fn decrement(counts: &mut BTreeMap<Rc<str>, usize>, digest: &Rc<str>) {
    let count = counts.get_mut(digest).unwrap();
    *count -= 1;
    if *count == 0 {
        counts.remove(digest);
    }
}

impl Deployment {
    pub fn open(directory: PathBuf) -> Result<Self, AnyError> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(directory.join("controller.lock"))?;
        lock.try_lock()
            .map_err(|e| format!("cannot own deployment directory: {e}"))?;
        let (stable, previous, failure) = match fs::read(directory.join("status.json")) {
            Ok(bytes) => {
                let last: Status = serde_json::from_slice(&bytes)?;
                (
                    last.stable,
                    last.previous,
                    (last.phase == Phase::Failed)
                        .then_some((last.observed_generation, last.reason)),
                )
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let spec: Desired =
                    serde_json::from_slice(&fs::read(directory.join("desired.json"))?)?;
                if spec.paused || spec.canary.is_some() {
                    return Err("bootstrap requires an unpaused full deployment".into());
                }
                (spec.template, None, None)
            }
            Err(e) => return Err(e.into()),
        };
        let stable_code = load(&directory, &stable)?;
        readiness(&stable_code, &stable_code, stable.reply_tag)?;
        let mut controller = Self {
            directory,
            _lock: lock,
            stable,
            stable_code,
            previous,
            desired: None,
            candidate: None,
            members: BTreeMap::new(),
            remaining: BTreeSet::new(),
            cursor: Pid::HOST,
            counts: BTreeMap::new(),
            phase: Phase::Progressing,
            reason: None,
            last_progress: Instant::now(),
            dirty: true,
        };
        let spec: Desired =
            serde_json::from_slice(&fs::read(controller.directory.join("desired.json"))?)?;
        let generation = spec.generation.get();
        controller.observe(spec);
        if let Some((failed_generation, reason)) = failure
            && failed_generation == generation
        {
            controller.fail(reason.unwrap_or_else(|| "previous rollout failed".to_owned()));
        }
        Ok(controller)
    }

    pub fn spawn(&mut self, vm: &mut Vm) -> Result<Pid, &'static str> {
        let pid = vm.spawn_pinned(self.stable_code.clone())?;
        self.members.insert(pid, self.stable.digest.clone());
        *self.counts.entry(self.stable.digest.clone()).or_default() += 1;
        if self
            .desired
            .as_ref()
            .is_some_and(|d| d.template.digest != self.stable.digest)
        {
            self.remaining.insert(pid);
        }
        self.dirty = true;
        Ok(pid)
    }

    pub fn forget(&mut self, pid: Pid) {
        if let Some(digest) = self.members.remove(&pid) {
            decrement(&mut self.counts, &digest);
            self.remaining.remove(&pid);
            self.dirty = true;
        }
    }

    fn fail(&mut self, reason: String) {
        self.phase = Phase::Failed;
        self.reason = Some(reason);
        self.dirty = true;
    }

    pub fn broker_exited(&mut self, pid: Pid, reason: Reason) {
        if matches!(
            self.phase,
            Phase::Progressing | Phase::Canary | Phase::WaitingForSessions | Phase::Paused
        ) && self.members.get(&pid).is_some_and(|digest| {
            self.desired
                .as_ref()
                .is_some_and(|d| &d.template.digest == digest)
        }) {
            self.fail(format!(
                "candidate broker {} exited: {reason:?}",
                pid.number()
            ));
        }
    }

    fn observe(&mut self, spec: Desired) {
        self.cursor = Pid::HOST;
        self.remaining = self
            .members
            .iter()
            .filter_map(|(&pid, digest)| (*digest != spec.template.digest).then_some(pid))
            .collect();
        let candidate = load(&self.directory, &spec.template).and_then(|code| {
            readiness(&code, &code, spec.template.reply_tag)?;
            if spec.template != self.stable {
                readiness(&self.stable_code, &code, spec.template.reply_tag)?;
            }
            Ok(code)
        });
        self.desired = Some(spec);
        self.reason = None;
        self.last_progress = Instant::now();
        self.dirty = true;
        match candidate {
            Ok(code) => {
                self.candidate = Some(code);
                self.phase = Phase::Progressing;
            }
            Err(error) => {
                self.candidate = None;
                self.fail(error.to_string());
            }
        }
    }

    fn reconcile(&mut self, vm: &mut Vm) {
        let Some(code) = &self.candidate else { return };
        if matches!(self.phase, Phase::Complete | Phase::Failed) {
            return;
        }
        let spec = self.desired.as_ref().unwrap();
        let cap = spec.canary.map_or(usize::MAX, NonZeroUsize::get);
        let before = self.phase;
        let mut updated = self.counts.get(&spec.template.digest).copied().unwrap_or(0);
        if spec.paused {
            self.phase = Phase::Paused;
        } else {
            for _ in 0..spec.batch_size.get().min(self.remaining.len()) {
                if updated >= cap {
                    break;
                }
                let pid = *self
                    .remaining
                    .range((Excluded(self.cursor), Unbounded))
                    .next()
                    .or_else(|| self.remaining.first())
                    .unwrap();
                self.cursor = pid;
                match vm.migrate_pinned(pid, code) {
                    Ok(true) => {
                        self.remaining.remove(&pid);
                        let member = self.members.get_mut(&pid).unwrap();
                        decrement(&mut self.counts, member);
                        *member = spec.template.digest.clone();
                        *self.counts.entry(member.clone()).or_default() += 1;
                        updated += 1;
                        self.last_progress = Instant::now();
                        self.dirty = true;
                    }
                    Ok(false) => (),
                    Err(error) => {
                        self.fail(format!("broker {}: {error}", pid.number()));
                        return;
                    }
                }
            }
            let all = self.remaining.is_empty();
            if spec.template != self.stable && spec.canary.is_some() && (all || updated >= cap) {
                self.phase = if updated >= cap {
                    Phase::Canary
                } else {
                    Phase::WaitingForSessions
                };
                self.last_progress = Instant::now();
            } else if all {
                if spec.template != self.stable {
                    self.previous =
                        Some(std::mem::replace(&mut self.stable, spec.template.clone()));
                    self.stable_code = code.clone();
                }
                self.phase = Phase::Complete;
            } else if self.last_progress.elapsed()
                >= Duration::from_secs(spec.progress_deadline_seconds.get())
            {
                self.fail("progress deadline exceeded".into());
                return;
            } else {
                self.phase = Phase::Progressing;
            }
        }
        self.dirty |= self.phase != before;
    }

    pub fn tick(&mut self, vm: &mut Vm) -> Result<(), AnyError> {
        let spec: Desired =
            serde_json::from_slice(&fs::read(self.directory.join("desired.json"))?)?;
        if self.desired.as_ref() != Some(&spec) {
            self.observe(spec);
        }
        self.reconcile(vm);
        if self.dirty {
            let desired = self.desired.as_ref().unwrap();

            let status = Status {
                observed_generation: desired.generation.get(),
                stable: self.stable.clone(),
                previous: self.previous.clone(),
                target: desired.template.clone(),
                phase: self.phase,
                reason: self.reason.clone(),
                replicas: self.members.len(),
                updated_replicas: self
                    .counts
                    .get(&desired.template.digest)
                    .copied()
                    .unwrap_or(0),
                revisions: self.counts.clone(),
            };
            let tmp = self.directory.join("status.tmp");
            fs::write(&tmp, serde_json::to_vec_pretty(&status)?)?;
            fs::rename(tmp, self.directory.join("status.json"))?;
            self.dirty = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn successive_ticks_respect_the_batch_and_skip_disconnected_members() {
        let dir = tempfile::tempdir().unwrap();
        let images = dir.path().join("images");
        fs::create_dir(&images).unwrap();
        let apply = |source: &str, tag| {
            let hash = digest(source.as_bytes());
            fs::write(images.join(&hash), source).unwrap();
            let spec = json!({"generation":tag, "template":{"digest":hash, "replyTag":tag},
                "batchSize":2, "paused":false, "progressDeadlineSeconds":5});
            fs::write(
                dir.path().join("desired.json"),
                serde_json::to_vec(&spec).unwrap(),
            )
            .unwrap();
        };
        apply(include_str!("../programs/broker-v1.avm"), 1);
        let mut controller = Deployment::open(dir.path().into()).unwrap();
        assert!(Deployment::open(dir.path().into()).is_err());
        let mut vm = Vm::new(NonZeroUsize::new(8).unwrap());
        for _ in 0..6 {
            controller.spawn(&mut vm).unwrap();
        }
        controller.tick(&mut vm).unwrap();
        apply(include_str!("../programs/broker-v2.avm"), 2);
        for (index, updated) in [2, 4, 5].into_iter().enumerate() {
            controller.tick(&mut vm).unwrap();
            let status: Status =
                serde_json::from_slice(&fs::read(dir.path().join("status.json")).unwrap()).unwrap();
            assert_eq!(status.updated_replicas, updated);
            assert_eq!(status.phase == Phase::Complete, index == 2);
            if index == 0 {
                let pid = *controller.members.last_key_value().unwrap().0;
                controller.forget(pid);
                vm.kill(pid);
            }
        }
    }
}
