#!/usr/bin/env python3
"""Write the documented samples from the binary, and the flag list from --help.

A page asks for a sample by name in a cog marker. This module runs the
sample's commands and cog writes the transcript under the marker, so a page
that shows something else than the binary prints fails ``cog --check``.

Usage, from the repository root, after ``pip install cogapp`` (the ``cog``
distribution). The samples that read one field use ``jq``.

    python3 scripts/cog_samples.py           # rewrite the samples in place
    python3 scripts/cog_samples.py --check   # fail if a sample would change
"""

from __future__ import annotations

import functools
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import NamedTuple

ROOT = Path(__file__).resolve().parent.parent

# The name a reader types. The process is this checkout's release binary,
# which is the one ``cargo binstall`` installs and the one the getting-started
# page tells a reader to run.
BIN_NAME = "ljos-consensus"

# What a sample may call besides it. Nothing else is on its PATH, so a
# program installed on the host cannot change what a page shows.
TOOLS = ("bash", "cat", "jq")

# Alice ships, Bob holds: the first-minute pair. Two equal votes, so the
# settle is a tie.
PAIR = """'[{"agent":"alice","choice":"ship"},{"agent":"bob","choice":"hold"}]'"""

# Two ship, one hold: the panel the getting-started page walks through.
PANEL = (
    """'[{"agent":"alice","choice":"ship"},{"agent":"bob","choice":"ship"},"""
    """{"agent":"carol","choice":"hold"}]'"""
)

# Alice and Bob each name Carol at 1. Carol names herself at 4 and Alice
# at 1.
TRUST = (
    """'[["alice","carol",1.0],["bob","carol",1.0],"""
    """["carol","carol",4.0],["carol","alice",1.0]]'"""
)

# The how-to keeps the panel in a file, which its first task writes.
WRITE_PANEL = f"echo {PANEL} > ballots.json"
FROM_FILE = "ljos-consensus settle --ballots - < ballots.json"
ROWS = """'[["alice","carol",0.9],{"from":"carol","to":"alice","weight":0.5}]'"""


class Sample(NamedTuple):
    """The commands a page shows, those an earlier block of it showed, and
    the exit status that the shown ones have."""

    shown: tuple[str, ...]
    before: tuple[str, ...] = ()
    status: int = 0


SAMPLES = {
    "readme_first": Sample((f"ljos-consensus settle --ballots {PAIR} | jq -c",)),
    "getting_started_equal": Sample((f"ljos-consensus settle --ballots {PANEL}",)),
    "getting_started_trust": Sample(
        (f"ljos-consensus settle --ballots {PANEL} --trust {TRUST}",)
    ),
    # Below 1, each voter keeps part of the ballot they cast. One half is
    # that page's example.
    "getting_started_anchor": Sample(
        (
            f"ljos-consensus settle --ballots {PANEL} --trust {TRUST} --susceptibility 0.5",
        )
    ),
    "reference_settle_help": Sample(("ljos-consensus settle --help",)),
    "reference_refusals": Sample(
        (
            """ljos-consensus settle --ballots '[{"agent":"alice","choice":"ship"},"""
            """{"agent":"alice","choice":"hold"}]'""",
            f"ljos-consensus settle --ballots {PAIR} --trust "
            """'[["alice","bob",-1]]'""",
        ),
        status=1,
    ),
    "howto_ballots": Sample(
        (WRITE_PANEL, f"{FROM_FILE} | jq -c '{{options, shares, settled}}'")
    ),
    "howto_rows": Sample(
        (f"{FROM_FILE} --trust {ROWS} | jq -c '{{options, shares, influence}}'",),
        before=(WRITE_PANEL,),
    ),
    "howto_anchor": Sample(
        (
            f"{FROM_FILE} --trust {ROWS} --susceptibility 0.7 | jq -c '{{shares, polarization, settled}}'",
        ),
        before=(WRITE_PANEL,),
    ),
    "howto_script": Sample(
        (f"{FROM_FILE} --trust {ROWS} | jq -r '.options[.shares | index(max)]'",),
        before=(WRITE_PANEL,),
    ),
    "howto_surprising": Sample(
        (
            "ljos-consensus surprising --ballots - < ballots.json --predictions "
            """'[{"agent":"alice","expect":"ship"},{"agent":"bob","expect":"ship"},"""
            """{"agent":"carol","expect":"ship"}]' | jq -c '{options, surprise, answer}'""",
        ),
        before=(WRITE_PANEL,),
    ),
    "howto_seldon": Sample(
        (f"{FROM_FILE} --trust {ROWS} --seldon --out run/", "cat run/network.txt"),
        before=(WRITE_PANEL,),
    ),
}


@functools.cache
def binary() -> Path:
    """The release binary this checkout builds.

    ``cargo build`` does nothing when that binary is already current, and
    a stale binary would bless a sample for source that is no longer there.
    ``LJOS_CONSENSUS`` overrides the path when a caller already has the
    binary to sample.
    """
    if override := os.environ.get("LJOS_CONSENSUS"):
        path = Path(override).resolve()
    else:
        subprocess.run(
            ["cargo", "build", "--quiet", "--release", "--bin", BIN_NAME],
            cwd=ROOT,
            check=True,
        )
        path = ROOT / "target" / "release" / BIN_NAME
    if not path.is_file():
        raise SystemExit(f"{path} is not a file")
    return path


@functools.cache
def transcript(name: str) -> str:
    """The commands of one sample and what they print, from an empty directory."""
    with tempfile.TemporaryDirectory(prefix="consensus-samples-") as scratch:
        programs, here = Path(scratch, "bin"), Path(scratch, "here")
        programs.mkdir()
        here.mkdir()
        (programs / BIN_NAME).symlink_to(binary())
        for tool in TOOLS:
            if (found := shutil.which(tool)) is None:
                raise SystemExit(f"the samples need {tool}")
            (programs / tool).symlink_to(found)
        shown = ""
        sample = SAMPLES[name]
        for command in sample.before + sample.shown:
            done = subprocess.run(
                ["bash", "-o", "pipefail", "-c", command],
                cwd=here,
                # Clap colours a terminal only; the locale fixes the rest.
                env={"PATH": str(programs), "HOME": str(here), "LC_ALL": "C.UTF-8"},
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
            )
            if done.returncode != (sample.status if command in sample.shown else 0):
                raise SystemExit(f"{command!r} exited {done.returncode}\n{done.stdout}")
            if command in sample.shown:
                shown += f"$ {command}\n{done.stdout}"
    return shown


def markdown_sample(name: str) -> str:
    return f"```console\n{transcript(name)}```\n"


def org_sample(name: str) -> str:
    return f"#+begin_src console\n{transcript(name)}#+end_src\n"


def main() -> int:
    match sys.argv[1:]:
        case []:
            mode = ["-r"]
        case ["--check"]:
            mode = ["--check", "--diff"]
            mode.append("--check-fail-msg=python3 scripts/cog_samples.py")
        case _:
            raise SystemExit("usage: python3 scripts/cog_samples.py [--check]")
    # -U keeps the rewritten files on LF, which is what the check compares.
    return subprocess.call(
        [sys.executable, "-m", "cogapp", "-U", *mode, "@cogfiles.txt"], cwd=ROOT
    )


if __name__ == "__main__":
    raise SystemExit(main())
