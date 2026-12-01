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
    pub(crate) ops: Box<[Op]>,
}

fn number<T: FromStr>(word: &str, line: usize) -> Result<T, String> {
    word.parse()
        .map_err(|_| format!("line {line}: invalid number {word:?}"))
}

impl Image {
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
        let mut ops = Vec::new();
        for (line, words) in lines {
            let op = match words.as_slice() {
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
            Some(Op::Jump(_) | Op::Current | Op::Halt | Op::Fail)
        ) {
            return Err("module can fall off the end".into());
        }
        for (pc, op) in ops.iter().enumerate() {
            if let Op::Jump(to) | Op::JumpZero(to) = op
                && *to >= ops.len()
            {
                return Err(format!("pc {pc}: jump target {to} is out of bounds"));
            }
        }
        Ok(Self {
            module,
            schema,
            initial,
            migration,
            ops: ops.into_boxed_slice(),
        })
    }
}
