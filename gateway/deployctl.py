#!/usr/bin/env python3
"""Apply a broker Deployment to a local controller directory (Python 3, POSIX)."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import time


def read(path):
    return json.loads(path.read_bytes())


def atomic_write(path, data):
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        try:
            tmp.write(data)
            tmp.flush()
            os.fsync(tmp.fileno())
            os.replace(tmp.name, path)
        finally:
            Path(tmp.name).unlink(missing_ok=True)


def integer(value, low, high):
    if type(value) is not int or not low <= value <= high:
        raise ValueError(f"expected integer between {low} and {high}, got {value!r}")
    return value


def manifest(path, directory):
    doc = read(path)
    if (doc["apiVersion"], doc["kind"], doc["metadata"]["name"]) != (
            "beam-vm-lab/v1alpha1", "Deployment", "broker"):
        raise ValueError("expected a beam-vm-lab/v1alpha1 Deployment named broker")
    spec = doc["spec"]
    extra = spec.keys() - {"image", "sha256", "replyTag", "batchSize", "canary", "progressDeadlineSeconds"}
    if extra:
        raise ValueError(f"unknown spec fields: {sorted(extra)}")
    data = (path.parent / spec["image"]).read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    if spec.get("sha256", digest) != digest:
        raise ValueError("manifest sha256 does not match image")
    desired = {
        "template": {"digest": digest, "replyTag": integer(spec["replyTag"], 0, 65535)},
        "batchSize": integer(spec.get("batchSize", 16), 1, 2**32 - 1),
        "canary": None if spec.get("canary") is None else integer(spec["canary"], 1, 2**32 - 1),
        "progressDeadlineSeconds": integer(spec.get("progressDeadlineSeconds", 10), 1, 2**32 - 1),
        "paused": False,
    }
    images = directory / "images"
    images.mkdir(exist_ok=True)
    artifact = images / digest
    if not artifact.exists():
        atomic_write(artifact, data)
    elif artifact.read_bytes() != data:
        raise ValueError("stored artifact does not match its digest")
    return desired


def status(directory, wait):
    deadline = time.monotonic() + wait
    while True:
        desired = read(directory / "desired.json")
        try:
            observed = read(directory / "status.json")
        except FileNotFoundError:
            observed = {}
        current = observed.get("observedGeneration") == desired["generation"]
        if (current and observed["phase"] not in ("Progressing", "WaitingForSessions")) or not wait:
            print(json.dumps({"desiredGeneration": desired["generation"], **observed}, indent=2))
            return int(current and observed["phase"] == "Failed")
        if time.monotonic() >= deadline:
            raise ValueError("timed out waiting for the controller")
        time.sleep(0.05)


def run(args):
    directory = args.dir
    if args.command == "status":
        return status(directory, args.wait)
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    desired_path = directory / "desired.json"
    with (directory / "writer.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        old = read(desired_path) if desired_path.exists() else {}
        spec = {k: v for k, v in old.items() if k != "generation"}
        if args.command == "apply":
            spec = manifest(args.manifest, directory)
        elif not old:
            raise ValueError("apply an initial Deployment first")
        elif args.command == "undo":
            observed = read(directory / "status.json")
            if observed["observedGeneration"] != old["generation"]:
                raise ValueError("controller has not observed the current generation yet")
            completed = observed["stable"] == old["template"] and observed["phase"] == "Complete"
            target = observed["previous"] if completed else observed["stable"]
            if not target:
                raise ValueError("no previous stable revision")
            spec.update(template=target, canary=None, paused=False)
        elif args.command == "promote" and spec["canary"] is not None:
            observed = read(directory / "status.json")
            if observed["observedGeneration"] != old["generation"] or observed["phase"] != "Canary":
                raise ValueError("wait for this generation's canary before promotion")
            spec.update(canary=None, paused=False)
        elif args.command in ("pause", "resume"):
            spec["paused"] = args.command == "pause"
        generation = old.get("generation", 0)
        if old != dict(spec, generation=generation) or args.command == "retry":
            generation += 1
            atomic_write(desired_path, json.dumps(dict(spec, generation=generation), indent=2).encode())
        print(f"generation={generation} sha256={spec['template']['digest']}")
    return 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dir", required=True, type=Path)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("apply").add_argument("manifest", type=Path)
    commands.add_parser("status").add_argument("--wait", type=float, default=0, metavar="SECONDS")
    for action in ("pause", "resume", "promote", "undo", "retry"):
        commands.add_parser(action)
    try:
        sys.exit(run(parser.parse_args()))
    except (OSError, ValueError, KeyError, TypeError) as err:
        sys.exit(f"deployctl: {err}")
