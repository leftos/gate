"""Tests of the watcher's report of a critical run refused with ``--os`` or ``--builder``."""

import unittest
from datetime import timedelta

import watch_local
from test_watch_local import START, Case, refused

WHY = (
    "not routed: remote.json's critical table has no pattern of rustling-tulip for this command; "
    "a critical run given --builder or --os never runs here"
)
COMMAND = "cargo build --workspace"
ORDINARY = "cargo build --release"
CRITICAL = "cargo build --timings"


def critical(
    option: str | None = "--builder secret-box", why: object = WHY
) -> dict[str, object]:
    """A critical run's ``refused`` line."""
    return refused(1, START, option=option, kind="critical", why=why)


class CriticalRefusalTests(Case):
    """Which table a critical refusal's block names and reads its nearest pattern from."""

    def setUp(self) -> None:
        super().setUp()
        self.write_tables({"rustling-tulip": [CRITICAL]})

    def write_tables(self, table: object) -> None:
        self.write_remote_data(
            {"repos": {"rustling-tulip": [ORDINARY]}, "critical": table}
        )

    def report_of(self, *events: dict[str, object]) -> list[str]:
        self.write_events(*events)
        status, text = self.scan()
        self.assertEqual(status, 0)
        return text.splitlines()

    def block(self, prefix: str, token: str, repo: str = "rustling-tulip") -> list[str]:
        """A block's first two lines, for one refusal of ``COMMAND`` with an option."""
        shape = f"{prefix}: {COMMAND}"
        key = watch_local.shape_id(repo, shape)
        return [
            f"{key} {repo} runs=1 refused=1 matched=unasked routed=0 notRouted={token}",
            f"  shape: {shape}",
        ]

    def test_a_run_the_critical_table_refused_is_reported_from_that_table(self) -> None:
        lines = self.report_of(critical())
        self.assertEqual(
            lines[1:],
            [
                *self.block("refused critical --builder", "no critical pattern"),
                f"  nearest: {CRITICAL}",
                "  differs: ---timings +--workspace",
            ],
        )
        for kept in ("\n".join(lines), self.state.read_text(encoding="utf-8")):
            self.assertNotIn("secret-box", kept)

    def test_the_same_command_refused_at_another_kind_is_a_shape_apart(self) -> None:
        ordinary = refused(
            2, START + timedelta(seconds=1), option="--builder secret-box"
        )
        lines = self.report_of(critical(), ordinary)
        self.assertEqual(lines[0], "local-runs: 2 pending")
        expected = [
            [
                *self.block("refused critical --builder", "no critical pattern"),
                f"  nearest: {CRITICAL}",
                "  differs: ---timings +--workspace",
            ],
            [
                *self.block("refused --builder", "no pattern"),
                f"  nearest: {ORDINARY}",
                "  differs: ---release +--workspace",
            ],
        ]
        self.assertCountEqual([lines[1:5], lines[5:]], expected)

    def test_a_run_the_critical_table_matched_is_reported_as_an_ordinary_refusal(
        self,
    ) -> None:
        lines = self.report_of(
            critical("--os windows", "--os windows cannot route this run")
        )
        self.assertEqual(
            lines[1:],
            [
                *self.block("refused critical --os windows", "no pattern"),
                f"  nearest: {ORDINARY}",
                "  differs: ---release +--workspace",
            ],
        )

    def test_a_repo_with_no_critical_entry_has_no_nearest_line(self) -> None:
        self.write_tables({"other-repo": [CRITICAL]})
        lines = self.report_of(critical(option=None))
        shape = f"refused critical: {COMMAND}"
        key = watch_local.shape_id("rustling-tulip", shape)
        self.assertEqual(
            lines[1:],
            [
                f"{key} rustling-tulip runs=1 refused=1 matched=no routed=0 notRouted=no critical pattern",
                f"  shape: {shape}",
            ],
        )

    def test_claude_configs_critical_patterns_are_found_under_its_gate_key(
        self,
    ) -> None:
        self.write_tables({"Claude": [CRITICAL]})
        event = critical()
        event["cwd"] = r"C:\Users\me\.claude-wt\cc-1"
        lines = self.report_of(event)
        self.assertIn(" claude-config ", lines[1])
        self.assertIn(" notRouted=no critical pattern", lines[1])
        self.assertIn(f"  nearest: {CRITICAL}", lines)

    def test_a_critical_table_that_is_no_object_gives_no_nearest_line(self) -> None:
        self.write_tables([CRITICAL])
        lines = self.report_of(critical())
        self.assertEqual(
            lines[1:], self.block("refused critical --builder", "no critical pattern")
        )

    def test_a_missing_or_unreadable_why_is_an_ordinary_cause(self) -> None:
        missing = critical()
        del missing["why"]
        for name, event in (("missing", missing), ("not a string", critical(why=7))):
            with self.subTest(why=name):
                self.state.unlink(missing_ok=True)
                lines = self.report_of(event)
                self.assertEqual(
                    lines[1:],
                    [
                        *self.block("refused critical --builder", "no pattern"),
                        f"  nearest: {ORDINARY}",
                        "  differs: ---release +--workspace",
                    ],
                )


if __name__ == "__main__":
    unittest.main()
