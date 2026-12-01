use std::str::FromStr;

pub type ModuleId = u16;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Tag {
    User(u16),
    Down,
}

#[derive(Clone, Copy)]
pub(crate) enum Op {
    Const(i64),
    Load,
    Store,
    Add,
    AddImmediate(i64),
    Receive(Tag),
    Request(u16, u16),
    Reply(u16),
    ReplyDown(u16),
    Send(u16),
    Emit(u16),
    SpawnWatch(ModuleId),
    Jump(usize),
    JumpZero(usize),
    Current,
    Halt,
    Fail,
}

pub struct Image {
    pub(crate) module: ModuleId,
    pub(crate) schema: u16,
    pub(crate) initial: i64,
    pub(crate) migration: Option<(u16, i64)>,
    pub(crate) on_response: Option<(usize, usize)>,
    pub(crate) ops: Box<[Op]>,
}

fn number<T: FromStr>(word: &str, line: usize) -> Result<T, String> {
    word.parse()
        .map_err(|_| format!("line {line}: invalid number {word:?}"))
}

impl Image {
    pub fn module_id(&self) -> ModuleId {
        self.module
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.lines().enumerate().filter_map(|(i, line)| {
            let code = line.split('#').next()?.trim();
            (!code.is_empty()).then(|| (i + 1, code.split_whitespace().collect::<Vec<_>>()))
        });
        let (line, header) = lines.next().ok_or("empty module")?;
        let ["module", id, schema, initial] = header.as_slice() else {
            return Err(format!("line {line}: expected module ID SCHEMA INITIAL"));
        };
        let module = number(id, line)?;
        let schema = number(schema, line)?;
        let initial = number(initial, line)?;
        let mut migration = None;
        let mut on_response = None;
        let mut ops = Vec::new();
        for (line, words) in lines {
            let op = match words.as_slice() {
                ["on_response", ok, down] if ops.is_empty() && on_response.is_none() => {
                    on_response = Some((number(ok, line)?, number(down, line)?));
                    continue;
                }
                ["migrate", from, offset] if ops.is_empty() && migration.is_none() => {
                    migration = Some((number(from, line)?, number(offset, line)?));
                    continue;
                }
                ["const", n] => Op::Const(number(n, line)?),
                ["load"] => Op::Load,
                ["store"] => Op::Store,
                ["add"] => Op::Add,
                ["addi", n] => Op::AddImmediate(number(n, line)?),
                ["recv", "down"] => Op::Receive(Tag::Down),
                ["recv", tag] => Op::Receive(Tag::User(number(tag, line)?)),
                ["send", tag] => Op::Send(number(tag, line)?),
                ["request", service, tag] => {
                    Op::Request(number(service, line)?, number(tag, line)?)
                }
                ["reply", tag] => Op::Reply(number(tag, line)?),
                ["reply_down", tag] => Op::ReplyDown(number(tag, line)?),
                ["emit", tag] => Op::Emit(number(tag, line)?),
                ["spawn_watch", id] => Op::SpawnWatch(number(id, line)?),
                ["jump", pc] => Op::Jump(number(pc, line)?),
                ["jz", pc] => Op::JumpZero(number(pc, line)?),
                ["current"] => Op::Current,
                ["halt"] => Op::Halt,
                ["fail"] => Op::Fail,
                _ => return Err(format!("line {line}: invalid instruction {words:?}")),
            };
            ops.push(op);
        }
        if !matches!(
            ops.last(),
            Some(Op::Jump(_) | Op::Current | Op::Halt | Op::Fail | Op::Request(_, _))
        ) {
            return Err("module can fall off the end".into());
        }
        for (pc, op) in ops.iter().enumerate() {
            if matches!(op, Op::Request(_, _)) && on_response.is_none() {
                return Err(format!("pc {pc}: request needs on_response handlers"));
            }
            if let Op::Jump(to) | Op::JumpZero(to) = op
                && *to >= ops.len()
            {
                return Err(format!("pc {pc}: jump target {to} is out of bounds"));
            }
        }
        if on_response.is_some_and(|(ok, down)| ok >= ops.len() || down >= ops.len()) {
            return Err("on_response target out of bounds".into());
        }
        Ok(Self {
            module,
            schema,
            initial,
            migration,
            on_response,
            ops: ops.into_boxed_slice(),
        })
    }
}
