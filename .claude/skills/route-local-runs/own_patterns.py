"""A repo's own routed patterns: its consent, its worktree's ``.gate/routing.toml``.

A repo that ``remote.json``'s ``repoRouting`` consents to the kind ``patterns`` may declare
``[patterns]`` with ``windows`` and ``macos`` lists in that file. A declared list replaces
``remote.json``'s for every builder of its system, and an absent key keeps it.
"""

from __future__ import annotations

import codecs
import sys
import tomllib
from pathlib import Path
from typing import Any

# The checkout holding this skill, whose launcher asks the gate from any folder.
GATE_ROOT = Path(__file__).resolve().parents[3]
# Every kind a ``repoRouting`` entry may hold; one with anything else consents to nothing.
KINDS = frozenset(
    (
        "inputs",
        "outputs",
        "failureOutputs",
        "noOutputs",
        "carriedFolders",
        "sendBuild",
        "patterns",
        "requireSiblings",
    )
)
WINDOWS = "windows"
MACOS = "macos"


def consented(remote: object, key: str) -> bool:
    """Whether ``repoRouting`` lets the repo of this gate key declare its patterns."""
    routing = remote.get("repoRouting") if isinstance(remote, dict) else None
    if not isinstance(routing, dict):
        return False
    return any(
        name.lower() == key.lower() and names_patterns(kinds)
        for name, kinds in routing.items()
    )


def names_patterns(kinds: object) -> bool:
    """Whether an entry is a list of known kinds with ``patterns`` among them."""
    if not isinstance(kinds, list):
        return False
    known = all(isinstance(kind, str) and kind in KINDS for kind in kinds)
    return known and "patterns" in kinds


def folder_of(cwd: object) -> Path | None:
    """A run's folder when it still exists."""
    if not isinstance(cwd, str) or not cwd or not Path(cwd).is_dir():
        return None
    return Path(cwd)


def worktree_root(cwd: object) -> Path | None:
    """The nearest folder from a run's folder up that holds ``.git``, none when it is gone."""
    folder = folder_of(cwd)
    if folder is None:
        return None
    return next(
        (up for up in (folder, *folder.parents) if (up / ".git").exists()), None
    )


def read_declared(root: Path) -> dict[str, list[str]]:
    """The lists a worktree's ``.gate/routing.toml`` declares, by system.

    No file declares none. Neither does a file that cannot be read or holds a list that is
    not one of strings, which is said on stderr.
    """
    path = root / ".gate" / "routing.toml"
    try:
        # The gate skips a leading byte order mark, which tomllib refuses.
        text = path.read_bytes().removeprefix(codecs.BOM_UTF8).decode("utf-8")
        table = tomllib.loads(text).get("patterns", {})
    except FileNotFoundError:
        return {}
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        return unread(path, str(error))
    if not isinstance(table, dict):
        return unread(path, "patterns is not a table")
    declared: dict[str, list[str]] = {}
    for system in (WINDOWS, MACOS):
        if system not in table:
            continue
        values = table[system]
        if not isinstance(values, list) or not all(isinstance(v, str) for v in values):
            return unread(path, f"patterns.{system} is not a list of strings")
        declared[system] = values
    return declared


def unread(path: Path, why: str) -> dict[str, list[str]]:
    """Says why a file's lists are not used, and declares none."""
    print(f"local-runs: cannot read {path}: {why}", file=sys.stderr)
    return {}


def with_declared(
    remote: dict[str, Any], key: str, declared: dict[str, list[str]]
) -> dict[str, Any]:
    """``remote.json``'s data with each system's declared list as the repo's own."""
    builders = remote.get("builders")
    return {
        # The top-level ``repos`` is the Windows host's.
        **replaced(remote, key, declared.get(WINDOWS)),
        "builders": [
            replaced(entry, key, declared.get(system_of(entry)))
            if isinstance(entry, dict)
            else entry
            for entry in (builders if isinstance(builders, list) else [])
        ],
    }


def system_of(entry: dict[str, Any]) -> str:
    """A ``builders`` entry's system by its ``os``, Windows when it says none."""
    return MACOS if str(entry.get("os", "")).lower() == MACOS else WINDOWS


def replaced(
    table: dict[str, Any], key: str, declared: list[str] | None
) -> dict[str, Any]:
    """A table whose ``repos`` spells the repo ``key``, with the declared list when there is one.

    The one spelling keeps the declared and the kept lists one entry once merged.
    """
    repos = table.get("repos")
    others = dict(repos) if isinstance(repos, dict) else {}
    own = [others.pop(name) for name in list(others) if name.lower() == key.lower()]
    if declared is not None:
        others[key] = declared
    elif own:
        others[key] = own[0]
    return {**table, "repos": others}
