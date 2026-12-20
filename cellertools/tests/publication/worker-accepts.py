#!/usr/bin/env python3
"""Proof that the worker accepts a request: load the worker by path, point its
STORE_ROOT at the given store root, and call validate_descriptor.

Usage: python3 -I worker-accepts.py <worker.py> <request.json> <store-root>

The golden requests name the fictional /nix/store/...-targets.json file. The
worker resolves targetsFile beneath its store root, which here is a fixture
temp directory, so this script makes a copy of the request whose targetsFile
names the fixture file under the given store root (creating that file), with
the requestId recomputed over the new body, the copy named after the new id
and mode 0444, exactly as a queue entry would look. Exit 0 when the worker
accepts, 1 when it refuses (the refusal is printed on stderr).
"""

import hashlib
import importlib.util
import json
import os
import stat
import sys
import tempfile
from pathlib import Path


def load_worker(path):
    spec = importlib.util.spec_from_file_location("nixdeploy_publisher", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main():
    if len(sys.argv) != 4:
        print("usage: worker-accepts.py <worker.py> <request.json> <store-root>", file=sys.stderr)
        return 2
    worker_path, request_path, store_root = sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3])
    os.environ["NIXDEPLOY_STORE_ROOT"] = str(store_root)
    worker = load_worker(worker_path)

    value = json.loads(request_path.read_bytes())
    targets_name = Path(value["targetsFile"]).name
    targets_file = store_root / targets_name
    targets_file.parent.mkdir(parents=True, exist_ok=True)
    targets_file.write_bytes(b"{}\n")
    value["targetsFile"] = str(targets_file)
    value["requestId"] = "request-" + hashlib.sha256(worker.canonical_request(value)).hexdigest()

    with tempfile.TemporaryDirectory() as tmp:
        copy = Path(tmp) / (value["requestId"] + ".json")
        copy.write_bytes(json.dumps(value, indent=2, sort_keys=True).encode() + b"\n")
        os.chmod(copy, 0o444)
        try:
            read = worker.read_immutable_descriptor(copy)
            worker.validate_descriptor(copy, read)
        except worker.PublisherError as exc:
            print(f"worker-accepts: refused: {exc}", file=sys.stderr)
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
