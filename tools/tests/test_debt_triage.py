"""Verification test for Desktop 1.0 technical-debt triage (stability.debt)."""

from __future__ import annotations

import pathlib
import re
import unittest


REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
TECH_DEBT = REPO_ROOT / "docs/TECH_DEBT.md"


class DebtTriageTests(unittest.TestCase):
    def test_desktop_1_0_debt_rows_are_triaged_and_paid_items_removed_from_open_schedule(
        self,
    ) -> None:
        text = TECH_DEBT.read_text(encoding="utf-8")

        # Triage section exists for desktop 1.0 release disposition.
        self.assertIn("## Desktop 1.0 technical-debt triage", text)

        # Only explicitly triaged, non-safety JS spec-edge bad-debt rows may remain open.
        accepted_js_edge_bad = {"TD-138", "TD-141"}
        bad_open_ids = set(
            re.findall(r"^\|\s*(TD-\d+)\s*\|\s*Bad\s*\|.*\|\s*Open", text, flags=re.M)
        )
        untriaged = bad_open_ids - accepted_js_edge_bad
        self.assertEqual(untriaged, set(), f"Untriaged open bad-debt rows found: {untriaged}")
        for td_id in bad_open_ids:
            self.assertIn(td_id, text.split("## Desktop 1.0 technical-debt triage", 1)[1][:1000])

        # Paid P2/P3 desktop host/paint entries must be marked Paid and absent from the open M13 schedule row.
        m13_line = next(
            (line for line in text.splitlines() if line.startswith("| M13 (desktop 1.0")),
            "",
        )
        self.assertTrue(m13_line, "Expected M13 payoff schedule row in docs/TECH_DEBT.md")
        for paid_id in ("TD-301", "TD-302", "TD-305", "TD-306", "TD-307"):
            self.assertNotIn(
                paid_id,
                m13_line,
                f"{paid_id} was paid and must not remain in the open M13 schedule row",
            )
            row_re = re.compile(rf"^\|\s*{paid_id}\s*\|.*\|\s*Paid\b", flags=re.M)
            self.assertRegex(
                text,
                row_re,
                f"{paid_id} must be marked Paid in the summary table",
            )


if __name__ == "__main__":
    unittest.main()
