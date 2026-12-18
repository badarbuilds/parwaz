#!/usr/bin/env python3
"""Assert one Parwaz version everywhere (Phase 0: 0.1.0).

Checks, relative to the app/ root (this file's parent's parent):
  - Cargo.toml            [workspace.package] version (fallback [package])
  - src-tauri/tauri.conf.json  top-level "version"
  - brain/pyproject.toml  [project] version

Stdlib only (tomllib, Python 3.11+). Exit 0 = consistent, 1 = mismatch/missing.
Adapted from the base repo's tests/test_version.py idea (one version tied
across manifests), narrowed to the three Parwaz manifests.
"""

from __future__ import annotations

import json
import sys
import tomllib
from pathlib import Path

EXPECTED = "0.1.0"
ROOT = Path(__file__).resolve().parent.parent


def cargo_version() -> str:
    data = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    version = (
        data.get("workspace", {}).get("package", {}).get("version")
        or data.get("package", {}).get("version")
    )
    if not version:
        raise SystemExit("Cargo.toml: no [workspace.package] or [package] version")
    return str(version)


def tauri_version() -> str:
    data = json.loads((ROOT / "src-tauri" / "tauri.conf.json").read_text(encoding="utf-8"))
    version = data.get("version")
    if not version:
        raise SystemExit('src-tauri/tauri.conf.json: no top-level "version"')
    return str(version)


def brain_version() -> str:
    data = tomllib.loads((ROOT / "brain" / "pyproject.toml").read_text(encoding="utf-8"))
    version = data.get("project", {}).get("version")
    if not version:
        raise SystemExit("brain/pyproject.toml: no [project] version")
    return str(version)


def main() -> int:
    found = {
        "Cargo.toml": cargo_version(),
        "src-tauri/tauri.conf.json": tauri_version(),
        "brain/pyproject.toml": brain_version(),
    }
    for name, version in found.items():
        print(f"{name}: {version}")
    bad = {n: v for n, v in found.items() if v != EXPECTED}
    if bad:
        print(f"FAIL: expected {EXPECTED} everywhere, mismatches: {bad}", file=sys.stderr)
        return 1
    print(f"version check: PASS ({EXPECTED})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
