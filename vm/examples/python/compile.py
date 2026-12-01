"""Lower a one-variable actor language written in Python syntax to VM instructions."""

import argparse
import ast
from pathlib import Path


def is_state(node):
    return isinstance(node, ast.Name) and node.id == "state"


def is_call(node, name, arity):
    return (isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
            and node.func.id == name and len(node.args) == arity and not node.keywords)


def literal(node, maximum):
    if isinstance(node, ast.Constant) and type(node.value) is int and 0 <= node.value <= maximum:
        return node.value
    raise ValueError(f"line {node.lineno}: expected an integer literal in 0..{maximum}")


def lower(statements, ops):
    for s in statements:
        if isinstance(s, ast.Assign) and len(s.targets) == 1 and is_state(s.targets[0]):
            if is_call(s.value, "receive", 1):
                ops.append(f"recv {literal(s.value.args[0], 65535)}")
            else:
                ops.append(f"const {literal(s.value, 2**63 - 1)}")
            ops.append("store")
        elif isinstance(s, ast.AugAssign) and is_state(s.target) and isinstance(s.op, (ast.Add, ast.Sub)):
            n = literal(s.value, 2**63 - 1)
            ops.extend(["load", f"addi {-n if isinstance(s.op, ast.Sub) else n}", "store"])
        elif isinstance(s, ast.Expr) and is_call(s.value, "reply", 2) and is_state(s.value.args[1]):
            ops.extend(["load", f"send {literal(s.value.args[0], 65535)}"])
        elif isinstance(s, ast.While) and is_state(s.test) and not s.orelse:
            head = len(ops)
            ops.extend(["load", "jz <end>"])
            lower(s.body, ops)
            ops.append(f"jump {head}")
            ops[head + 1] = f"jz {len(ops)}"
        else:
            raise ValueError(f"line {s.lineno}: unsupported statement")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("module", type=int)
    parser.add_argument("source", type=Path)
    args = parser.parse_args()
    if not 0 <= args.module <= 65535:
        parser.error("module ID must be in 0..65535")
    try:
        body = ast.parse(args.source.read_text(), filename=str(args.source)).body
        ops = []
        lower(body, ops)
    except (ValueError, SyntaxError, OSError) as error:
        parser.exit(1, f"{error}\n")
    print(f"module {args.module} 1 0", *ops, "current", sep="\n")


if __name__ == "__main__":
    main()
