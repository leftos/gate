"""Tests of the local-run watcher: shapes, what counts, the report, the gate's match, mark and watch."""

import gzip
import io
import itertools
import json
import subprocess
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import ClassVar
from unittest import mock

import watch_local
from watch_local import census, own_patterns

WT = r"X:\dev\rustling-tulip.wt\rt-763"
OTHER_WT = r"X:\dev\rustling-tulip.wt\rt-764"
OTHER_REPO = r"X:\dev\other-repo.wt\ot-1"
START = datetime(2026, 11, 2, 12, tzinfo=UTC)
UNSET = object()
SEQUENCE = itertools.count()


def stamp(moment: datetime) -> str:
    return moment.strftime("%Y-%m-%dT%H:%M:%S.0000000Z")


def release(
    pid: int,
    at: datetime,
    command: str = "cargo build --workspace",
    cwd: str = WT,
    wall: float = 120.0,
    sent_words: str | None = None,
    **fields: object,
) -> dict[str, object]:
    event: dict[str, object] = {
        "v": 1,
        "time": stamp(at),
        "event": "release",
        "pid": pid,
        # A run identity of its own, so two events in one test are never the census's duplicate.
        "processStart": stamp(
            at - timedelta(minutes=2) - timedelta(seconds=next(SEQUENCE))
        ),
        "kind": "heavy",
        "cwd": cwd,
        "command": command,
        "wallSeconds": wall,
    }
    if sent_words is not None:
        event["sentWords"] = sent_words
    event.update(fields)
    return event


def refused(
    pid: int,
    at: datetime,
    option: str | None = "--os windows",
    token: str | None = "no pattern",
    command: str = "cargo build --workspace",
    **fields: object,
) -> dict[str, object]:
    """A ``refused`` line of a gate that ended before it queued."""
    event: dict[str, object] = {
        "v": 1,
        "time": stamp(at),
        "event": "refused",
        "pid": pid,
        "processStart": stamp(at - timedelta(seconds=1)),
        "kind": "heavy",
        "cwd": WT,
        "command": command,
        "why": f"{option} cannot route this run",
    }
    if option is not None:
        event["option"] = option
    if token is not None:
        event["notRouted"] = token
    event.update(fields)
    return event


def covered_line(parent_pid: int, at: datetime, routable: str) -> dict[str, object]:
    """A ``covered`` line of a light gate under ``parent_pid`` naming the routing pattern ``routable``."""
    return {
        "v": 1,
        "time": stamp(at),
        "event": "covered",
        "pid": 9000 + next(SEQUENCE),
        "processStart": stamp(at - timedelta(seconds=1)),
        "kind": "light",
        "cwd": WT,
        "command": routable,
        "parentPid": parent_pid,
        "routable": routable,
    }


class Clock:
    """A clock whose sleep advances its own time."""

    def __init__(self, start: datetime) -> None:
        self.moment = start

    def __call__(self) -> datetime:
        return self.moment

    def sleep(self, seconds: float) -> None:
        self.moment += timedelta(seconds=seconds)


class Broken:
    """A stream whose every write fails."""

    def write(self, text: str) -> int:
        raise OSError("broken stdout")

    def flush(self) -> None:
        pass


class Case(unittest.TestCase):
    """A journal folder, a ``remote.json`` and a state file under one temporary folder."""

    def setUp(self) -> None:
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        root = Path(self.folder.name)
        self.journal = root / "journal"
        self.journal.mkdir()
        self.remote = root / "remote.json"
        self.state = root / "state.json"
        self.write_remote({})

    def options(self, **changes: object) -> watch_local.Options:
        base: dict[str, object] = {
            "journal": self.journal,
            "remote": self.remote,
            "state": self.state,
        }
        base.update(changes)
        return watch_local.Options(**base)

    def write_events(
        self, *events: dict[str, object], name: str = "events.jsonl"
    ) -> None:
        text = "".join(json.dumps(event) + "\n" for event in events)
        (self.journal / name).write_text(text, encoding="utf-8", newline="\n")

    def write_remote(self, repos: dict[str, list[str]]) -> None:
        self.write_remote_data({"repos": repos})

    def write_remote_data(self, data: dict[str, object]) -> None:
        self.remote.write_text(json.dumps(data), encoding="utf-8", newline="\n")

    def write_state(self, state: dict[str, object]) -> None:
        self.state.write_text(json.dumps(state), encoding="utf-8", newline="\n")

    def scan(
        self,
        since: object = UNSET,
        now: datetime = START + timedelta(hours=1),
        **changes: object,
    ) -> tuple[int, str]:
        out = io.StringIO()
        with redirect_stdout(out):
            status = watch_local.scan(
                self.options(**changes),
                None if since is UNSET else since,
                now,
            )
        return status, out.getvalue()

    def watch(
        self,
        clock: Clock,
        sleep: object,
        since: datetime | None = None,
        **changes: object,
    ) -> tuple[int, str]:
        out = io.StringIO()
        with redirect_stdout(out):
            status = watch_local.watch(
                self.options(**changes), since, sleep=sleep, now=clock
            )
        return status, out.getvalue()


class ShapeTests(unittest.TestCase):
    """The shape table and the one path kept whole, one case each."""

    def test_the_shape_rows_and_the_non_example(self) -> None:
        cases = [
            (
                "cargo build --manifest-path Cargo.toml -p daemon --release",
                "cargo build --manifest-path Cargo.toml -p daemon --release",
            ),
            (
                r"dotnet build .tmp\dbg1656\probe\Probe.csproj",
                "dotnet build .tmp/*",
            ),
            (
                "uv run --no-project python -I .tmp/spike/run.py --seed 4",
                "uv run --no-project python -I .tmp/* --seed #",
            ),
            (
                r"dotnet run --project X:\dev\other\A.csproj",
                "dotnet run --project X:/dev/other/A.csproj",
            ),
        ]
        for command, expected in cases:
            with self.subTest(command=command):
                self.assertEqual(watch_local.shape_of(command), expected)

    def test_the_number_rows_of_the_shape_table(self) -> None:
        cases = [
            (
                "dotnet run --project A -- --seeds 1-10000 --nations 7",
                "dotnet run --project A -- --seeds # --nations #",
            ),
            ("tool --seed=4 --rate=0.5", "tool --seed=# --rate=#"),
            ("dotnet build -f net8.0", "dotnet build -f net8.0"),
            ('blender "x/Blender 5.2/b.exe"', 'blender "x/Blender 5.2/b.exe"'),
        ]
        for command, expected in cases:
            with self.subTest(command=command):
                self.assertEqual(watch_local.shape_of(command), expected)

    def test_a_shape_is_read_from_the_sent_words_before_the_command(self) -> None:
        event = release(
            1, START, command=f"cargo test {WT}/a.txt", sent_words="cargo test a.txt"
        )
        self.assertEqual(watch_local.command_text(event), "cargo test a.txt")

    def test_a_run_with_no_sent_words_is_read_from_its_command(self) -> None:
        self.assertEqual(
            watch_local.command_text(release(1, START, command="cargo test -p a")),
            "cargo test -p a",
        )

    def test_a_local_run_shapes_like_its_relative_command(self) -> None:
        event = release(
            1,
            START,
            command=r"uv run python X:\dev\repo\.tmp\a1.py",
            cwd=r"X:\dev\repo",
        )
        self.assertEqual(
            watch_local.shape_of(watch_local.command_text(event)),
            "uv run python .tmp/*",
        )

    def test_another_worktree_shares_the_shape(self) -> None:
        main = release(
            1,
            START,
            command=r"uv run python X:\dev\repo\.tmp\a1.py",
            cwd=r"X:\dev\repo",
        )
        worktree = release(
            2,
            START,
            command=r"uv run python X:\dev\repo.wt\t\.tmp\a1.py",
            cwd=r"X:\dev\repo.wt\t",
        )
        self.assertEqual(
            watch_local.shape_of(watch_local.command_text(main)),
            watch_local.shape_of(watch_local.command_text(worktree)),
            "one command in two worktrees",
        )


class CountingTests(Case):
    """What counts as a run that stayed here, one rule per case."""

    def test_a_short_run_does_not_count(self) -> None:
        self.write_events(
            release(1, START, command="cargo build -p short", wall=59.0),
            release(1, START, command="cargo build -p long", wall=60.0),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertNotIn("cargo build -p short", text)
        self.assertIn("cargo build -p long", text)

    def test_a_routed_run_does_not_count(self) -> None:
        self.write_events(release(1, START, remote=True))
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")

    def test_git_and_prek_do_not_count(self) -> None:
        self.write_events(
            release(1, START, command="Git commit -m x"),
            release(1, START, command="prek run"),
            release(1, START, command="prek run --hook-stage pre-commit"),
            release(1, START, command="prek install"),
            release(1, START, command=r"C:\tools\prek.exe run"),
            release(1, START, command="git.exe status"),
            release(1, START, command="cargo test --workspace"),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertNotIn("Git commit", text)
        self.assertNotIn("prek", text)
        self.assertNotIn("git.exe", text)
        self.assertIn("cargo test --workspace", text)

    def test_a_prek_run_naming_its_files_counts(self) -> None:
        self.write_events(
            release(1, START, command="prek run --files src/a.cs"),
            release(1, START, command="PREK run --all-files"),
            release(1, START, command="prek run -a"),
            release(1, START, command=r".venv\Scripts\prek.exe run --all-files"),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("prek run --files src/a.cs", text)
        self.assertIn("PREK run --all-files", text)
        self.assertIn("prek run -a", text)
        self.assertIn(".venv/Scripts/prek.exe run --all-files", text)

    def test_a_selftest_folder_does_not_count(self) -> None:
        self.write_events(
            release(1, START, cwd=r"C:\Users\me\AppData\Local\Temp\gate-selftest\a")
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")

    def test_a_light_run_under_three_minutes_does_not_count(self) -> None:
        self.write_events(release(1, START, kind="light", wall=179.0))
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")

    def test_a_light_run_of_three_minutes_counts(self) -> None:
        self.write_events(release(1, START, kind="light", wall=180.0))
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("  shape: cargo build --workspace", text)

    def test_a_light_run_kept_here_as_faster_does_not_count(self) -> None:
        self.write_events(
            release(1, START, kind="light", wall=600.0, notRouted="faster here")
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")

    def test_a_routed_light_run_does_not_count(self) -> None:
        self.write_events(release(1, START, kind="light", wall=600.0, remote=True))
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")

    def test_a_critical_run_does_not_count(self) -> None:
        self.write_events(release(1, START, kind="critical", wall=600.0))
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")

    def scan_command(self, *extra: str) -> str:
        """What ``scan`` prints on the command line with ``extra`` options and no state."""
        self.state.unlink(missing_ok=True)
        argv = ["scan", "--journal", str(self.journal), "--remote", str(self.remote)]
        argv += ["--state", str(self.state), "--since", "2026-11-02T11:00:00Z"]
        out = io.StringIO()
        with redirect_stdout(out):
            status = watch_local.main([*argv, *extra])
        self.assertEqual(status, 0)
        return out.getvalue()

    def test_a_light_run_s_minimum_is_its_own_option(self) -> None:
        self.write_events(release(1, START, kind="light", wall=61.0))
        self.assertIn(
            "  shape: cargo build --workspace",
            self.scan_command("--min-light-seconds", "60"),
        )
        self.assertEqual(
            self.scan_command("--min-seconds", "1").strip(),
            "local-runs: nothing pending",
        )

    def test_a_heavy_and_a_light_run_of_one_command_are_one_shape(self) -> None:
        self.write_events(
            release(1, START, wall=70.0),
            release(1, START + timedelta(minutes=1), kind="light", wall=200.0),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("runs=2 seconds=270", text)
        self.assertEqual(text.count("  shape: "), 1)

    def test_a_run_before_the_cursor_does_not_count(self) -> None:
        self.write_events(release(1, START - timedelta(hours=2)))
        self.write_state(
            {"v": 1, "cursor": stamp(START - timedelta(hours=1)), "shapes": {}}
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")
        status, text = self.scan(since=START - timedelta(hours=3))
        self.assertEqual(status, 0)
        self.assertIn("cargo build --workspace", text)


class RefusalTests(Case):
    """Runs refused before they queued, for want of a pattern."""

    def test_a_refusal_counts_with_no_minimum_and_says_its_token(self) -> None:
        self.write_events(refused(1, START), refused(2, START + timedelta(seconds=1)))
        status, text = self.scan()
        self.assertEqual(status, 0)
        shape = "refused --os windows: cargo build --workspace"
        key = watch_local.shape_id("rustling-tulip", shape)
        self.assertEqual(
            text.splitlines(),
            [
                "local-runs: 1 pending",
                f"{key} rustling-tulip runs=2 refused=2 matched=unasked routed=0 notRouted=no pattern",
                f"  shape: {shape}",
            ],
        )

    def test_a_light_refusal_and_one_with_no_option_count(self) -> None:
        self.write_events(
            refused(1, START, kind="light", token="no desktop pattern", option=None)
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("notRouted=no desktop pattern", text)
        self.assertIn("  shape: refused: cargo build --workspace\n", text)

    def test_a_refusal_for_another_token_or_none_does_not_count(self) -> None:
        self.write_events(
            refused(1, START, token="outside path"),
            refused(2, START, token="desktop not allowed"),
            refused(3, START, token=None),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")

    def test_a_refused_git_a_selftest_and_one_before_the_cursor_do_not_count(
        self,
    ) -> None:
        self.write_events(
            refused(1, START, command="git commit -m x"),
            refused(2, START, cwd=r"C:\Temp\gate-selftest\a"),
            refused(3, START - timedelta(hours=3)),
        )
        status, text = self.scan(since=START - timedelta(hours=2))
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")

    def test_a_builder_s_name_is_never_in_the_report(self) -> None:
        self.write_events(
            refused(1, START, option="--builder secret-box"),
            refused(2, START, option="--builder other-box"),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("local-runs: 1 pending", text)
        self.assertIn("  shape: refused --builder: cargo build --workspace\n", text)
        for kept in (text, self.state.read_text(encoding="utf-8")):
            self.assertNotIn("secret-box", kept)
            self.assertNotIn("other-box", kept)

    def test_a_refusal_naming_its_os_or_builder_never_asks_the_gate(self) -> None:
        for option in ("--os macos", "--builder secret-box"):
            with self.subTest(option=option):
                self.state.unlink(missing_ok=True)
                self.write_events(
                    refused(1, START, option=option, sentWords="cargo build a.txt")
                )
                ask = mock.Mock(return_value=True)
                status, text = self.scan(ask=ask)
                self.assertEqual(status, 0)
                self.assertIn(" matched=unasked ", text)
                ask.assert_not_called()

    def test_every_other_refusal_asks_the_gate(self) -> None:
        for option in ("--lock signing", "--godot 4.8.0", "--desktop hidden", None):
            with self.subTest(option=option):
                self.state.unlink(missing_ok=True)
                self.write_events(
                    refused(1, START, option=option, sentWords="cargo build a.txt")
                )
                ask = mock.Mock(return_value=True)
                status, text = self.scan(ask=ask)
                self.assertEqual(status, 0)
                self.assertIn(" matched=since ", text)
                ask.assert_called_once_with("rustling-tulip", "cargo build a.txt", None)

    def test_a_refusal_is_a_shape_apart_from_a_local_run_s(self) -> None:
        pattern = "cargo build --release"
        self.write_remote({"rustling-tulip": [pattern]})
        self.write_events(release(1, START))
        status, alone = self.scan()
        self.assertEqual(status, 0)
        self.state.unlink()
        self.write_events(
            release(1, START), release(3, START, remote=True), refused(2, START)
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("local-runs: 2 pending", text)
        local = alone.splitlines()[1:]
        self.assertEqual(
            text.splitlines()[1 : len(local) + 1],
            [local[0].replace("routed=0", "routed=1"), *local[1:]],
            "the local run's block is the one it had alone",
        )
        block = text.splitlines()[len(local) + 1 :]
        self.assertIn(" routed=1 ", block[0])
        self.assertEqual(
            block[1:],
            [
                "  shape: refused --os windows: cargo build --workspace",
                f"  nearest: {pattern}",
                "  differs: ---release +--workspace",
            ],
            "the pattern is compared with the command alone",
        )

    def test_a_shape_marked_routed_and_refused_again_is_flagged(self) -> None:
        self.write_events(refused(1, START))
        self.scan()
        shape = "refused --os windows: cargo build --workspace"
        key = watch_local.shape_id("rustling-tulip", shape)
        with redirect_stdout(io.StringIO()):
            watch_local.mark([key], "routed", "added", self.state, now=START)
        status, text = self.scan(since=START - timedelta(hours=1))
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")
        self.write_events(refused(2, START + timedelta(minutes=5)))
        status, text = self.scan(since=START)
        self.assertEqual(status, 0)
        self.assertIn("STILL-REFUSED-AFTER-FIX", text)
        self.assertNotIn("STILL-LOCAL-AFTER-FIX", text)

    def test_a_refusal_wakes_the_watch_once_it_settles(self) -> None:
        self.write_events(refused(1, START))
        clock = Clock(START)
        status, text = self.watch(
            clock,
            clock.sleep,
            since=START - timedelta(minutes=1),
            settle=60.0,
            poll=30.0,
            hours=1.0,
        )
        self.assertEqual(status, 0)
        self.assertIn("refused=1", text)
        self.assertEqual(clock.moment, START + timedelta(seconds=60))


class ReportTests(Case):
    """The pending shapes, their facts and the order they are printed in."""

    def test_two_worktrees_share_one_shape(self) -> None:
        self.write_events(
            release(1, START, cwd=WT, wall=120.0),
            release(1, START + timedelta(minutes=1), cwd=OTHER_WT, wall=80.0),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("runs=2 seconds=200", text)
        self.assertEqual(text.count("  shape: "), 1)

    def fell_back_of(self, **fields: object) -> str:
        """The ``fellBack=`` fact of the one shape a release with ``fields`` is reported as."""
        self.write_events(release(1, START, **fields))
        status, text = self.scan()
        self.assertEqual(status, 0)
        blocks = [line for line in text.splitlines() if " fellBack=" in line]
        self.assertEqual(len(blocks), 1, text)
        return blocks[0].split(" fellBack=", 1)[1]

    SDK_MISSING: ClassVar = {"need": ".NET SDK 999.0.0", "has": "10.0.405"}

    def test_a_parity_fallback_says_what_was_missing(self) -> None:
        said = self.fell_back_of(
            fellBack=["parity"],
            fellBackMissing=[
                {
                    "attempt": 0,
                    "missing": [
                        self.SDK_MISSING,
                        {"need": "node", "has": "none", "repo": "lib"},
                    ],
                }
            ],
        )
        self.assertEqual(
            said,
            "parity (needs .NET SDK 999.0.0; has 10.0.405, needs node in lib; has none)",
        )

    def test_a_missing_need_names_only_a_well_formed_repo(self) -> None:
        for repo, need in (
            ("lib", ".NET SDK 999.0.0 in lib"),
            ("", ".NET SDK 999.0.0"),
            (None, ".NET SDK 999.0.0"),
            (7, ".NET SDK 999.0.0"),
            (["lib"], ".NET SDK 999.0.0"),
        ):
            with self.subTest(repo=repo):
                entry = {**self.SDK_MISSING, "repo": repo}
                said = watch_local.fell_back(
                    {
                        "fellBack": ["parity"],
                        "fellBackMissing": [{"attempt": 0, "missing": [entry]}],
                    }
                )
                self.assertEqual(said, f"parity (needs {need}; has 10.0.405)")

    def test_only_the_attempt_with_an_entry_says_what_was_missing(self) -> None:
        said = self.fell_back_of(
            fellBack=["parity", "parity"],
            fellBackMissing=[{"attempt": 1, "missing": [self.SDK_MISSING]}],
        )
        self.assertEqual(said, "parity; parity (needs .NET SDK 999.0.0; has 10.0.405)")

    def test_a_malformed_missing_field_leaves_the_word_alone(self) -> None:
        entry = [self.SDK_MISSING]
        for malformed in (
            "text",
            {"attempt": 0, "missing": entry},
            ["text"],
            [{"missing": entry}],
            [{"attempt": "0", "missing": entry}],
            [{"attempt": False, "missing": entry}],
            [{"attempt": 7, "missing": entry}],
            [{"attempt": 0, "missing": "text"}],
            [{"attempt": 0, "missing": []}],
            [
                {
                    "attempt": 0,
                    "missing": ["text", {"need": "node"}, {"need": 1, "has": 2}],
                }
            ],
        ):
            with self.subTest(malformed=malformed):
                said = watch_local.fell_back(
                    {"fellBack": ["parity"], "fellBackMissing": malformed}
                )
                self.assertEqual(said, "parity")

    def test_a_line_without_the_missing_field_says_its_reasons_alone(self) -> None:
        said = self.fell_back_of(fellBack=["full", "parity"])
        self.assertEqual(said, "full; parity")

    def test_a_declared_sibling_s_run_is_reported_under_the_sibling(self) -> None:
        self.write_remote_data({"siblings": {"yaat": ["yaat-server"]}})
        self.write_events(
            release(1, START, cwd=r"X:\dev\yaat.wt\pair\yaat-server", wall=120.0)
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn(" yaat-server runs=1", text)

    def test_a_near_miss_names_its_nearest_pattern(self) -> None:
        shape_command = (
            "cargo build --manifest-path Cargo.toml -p daemon -p tracer --release"
        )
        pattern = (
            "cargo build --manifest-path Cargo.toml -p daemon -p tracer "
            "-p rustling-tulip-native --release"
        )
        self.write_remote({"rustling-tulip": [pattern]})
        self.write_events(release(1, START, command=shape_command))
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("matched=no", text)
        self.assertIn(f"  nearest: {pattern}", text)
        self.assertIn("  differs: -rustling-tulip-native", text)

    def test_a_matched_shape_says_so(self) -> None:
        self.write_remote({"rustling-tulip": ["cargo build*"]})
        self.write_events(release(1, START, sent_words="cargo build --workspace"))
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("matched=yes", text)

    def test_a_no_pattern_run_shows_no_reason(self) -> None:
        self.write_events(
            release(1, START, sent_words="cargo build a.txt", notRouted="no pattern")
        )
        status, text = self.scan(ask=lambda repo, words, folder: False)
        self.assertEqual(status, 0)
        self.assertIn("reason=none", text)

    def test_a_parent_whose_covered_gates_would_route_says_so(self) -> None:
        self.write_events(
            covered_line(7, START - timedelta(seconds=90), "dotnet csharpier *"),
            covered_line(7, START - timedelta(seconds=60), "dotnet format *"),
            covered_line(7, START - timedelta(seconds=30), "dotnet csharpier *"),
            release(
                7, START, sent_words="pwsh career.ps1 format", notRouted="no pattern"
            ),
        )
        status, text = self.scan(ask=lambda repo, words, folder: False)
        self.assertEqual(status, 0)
        self.assertIn("reason=routable under parent", text)
        self.assertIn("\n  routable inside: dotnet csharpier *, dotnet format *", text)

    def test_a_covered_line_outside_the_parents_run_is_not_its(self) -> None:
        self.write_events(
            covered_line(7, START + timedelta(minutes=1), "dotnet format *"),
            covered_line(7, START - timedelta(minutes=10), "dotnet format *"),
            release(
                7,
                START,
                sent_words="pwsh career.ps1 format",
                notRouted="no pattern",
                processStart=stamp(START - timedelta(minutes=2)),
            ),
        )
        status, text = self.scan(ask=lambda repo, words, folder: False)
        self.assertEqual(status, 0)
        self.assertIn("reason=none", text)
        self.assertNotIn("routable", text)

    def test_a_parent_with_its_own_reason_keeps_it_and_names_the_routable_child(
        self,
    ) -> None:
        self.write_events(
            covered_line(7, START - timedelta(seconds=30), "dotnet format *"),
            release(
                7,
                START,
                sent_words="pwsh career.ps1 format",
                notRouted="declared local",
            ),
        )
        status, text = self.scan(ask=lambda repo, words, folder: False)
        self.assertEqual(status, 0)
        self.assertIn("reason=declared local", text)
        self.assertIn("\n  routable inside: dotnet format *", text)

    def test_a_repo_with_no_patterns_has_no_nearest(self) -> None:
        self.write_events(release(1, START))
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("matched=no", text)
        self.assertNotIn("nearest:", text)
        self.assertNotIn("differs:", text)

    def test_routed_counts_the_repos_family_only(self) -> None:
        self.write_events(
            release(1, START, command="cargo build --workspace", wall=90.0),
            release(1, START, cwd=OTHER_REPO, remote=True),
            release(1, START, command="cargo test --workspace", remote=True),
            release(1, START, command="cargo build --release", remote=True),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("routed=1", text)

    def test_routed_counts_a_tmp_script_by_its_shape(self) -> None:
        self.write_events(
            release(
                1,
                START,
                command="uv run --no-project python -I .tmp/b/run.py --seed 4",
                wall=90.0,
            ),
            release(
                1,
                START,
                command="uv run --no-project python -I .tmp/a/run.py --seed 4",
                remote=True,
            ),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("routed=1", text)

    def test_routed_counts_by_the_sent_words(self) -> None:
        self.write_events(
            release(1, START, sent_words="cargo test a.txt", wall=90.0),
            release(
                1,
                START,
                command=f"cargo test {WT}/a.txt",
                sent_words="cargo test a.txt",
                remote=True,
            ),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("routed=1", text)

    def test_a_shape_comes_from_the_sent_words_over_the_command(self) -> None:
        self.write_events(
            release(
                1,
                START,
                command=f"cargo test {WT}/a.txt",
                sent_words="cargo test a.txt",
            ),
            release(
                1,
                START + timedelta(minutes=1),
                command=f"cargo test {OTHER_WT}/a.txt",
                sent_words="cargo test a.txt",
            ),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.count("  shape: "), 1)
        self.assertIn("  shape: cargo test a.txt", text)
        self.assertIn("runs=2", text)

    def test_a_line_with_neither_new_field_reads(self) -> None:
        self.write_events(release(1, START))
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("matched=no", text)
        self.assertIn("reason=none", text)
        self.assertIn("  shape: cargo build --workspace", text)

    def test_a_local_shape_is_not_pending(self) -> None:
        self.write_events(release(1, START))
        key = watch_local.shape_id("rustling-tulip", "cargo build --workspace")
        self.write_state(
            {
                "v": 1,
                "cursor": None,
                "shapes": {key: {"repo": "rustling-tulip", "verdict": "local"}},
            }
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")

    def test_a_booked_shape_is_not_pending(self) -> None:
        self.write_events(release(1, START))
        key = watch_local.shape_id("rustling-tulip", "cargo build --workspace")
        self.write_state(
            {
                "v": 1,
                "cursor": None,
                "shapes": {key: {"repo": "rustling-tulip", "verdict": "booked"}},
            }
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")

    def test_a_routed_shape_still_local_is_pending_and_flagged(self) -> None:
        self.write_events(release(1, START))
        key = watch_local.shape_id("rustling-tulip", "cargo build --workspace")
        self.write_state(
            {
                "v": 1,
                "cursor": None,
                "shapes": {
                    key: {
                        "repo": "rustling-tulip",
                        "verdict": "routed",
                        "at": stamp(START - timedelta(hours=1)),
                    }
                },
            }
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("local-runs: 1 pending", text)
        self.assertIn("STILL-LOCAL-AFTER-FIX", text)

    def test_a_run_started_before_the_fix_is_not_still_local(self) -> None:
        self.write_events(release(1, START))
        key = watch_local.shape_id("rustling-tulip", "cargo build --workspace")
        self.write_state(
            {
                "v": 1,
                "cursor": None,
                "shapes": {
                    key: {
                        "repo": "rustling-tulip",
                        "verdict": "routed",
                        "at": stamp(START + timedelta(hours=1)),
                    }
                },
            }
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")

    def test_a_run_started_after_the_fix_is_still_local(self) -> None:
        self.write_events(release(1, START))
        key = watch_local.shape_id("rustling-tulip", "cargo build --workspace")
        self.write_state(
            {
                "v": 1,
                "cursor": None,
                "shapes": {
                    key: {
                        "repo": "rustling-tulip",
                        "verdict": "routed",
                        "at": stamp(START - timedelta(hours=1)),
                    }
                },
            }
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("STILL-LOCAL-AFTER-FIX", text)

    def test_the_report_sorts_by_seconds(self) -> None:
        self.write_events(
            release(1, START, command="cargo test --workspace", wall=100.0),
            release(1, START, command="cargo build --workspace", wall=300.0),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertLess(
            text.index("cargo build --workspace"),
            text.index("cargo test --workspace"),
        )

    def test_a_local_flag_run_shows_its_reason(self) -> None:
        self.write_events(
            release(
                1,
                START,
                command="cargo build --workspace",
                notRouted="--local",
                reason="builder busy",
            ),
            release(1, START, command="dotnet build A.csproj", notRouted="faster here"),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("reason=--local: builder busy", text)
        self.assertIn("reason=faster here", text)

    def test_a_builder_entrys_pattern_is_a_nearest(self) -> None:
        self.write_remote_data(
            {
                "builders": [
                    {
                        "host": "builder",
                        "os": "windows",
                        "repos": {"rustling-tulip": ["cargo build*"]},
                    }
                ]
            }
        )
        self.write_events(release(1, START))
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("  nearest: cargo build*", text)

    def test_a_not_routed_builder_entrys_pattern_is_no_nearest(self) -> None:
        self.write_remote_data(
            {
                "builders": [
                    {
                        "host": "builder",
                        "os": "windows",
                        "routed": False,
                        "repos": {"rustling-tulip": ["cargo build*"]},
                    }
                ]
            }
        )
        self.write_events(release(1, START))
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertNotIn("nearest:", text)

    def test_two_runs_differing_only_in_numbers_share_a_shape(self) -> None:
        self.write_events(
            release(
                1,
                START,
                command="dotnet run --project A -- --seeds 1-100 --nations 7",
                wall=70.0,
            ),
            release(
                1,
                START + timedelta(minutes=1),
                command="dotnet run --project A -- --seeds 2-200 --nations 9",
                wall=90.0,
            ),
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.count("  shape: "), 1)
        self.assertIn("runs=2 seconds=160", text)
        self.assertIn("--seeds # --nations #", text)

    def test_claude_configs_patterns_are_found_under_its_gate_key(self) -> None:
        self.write_remote({"claude": ["cargo build*"]})
        asked: list[tuple[str, str]] = []

        def ask(repo: str, text: str, folder: Path | None) -> bool:
            asked.append((repo, text))
            return True

        self.write_events(
            release(
                1,
                START,
                cwd=r"C:\Users\me\.claude-wt\cc-1",
                sent_words="cargo build --workspace",
                notRouted="no pattern",
            )
        )
        status, text = self.scan(ask=ask)
        self.assertEqual(status, 0)
        self.assertIn(" claude-config ", text)
        self.assertIn("matched=since", text)
        self.assertIn("  nearest: cargo build*", text)
        self.assertEqual(asked, [("claude", "cargo build --workspace")])


class MatchTests(Case):
    """The matched fact, one row each, with the gate's answer stubbed."""

    def setUp(self) -> None:
        super().setUp()
        self.asked: list[tuple[str, str]] = []
        self.answer = False

    def ask(self, repo: str, text: str, folder: Path | None) -> bool:
        self.asked.append((repo, text))
        return self.answer

    def matched(self, *events: dict[str, object]) -> str:
        self.write_events(*events)
        status, text = self.scan(ask=self.ask)
        self.assertEqual(status, 0)
        for line in text.splitlines():
            if " matched=" in line:
                return line.split(" matched=")[1].split()[0]
        raise AssertionError(f"no matched= line in {text!r}")

    def no_pattern_run(self, at: datetime = START) -> dict[str, object]:
        return release(1, at, sent_words="cargo build a.txt", notRouted="no pattern")

    def test_no_pattern_and_a_pattern_now_is_since(self) -> None:
        self.answer = True
        self.assertEqual(self.matched(self.no_pattern_run()), "since")
        self.assertEqual(self.asked, [("rustling-tulip", "cargo build a.txt")])

    def test_no_pattern_and_none_now_is_no(self) -> None:
        self.assertEqual(self.matched(self.no_pattern_run()), "no")
        self.assertEqual(self.asked, [("rustling-tulip", "cargo build a.txt")])

    def test_a_shape_asks_the_gate_once(self) -> None:
        self.matched(
            self.no_pattern_run(), self.no_pattern_run(START + timedelta(minutes=1))
        )
        self.assertEqual(len(self.asked), 1)

    def test_sent_words_and_no_token_is_yes(self) -> None:
        self.assertEqual(
            self.matched(release(1, START, sent_words="cargo build")), "yes"
        )
        self.assertEqual(self.asked, [])

    def test_sent_words_and_another_token_is_yes(self) -> None:
        self.assertEqual(
            self.matched(
                release(1, START, sent_words="cargo build", notRouted="declared local")
            ),
            "yes",
        )
        self.assertEqual(self.asked, [])

    def test_no_sent_words_is_no(self) -> None:
        self.assertEqual(
            self.matched(release(1, START, notRouted="--local", reason="x")), "no"
        )
        self.assertEqual(self.asked, [])


class OwnPatternsTests(Case):
    """A repo whose ``.gate/routing.toml`` declares its patterns, by its consent."""

    FILE = '[patterns]\nwindows = ["cargo win-file"]\nmacos = ["cargo mac-file"]\n'
    REMOTE_LISTS: ClassVar = ["cargo test mac", "cargo test win", "cargo build*"]

    def setUp(self) -> None:
        super().setUp()
        self.worktree = Path(self.folder.name) / "rustling-tulip.wt" / "rt-763"
        self.cwd = self.worktree / "sub"
        (self.worktree / ".gate").mkdir(parents=True)
        self.cwd.mkdir()
        (self.worktree / ".git").write_text("gitdir: x\n", encoding="utf-8")
        self.consent({"Rustling-Tulip": ["inputs", "patterns"]})

    def consent(self, routing: object) -> None:
        self.write_remote_data(
            {
                "repos": {"rustling-tulip": ["cargo build*"]},
                "builders": [
                    {"os": "MacOS", "repos": {"rustling-tulip": ["cargo test mac"]}},
                    {"repos": {"rustling-tulip": ["cargo test win"]}},
                ],
                "critical": {"rustling-tulip": ["cargo bench*"]},
                "repoRouting": routing,
            }
        )

    def declare(self, text: str) -> None:
        path = self.worktree / ".gate" / "routing.toml"
        path.write_text(text, encoding="utf-8", newline="\n")

    def listed(self, cwd: Path | None = None, **fields: object) -> list[str]:
        event = release(1, START, cwd=str(cwd or self.cwd), **fields)
        patterns = watch_local.load_patterns(self.remote)
        return patterns.list_of(event, "rustling-tulip")

    def asked_from(
        self, cwd: Path, answer: bool | None = True
    ) -> tuple[list[Path | None], str]:
        self.state.unlink(missing_ok=True)
        self.write_events(
            release(
                1,
                START,
                cwd=str(cwd),
                sent_words="cargo build a.txt",
                notRouted="no pattern",
            )
        )
        ask = mock.Mock(return_value=answer)
        status, text = self.scan(ask=ask)
        self.assertEqual(status, 0)
        return [call.args[2] for call in ask.call_args_list], text

    def test_a_consented_repo_is_asked_from_the_runs_folder(self) -> None:
        self.assertEqual(self.asked_from(self.cwd)[0], [self.cwd])

    def test_a_gone_folder_is_asked_from_the_gate_repo(self) -> None:
        folders, _ = self.asked_from(self.worktree / "gone")
        self.assertEqual(folders, [own_patterns.GATE_ROOT])

    def test_a_repo_without_consent_is_asked_without_a_folder(self) -> None:
        for routing in (
            {},
            {"rustling-tulip": ["inputs"]},
            {"rustling-tulip": "patterns"},
            {"rustling-tulip": ["patterns", "nonsense"]},
        ):
            with self.subTest(routing=routing):
                self.consent(routing)
                self.assertEqual(self.asked_from(self.cwd)[0], [None])

    def test_no_answer_reads_unknown(self) -> None:
        self.assertIn(" matched=unknown ", self.asked_from(self.cwd, None)[1])

    def test_declared_lists_replace_each_systems_builders(self) -> None:
        self.declare(self.FILE)
        self.assertEqual(
            self.listed(), ["cargo mac-file", "cargo win-file", "cargo win-file"]
        )

    def test_an_absent_key_keeps_the_remote_list(self) -> None:
        self.declare('[patterns]\nwindows = ["cargo win-file"]\n')
        self.assertEqual(
            self.listed(), ["cargo test mac", "cargo win-file", "cargo win-file"]
        )

    def test_a_name_spelled_otherwise_stays_one_entry(self) -> None:
        spelled = {"Rustling-Tulip": ["cargo test mac"]}
        data = json.loads(self.remote.read_text(encoding="utf-8"))
        data["builders"][0]["repos"] = spelled
        self.write_remote_data(data)
        self.declare('[patterns]\nwindows = ["cargo win-file"]\n')
        self.assertEqual(
            self.listed(), ["cargo test mac", "cargo win-file", "cargo win-file"]
        )

    def test_no_file_or_a_gone_folder_keeps_the_remote_lists(self) -> None:
        self.assertEqual(self.listed(), self.REMOTE_LISTS)
        self.declare(self.FILE)
        self.assertEqual(self.listed(self.worktree / "gone"), self.REMOTE_LISTS)

    def test_a_file_with_a_byte_order_mark_is_read(self) -> None:
        self.declare("\ufeff" + self.FILE)
        self.write_events(release(1, START, command="cargo one", cwd=str(self.cwd)))
        _, text = self.scan()
        self.assertIn("  nearest: cargo mac-file", text)

    def test_a_bad_file_keeps_the_remote_lists_and_says_so(self) -> None:
        for text in ("[patterns\n", '[patterns]\nwindows = "cargo"\n'):
            with self.subTest(text=text):
                self.declare(text)
                err = io.StringIO()
                with redirect_stderr(err):
                    self.assertEqual(self.listed(), self.REMOTE_LISTS)
                self.assertIn("routing.toml", err.getvalue())

    def test_a_repo_without_consent_ignores_its_file(self) -> None:
        self.consent({})
        self.declare(self.FILE)
        self.assertEqual(self.listed(), self.REMOTE_LISTS)

    def test_a_run_without_a_critical_pattern_reads_the_critical_table(self) -> None:
        self.declare(self.FILE)
        why = watch_local.CRITICAL_NOT_LISTED
        self.assertEqual(
            self.listed(
                event="refused",
                kind="critical",
                notRouted="no critical pattern",
                why=why,
            ),
            ["cargo bench*"],
        )

    def test_the_file_is_read_once_per_worktree(self) -> None:
        self.declare(self.FILE)
        self.write_events(
            release(1, START, command="cargo one", cwd=str(self.cwd)),
            release(2, START, command="cargo two", cwd=str(self.worktree)),
        )
        with mock.patch.object(
            own_patterns.tomllib, "loads", wraps=own_patterns.tomllib.loads
        ) as load:
            _, text = self.scan()
        self.assertEqual(load.call_count, 1)
        self.assertIn("  nearest: cargo mac-file", text)


class GateMatchTests(unittest.TestCase):
    """The one call that asks the gate, by its exit status."""

    def run_with(
        self,
        status: int,
        stdout: str = "",
        stderr: str = "",
        folder: Path | None = None,
    ) -> bool | None:
        done = subprocess.CompletedProcess([], status, stdout, stderr)
        with mock.patch.object(watch_local.subprocess, "run", return_value=done) as run:
            answer = watch_local.gate_match("gate", "cargo test --workspace", folder)
        launcher = "tools/gate.ps1"
        if folder is not None:
            launcher = str(own_patterns.GATE_ROOT / "tools" / "gate.ps1")
        self.assertEqual(run.call_args.kwargs["cwd"], folder)
        self.assertEqual(
            run.call_args.args[0],
            [
                "pwsh",
                "-NoProfile",
                "-File",
                launcher,
                "remote",
                "match",
                "gate",
                "cargo test --workspace",
            ],
        )
        return answer

    def test_status_0_is_a_match(self) -> None:
        self.assertTrue(self.run_with(0, stdout="cargo test*"))

    def test_status_1_is_none(self) -> None:
        self.assertFalse(self.run_with(1))

    def test_any_other_status_raises_with_the_command_and_its_output(self) -> None:
        with self.assertRaises(watch_local.LocalRunsError) as caught:
            self.run_with(2, stderr="gate: remote: unknown verb match")
        said = str(caught.exception)
        self.assertIn("remote match gate", said)
        self.assertIn("status 2", said)
        self.assertIn("unknown verb match", said)

    def test_a_consented_repo_is_asked_by_the_gate_repos_launcher(self) -> None:
        self.assertTrue((own_patterns.GATE_ROOT / "tools" / "gate.ps1").is_file())
        self.assertTrue(self.run_with(0, folder=Path("wt")))

    def test_status_2_and_3_are_no_answer_for_a_consented_repo(self) -> None:
        for status in (2, 3):
            with self.subTest(status=status), redirect_stderr(io.StringIO()):
                self.assertIsNone(self.run_with(status, folder=Path("wt")))

    def test_status_3_raises_without_the_consent(self) -> None:
        with self.assertRaises(watch_local.LocalRunsError):
            self.run_with(3)

    def test_any_status_but_0_to_3_raises_for_a_consented_repo(self) -> None:
        with self.assertRaises(watch_local.LocalRunsError):
            self.run_with(64, folder=Path("wt"))

    def test_a_shell_that_cannot_start_raises(self) -> None:
        refused = mock.Mock(side_effect=OSError("no pwsh"))
        with (
            mock.patch.object(watch_local.subprocess, "run", refused),
            self.assertRaises(watch_local.LocalRunsError),
        ):
            watch_local.gate_match("gate", "cargo test", None)


class MarkTests(Case):
    """The mark command."""

    def state_with(self, *keys: str) -> dict[str, object]:
        shapes = {key: {"repo": "rustling-tulip", "shape": "a shape"} for key in keys}
        return {"v": 1, "cursor": None, "shapes": shapes}

    def test_mark_of_an_unknown_id_exits_2(self) -> None:
        out = io.StringIO()
        with redirect_stdout(out):
            status = watch_local.mark(["deadbeef"], "local", "a note", self.state)
        self.assertEqual(status, 2)
        self.assertEqual(out.getvalue().strip(), "local-runs: no shape deadbeef")

    def test_mark_writes_nothing_when_one_id_is_unknown(self) -> None:
        key = watch_local.shape_id("rustling-tulip", "cargo build --workspace")
        self.write_state(self.state_with(key))
        before = self.state.read_text(encoding="utf-8")
        out = io.StringIO()
        with redirect_stdout(out):
            status = watch_local.mark([key, "deadbeef"], "local", "a note", self.state)
        self.assertEqual(status, 2)
        self.assertIn("local-runs: no shape deadbeef", out.getvalue())
        self.assertEqual(self.state.read_text(encoding="utf-8"), before)

    def test_mark_takes_several_ids(self) -> None:
        first = watch_local.shape_id("rustling-tulip", "cargo build --workspace")
        second = watch_local.shape_id("rustling-tulip", "cargo test --workspace")
        self.write_state(self.state_with(first, second))
        out = io.StringIO()
        with redirect_stdout(out):
            status = watch_local.mark(
                [first, second], "booked", "one decision", self.state
            )
        self.assertEqual(status, 0)
        self.assertEqual(
            out.getvalue().strip().splitlines(),
            [f"local-runs: {first} booked", f"local-runs: {second} booked"],
        )
        state = json.loads(self.state.read_text(encoding="utf-8"))
        self.assertEqual(state["shapes"][first]["note"], "one decision")
        self.assertEqual(state["shapes"][second]["note"], "one decision")


class ReasonTests(Case):
    """A ``--local`` reason settled once for a repo."""

    CUT = "uv run python cut_a.py"
    REASON = "the source file may not leave this PC"

    def local(
        self, command: str, reason: str = REASON, cwd: str = WT, **fields: object
    ) -> dict[str, object]:
        return release(
            1,
            START,
            command=command,
            cwd=cwd,
            notRouted="--local",
            reason=reason,
            **fields,
        )

    def settle(self, key: str, note: str = "a rule of the repo") -> tuple[int, str]:
        out = io.StringIO()
        with redirect_stdout(out):
            status = watch_local.settle_reason(key, note, self.state)
        return status, out.getvalue().strip()

    def key(self, command: str) -> str:
        return watch_local.shape_id("rustling-tulip", command)

    def settled_first(self) -> None:
        """Reports the first cut with no state and settles its reason for the repo."""
        self.state.unlink(missing_ok=True)
        self.write_events(self.local(self.CUT))
        self.scan(since=START - timedelta(minutes=1))
        self.assertEqual(self.settle(self.key(self.CUT))[0], 0)

    def rescan(self, *events: dict[str, object]) -> str:
        self.write_events(*events)
        return self.scan(since=START - timedelta(minutes=1))[1]

    def test_settling_marks_the_shape_local(self) -> None:
        self.settled_first()
        entry = json.loads(self.state.read_text(encoding="utf-8"))["shapes"][
            self.key(self.CUT)
        ]
        self.assertEqual(entry["verdict"], "local")
        self.assertEqual(entry["note"], "a rule of the repo")

    def test_another_shape_with_the_reason_is_counted_and_not_pending(self) -> None:
        self.settled_first()
        text = self.rescan(
            self.local("uv run python cut_b.py", wall=90.0),
            self.local("uv run python cut_c.py", wall=100.0),
        )
        self.assertEqual(
            text.strip().splitlines(),
            [
                "local-runs: nothing pending",
                "local-runs: 2 shape(s) of rustling-tulip stayed here by a settled reason, 190 s: "
                + self.REASON,
            ],
        )

    def test_a_shape_reported_before_the_reason_was_settled_leaves_the_report(
        self,
    ) -> None:
        self.write_events(self.local(self.CUT), self.local("uv run python cut_b.py"))
        self.scan(since=START - timedelta(minutes=1))
        self.settle(self.key(self.CUT))
        self.assertEqual(self.rescan().strip(), "local-runs: nothing pending")

    def test_another_reason_or_repo_or_no_reason_is_pending(self) -> None:
        self.settled_first()
        for event in (
            self.local("uv run python b.py", reason="scratch"),
            self.local("uv run python b.py", cwd=OTHER_REPO),
            release(1, START, command="uv run python b.py"),
            refused(1, START, command="uv run python b.py", reason=self.REASON),
        ):
            with self.subTest(event=event):
                self.assertIn("local-runs: 1 pending", self.rescan(event))
                self.settled_first()

    def test_a_shape_with_one_run_of_another_reason_is_pending(self) -> None:
        self.settled_first()
        text = self.rescan(
            self.local("uv run python b.py"),
            self.local("uv run python b.py", reason="scratch"),
        )
        self.assertIn("local-runs: 1 pending", text)

    def test_a_shape_marked_routed_is_still_flagged(self) -> None:
        self.settled_first()
        self.rescan(self.local("uv run python b.py", reason="scratch"))
        key = self.key("uv run python b.py")
        with redirect_stdout(io.StringIO()):
            watch_local.mark(
                [key], "routed", "added", self.state, now=START - timedelta(hours=1)
            )
        self.assertIn(
            "STILL-LOCAL-AFTER-FIX", self.rescan(self.local("uv run python b.py"))
        )

    def test_marking_a_shape_of_the_reason_booked_unsettles_it(self) -> None:
        self.settled_first()
        with redirect_stdout(io.StringIO()):
            watch_local.mark([self.key(self.CUT)], "booked", "it can move", self.state)
        self.assertIn(
            "local-runs: 1 pending", self.rescan(self.local("uv run python b.py"))
        )

    def test_a_shape_with_no_reason_or_an_unknown_one_settles_nothing(self) -> None:
        self.write_events(release(1, START))
        self.scan(since=START - timedelta(minutes=1))
        before = self.state.read_text(encoding="utf-8")
        key = self.key("cargo build --workspace")
        self.assertEqual(
            self.settle(key), (2, f"local-runs: {key} has no one --local reason")
        )
        self.assertEqual(self.settle("deadbeef"), (2, "local-runs: no shape deadbeef"))
        self.assertEqual(self.state.read_text(encoding="utf-8"), before)

    def test_a_shape_of_two_settled_reasons_is_not_pending(self) -> None:
        self.settled_first()
        self.rescan(self.local("uv run python b.py", reason="reads the owner's screen"))
        self.settle(self.key("uv run python b.py"))
        text = self.rescan(
            self.local("uv run python c.py"),
            self.local("uv run python c.py", reason="reads the owner's screen"),
        )
        self.assertEqual(text.splitlines()[0], "local-runs: nothing pending")
        self.assertIn(f"reads the owner's screen; {self.REASON}", text.splitlines()[1])

    def test_a_shape_keeps_an_undecided_reason_over_a_later_settled_one(self) -> None:
        self.settled_first()
        self.rescan(self.local("uv run python b.py", reason="scratch"))
        self.assertIn(
            "local-runs: 1 pending", self.rescan(self.local("uv run python b.py"))
        )
        self.assertIn("local-runs: 1 pending", self.rescan())

    def test_the_watch_reports_what_a_scan_would(self) -> None:
        self.settled_first()
        self.rescan(self.local("uv run python b.py", reason="scratch"))
        self.write_events(self.local("uv run python b.py"))
        clock = Clock(START)
        status, text = self.watch(
            clock,
            clock.sleep,
            since=START - timedelta(minutes=1),
            settle=60.0,
            poll=30.0,
            hours=0.05,
        )
        self.assertEqual(status, 0)
        self.assertIn("local-runs: 1 pending", text)

    def test_unsettling_a_reason_brings_back_the_shapes_it_hid(self) -> None:
        self.settled_first()
        self.rescan(self.local("uv run python cut_b.py"))
        with redirect_stdout(io.StringIO()):
            watch_local.mark([self.key(self.CUT)], "booked", "it can move", self.state)
        text = self.rescan()
        self.assertIn("local-runs: 1 pending", text)
        self.assertIn("shape: uv run python cut_b.py", text)

    def test_a_reason_of_no_one_repo_is_not_settled(self) -> None:
        for repo in (census.GONE, census.NO_REPO):
            with self.subTest(repo=repo):
                self.write_state(
                    {
                        "v": 1,
                        "cursor": None,
                        "shapes": {
                            "0a": {"repo": repo, "shape": "a", "reasons": [self.REASON]}
                        },
                    }
                )
                self.assertEqual(
                    self.settle("0a"),
                    (
                        2,
                        f"local-runs: 0a is of {repo}, which is not one repo; mark it alone",
                    ),
                )

    def test_a_settled_reason_does_not_wake_the_watch(self) -> None:
        self.settled_first()
        self.write_events(self.local("uv run python cut_b.py"))
        clock = Clock(START)
        status, text = self.watch(
            clock,
            clock.sleep,
            since=START - timedelta(minutes=1),
            settle=60.0,
            poll=30.0,
            hours=0.05,
        )
        self.assertEqual(status, 1)
        self.assertIn("with nothing pending", text)


class JournalTests(Case):
    """The journal's own edges: broken lines, rotation, archives and the file cache."""

    def test_a_broken_journal_line_is_skipped(self) -> None:
        good = release(1, START)
        text = (
            "not json\n"
            + json.dumps({"v": 1, "event": "release"})
            + "\n"
            + json.dumps(good)
            + "\n"
        )
        (self.journal / "events.jsonl").write_text(text, encoding="utf-8", newline="\n")
        status, out = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("cargo build --workspace", out)

    def test_a_missing_rotated_file_is_fine(self) -> None:
        self.write_events(release(1, START))
        self.assertFalse((self.journal / "events.1.jsonl").exists())
        status, out = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("cargo build --workspace", out)

    def test_a_rotation_does_not_double_a_run(self) -> None:
        event = release(1, START, wall=120.0)
        self.write_events(event)
        self.write_events(event, name="events.1.jsonl")
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("runs=1 seconds=120", text)

    def test_an_archived_release_after_the_cursor_is_reported(self) -> None:
        folder = self.journal / "archive"
        folder.mkdir()
        with gzip.open(
            folder / "events-20261101.jsonl.gz", "wt", encoding="utf-8", newline="\n"
        ) as stream:
            stream.write(json.dumps(release(1, START)) + "\n")
        status, text = self.scan(since=START - timedelta(hours=1))
        self.assertEqual(status, 0)
        self.assertIn("cargo build --workspace", text)

    def test_an_unchanged_file_is_not_parsed_again(self) -> None:
        watch_local.CACHE.clear()
        self.write_events(release(1, START))
        calls: list[Path] = []
        original = watch_local.read_file

        def counting(path: Path) -> list[dict]:
            calls.append(path)
            return original(path)

        with mock.patch.object(watch_local, "read_file", counting):
            self.scan()
            self.scan()
        self.assertEqual(len(calls), 1)

    def test_a_line_of_another_version_is_skipped(self) -> None:
        older = release(1, START, command="cargo test --workspace")
        older["v"] = 2
        self.write_events(older, release(1, START))
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertNotIn("cargo test --workspace", text)
        self.assertIn("cargo build --workspace", text)

    def test_a_truncated_archive_keeps_its_lines(self) -> None:
        path = self.journal / "events-20261101.jsonl.gz"
        written = 2000
        with gzip.open(path, "wt", encoding="utf-8", newline="\n") as stream:
            for pid in range(written):
                stream.write(json.dumps(release(pid, START)) + "\n")
        whole = path.read_bytes()
        path.write_bytes(whole[: len(whole) // 2])
        errors = io.StringIO()
        with redirect_stderr(errors):
            events = watch_local.read_file(path)
        self.assertGreater(len(events), 0)
        self.assertLess(len(events), written)
        self.assertIn(
            f"local-runs: could not read all of {path.name}: ", errors.getvalue()
        )


class RemoteTests(Case):
    """``remote.json`` that cannot be read."""

    def test_a_bad_remote_file_exits_2(self) -> None:
        self.write_events(release(1, START))
        self.remote.write_text("{not json", encoding="utf-8", newline="\n")
        out = io.StringIO()
        with redirect_stdout(out):
            status = watch_local.main(
                [
                    "scan",
                    "--journal",
                    str(self.journal),
                    "--remote",
                    str(self.remote),
                    "--state",
                    str(self.state),
                    "--since",
                    "2026-11-02T11:00:00Z",
                ]
            )
        self.assertEqual(status, 2)
        self.assertTrue(
            out.getvalue().startswith(f"local-runs: cannot read {self.remote}: ")
        )


class CursorTests(Case):
    """The cursor a report leaves behind."""

    def test_the_cursor_advances_after_a_report(self) -> None:
        self.write_events(release(1, START))
        status, first = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("cargo build --workspace", first)
        state = json.loads(self.state.read_text(encoding="utf-8"))
        state["shapes"] = {}
        self.write_state(state)
        status, second = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(second.strip(), "local-runs: nothing pending")


class StateTests(Case):
    """The state file's writes and what a report carries forward."""

    def test_a_state_write_leaves_no_temporary_file(self) -> None:
        self.write_events(release(1, START))
        self.scan()
        names = sorted(path.name for path in self.state.parent.glob("state.json*"))
        self.assertEqual(names, ["state.json"])

    def test_a_failed_print_keeps_the_cursor(self) -> None:
        self.write_events(release(1, START))
        before = stamp(START - timedelta(days=1))
        self.write_state({"v": 1, "cursor": before, "shapes": {}})
        with redirect_stdout(Broken()), self.assertRaises(OSError):
            watch_local.scan(self.options(), None, now=START + timedelta(hours=1))
        state = json.loads(self.state.read_text(encoding="utf-8"))
        self.assertEqual(state["cursor"], before)

    def test_an_unmarked_shape_is_in_the_next_report(self) -> None:
        self.write_events(release(1, START))
        status, first = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("cargo build --workspace", first)
        status, second = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("local-runs: 1 pending", second)
        self.assertIn("cargo build --workspace", second)

    def test_a_marked_shape_leaves_the_report(self) -> None:
        self.write_events(release(1, START))
        self.scan()
        key = watch_local.shape_id("rustling-tulip", "cargo build --workspace")
        watch_local.mark([key], "booked", "done", self.state)
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")

    def flag_a_failed_fix(self) -> str:
        """Reports a shape marked ``routed`` that ran here after the fix, returning its id."""
        self.write_events(release(1, START))
        key = watch_local.shape_id("rustling-tulip", "cargo build --workspace")
        self.write_state(
            {
                "v": 1,
                "cursor": None,
                "shapes": {
                    key: {
                        "repo": "rustling-tulip",
                        "verdict": "routed",
                        "at": stamp(START - timedelta(hours=1)),
                    }
                },
            }
        )
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("STILL-LOCAL-AFTER-FIX", text)
        return key

    def test_a_flagged_shape_stays_in_the_next_report(self) -> None:
        self.flag_a_failed_fix()
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertIn("local-runs: 1 pending", text)
        self.assertIn("STILL-LOCAL-AFTER-FIX", text)

    def test_marking_a_flagged_shape_clears_it(self) -> None:
        key = self.flag_a_failed_fix()
        flagged = json.loads(self.state.read_text(encoding="utf-8"))
        self.assertIs(flagged["shapes"][key].get("flagged"), True)
        with redirect_stdout(io.StringIO()):
            status = watch_local.mark([key], "booked", "fix failed", self.state)
        self.assertEqual(status, 0)
        state = json.loads(self.state.read_text(encoding="utf-8"))
        self.assertNotIn("flagged", state["shapes"][key])
        status, text = self.scan()
        self.assertEqual(status, 0)
        self.assertEqual(text.strip(), "local-runs: nothing pending")

    def test_two_saves_do_not_share_a_temporary_file(self) -> None:
        sources: list[str] = []
        original = watch_local.os.replace

        def recording(source: str, target: Path) -> None:
            sources.append(str(source))
            original(source, target)

        with mock.patch.object(watch_local.os, "replace", recording):
            watch_local.save_state(self.state, {"v": 1})
            watch_local.save_state(self.state, {"v": 1})
        self.assertEqual(len(set(sources)), 2)
        for source in sources:
            self.assertEqual(Path(source).parent, self.state.parent)
            self.assertTrue(Path(source).name.startswith("state.json."))

    def test_a_failed_replace_leaves_no_temporary_file(self) -> None:
        refused = mock.Mock(side_effect=OSError("held by a reader"))
        with (
            mock.patch.object(watch_local.os, "replace", refused),
            self.assertRaises(watch_local.LocalRunsError),
        ):
            watch_local.save_state(self.state, {"v": 1})
        refused.assert_called_once()
        self.assertEqual(list(self.state.parent.glob("state.json*")), [])


class WatchTests(Case):
    """The watch's batching, its hours, its read skipping and its state reloads."""

    def test_watch_batches_after_the_settle(self) -> None:
        self.write_events(release(1, START, wall=90.0))
        clock = Clock(START)
        sleeps: list[float] = []
        case = self

        def sleep(seconds: float) -> None:
            sleeps.append(seconds)
            clock.sleep(seconds)
            if len(sleeps) == 3:
                case.write_events(
                    release(1, START, wall=90.0),
                    release(1, START, command="dotnet build A.csproj", wall=70.0),
                )

        status, text = self.watch(
            clock,
            sleep,
            since=START - timedelta(minutes=1),
            settle=120.0,
            poll=30.0,
            hours=1.0,
        )
        self.assertEqual(status, 0)
        self.assertIn("local-runs: 2 pending", text)
        self.assertIn("cargo build --workspace", text)
        self.assertIn("dotnet build A.csproj", text)

    def test_watch_ends_after_its_hours(self) -> None:
        self.write_events()
        clock = Clock(START)
        status, text = self.watch(
            clock, clock.sleep, settle=60.0, poll=30.0, hours=0.05
        )
        self.assertEqual(status, 1)
        self.assertEqual(
            text.strip(), "local-runs: watch ended after 0.05 h with nothing pending"
        )

    def test_watch_skips_an_unchanged_journal(self) -> None:
        self.write_events(release(1, START, remote=True))
        clock = Clock(START)
        reads: list[Path] = []
        original = watch_local.read_file

        def counting(path: Path) -> list[dict]:
            reads.append(path)
            return original(path)

        with (
            mock.patch.object(watch_local, "read_file", counting),
            mock.patch.object(watch_local, "CACHE", watch_local.JournalCache()),
        ):
            status, _ = self.watch(
                clock, clock.sleep, settle=60.0, poll=30.0, hours=0.02
            )
        self.assertEqual(status, 1)
        self.assertEqual(len(reads), 1)

    def test_an_unchanged_journal_computes_nothing(self) -> None:
        self.write_events(release(1, START, remote=True))
        clock = Clock(START)
        calls: list[object] = []
        original = watch_local.group_runs

        def counting(runs: object) -> object:
            calls.append(runs)
            return original(runs)

        with mock.patch.object(watch_local, "group_runs", counting):
            status, _ = self.watch(
                clock, clock.sleep, settle=60.0, poll=30.0, hours=0.02
            )
        self.assertEqual(status, 1)
        self.assertEqual(len(calls), 1)

    def test_a_settled_report_does_not_read_the_journal_again(self) -> None:
        self.write_events(release(1, START))
        clock = Clock(START)
        calls: list[object] = []
        original = watch_local.group_runs

        def counting(runs: object) -> object:
            calls.append(runs)
            return original(runs)

        with mock.patch.object(watch_local, "group_runs", counting):
            status, text = self.watch(
                clock,
                clock.sleep,
                since=START - timedelta(minutes=1),
                settle=60.0,
                poll=30.0,
                hours=1.0,
            )
        self.assertEqual(status, 0)
        self.assertIn("local-runs: 1 pending", text)
        self.assertEqual(len(calls), 1)

    def test_marking_during_the_settle_does_not_wake(self) -> None:
        self.write_events(release(1, START))
        key = watch_local.shape_id("rustling-tulip", "cargo build --workspace")
        self.write_state(
            {
                "v": 1,
                "cursor": None,
                "shapes": {
                    key: {"repo": "rustling-tulip", "shape": "cargo build --workspace"}
                },
            }
        )
        clock = Clock(START)
        sleeps: list[float] = []

        def sleep(seconds: float) -> None:
            sleeps.append(seconds)
            clock.sleep(seconds)
            if len(sleeps) == 1:
                with redirect_stdout(io.StringIO()):
                    watch_local.mark([key], "local", "decided", self.state)

        status, text = self.watch(
            clock,
            sleep,
            since=START - timedelta(minutes=1),
            settle=60.0,
            poll=30.0,
            hours=0.05,
        )
        self.assertEqual(status, 1)
        self.assertEqual(
            text.strip(), "local-runs: watch ended after 0.05 h with nothing pending"
        )

    def test_a_mark_made_during_a_watch_is_kept(self) -> None:
        self.write_events(
            release(1, START),
            release(1, START, command="cargo test --workspace"),
        )
        key = watch_local.shape_id("rustling-tulip", "cargo build --workspace")
        self.write_state(
            {
                "v": 1,
                "cursor": None,
                "shapes": {
                    key: {"repo": "rustling-tulip", "shape": "cargo build --workspace"}
                },
            }
        )
        clock = Clock(START)
        sleeps: list[float] = []

        def sleep(seconds: float) -> None:
            sleeps.append(seconds)
            clock.sleep(seconds)
            if len(sleeps) == 2:
                watch_local.mark([key], "local", "kept", self.state)

        status, _ = self.watch(
            clock,
            sleep,
            since=START - timedelta(minutes=1),
            settle=60.0,
            poll=30.0,
            hours=1.0,
        )
        self.assertEqual(status, 0)
        state = json.loads(self.state.read_text(encoding="utf-8"))
        self.assertEqual(state["shapes"][key]["verdict"], "local")
        self.assertEqual(state["shapes"][key]["note"], "kept")
