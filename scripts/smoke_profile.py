"""Prepare a temporary profile for smoke checks that start at the main window."""

import sys
from pathlib import Path


POLICY_REVISION = "2\n"  # kadr_engine::usage_policy::REVISION


def policy_file(env):
    root = (Path(env["HOME"]) / "Library" / "Application Support"
            if sys.platform == "darwin" else Path(env["XDG_CONFIG_HOME"]))
    return root / "kadr" / "usage-policy"


def seed_policy(env):
    path = policy_file(env)
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    path.write_text(POLICY_REVISION, encoding="ascii")
