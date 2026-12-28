#!/usr/bin/env python3
"""Generate a minimal CycloneDX 1.5 SBOM from Cargo.lock."""

from __future__ import annotations

import datetime as dt
import json
import pathlib
import sys
import tomllib
import uuid


def main() -> int:
    if len(sys.argv) != 2:
        print(f"usage: {sys.argv[0]} <output.json>", file=sys.stderr)
        return 2
    root = pathlib.Path(__file__).resolve().parent.parent
    with (root / "Cargo.toml").open("rb") as cargo_file:
        cargo = tomllib.load(cargo_file)
    with (root / "Cargo.lock").open("rb") as lock_file:
        lock = tomllib.load(lock_file)
    version = cargo["workspace"]["package"]["version"]
    components = []
    for package in sorted(
        lock.get("package", []),
        key=lambda item: (item["name"].lower(), item["version"]),
    ):
        name = package["name"]
        if name in {"tgmo", "tgmo-core"}:
            continue
        source = package.get("source", "")
        if "registry+" not in source:
            continue
        components.append(
            {
                "type": "library",
                "name": name,
                "version": package["version"],
                "purl": f"pkg:cargo/{name}@{package['version']}",
            }
        )
    sbom = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "serialNumber": f"urn:uuid:{uuid.uuid4()}",
        "version": 1,
        "metadata": {
            "timestamp": dt.datetime.now(dt.timezone.utc)
            .replace(microsecond=0)
            .isoformat()
            .replace("+00:00", "Z"),
            "tools": [
                {
                    "name": "tgmo-generate-sbom",
                    "version": "1",
                }
            ],
            "component": {
                "type": "application",
                "name": "tgmo",
                "version": version,
            },
        },
        "components": components,
    }
    output = pathlib.Path(sys.argv[1])
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(sbom, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
