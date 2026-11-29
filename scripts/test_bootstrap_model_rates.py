"""Verify model-credit reconciliation through the real bootstrap command."""

import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("bootstrap-weekly-task-usage.sh")


class BootstrapModelRatesTests(unittest.TestCase):
    def test_official_rates_exclude_duplicate_and_foreign_usage(self):
        # Credits for 1M tokens in each of the three billed categories, with a
        # 2,700-credit comparison allowance: https://learn.chatgpt.com/docs/pricing#token-rates
        expected_percent = {
            "gpt-6.2-sol": "11.203703703704",
            "gpt-6.2-astra": "44.814814814815",
            "gpt-6.3-astra": "44.814814814815",
            "gpt-6.1-sol": "11.203703703704",
            "gpt-6-astra": "56.481481481481",
        }
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary)
            sessions = home / "sessions"
            sessions.mkdir()
            archive = home / "archived_sessions"
            archive.mkdir()
            records = []
            for index, model in enumerate(expected_percent):
                records.append(
                    {
                        "timestamp": "2026-11-18T00:01:00Z",
                        "type": "turn_context",
                        "payload": {"turn_id": f"turn-{index}", "model": model},
                    }
                )
                records.append(
                    {
                        "timestamp": "2026-11-18T00:02:00Z",
                        "type": "token_usage_record",
                        "payload": {
                            "response_id": f"response-{index}",
                            "turn_id": f"turn-{index}",
                            "account_id": "test-account",
                            "model": model,
                            "usage": {
                                "input_tokens": 2_000_000,
                                "cached_input_tokens": 1_000_000,
                                "output_tokens": 1_000_000,
                                "reasoning_output_tokens": 250_000,
                            },
                        },
                    }
                )
            serialized = "".join(json.dumps(record) + "\n" for record in records)
            (sessions / "rollout.jsonl").write_text(serialized)
            (archive / "duplicate.jsonl").write_text(serialized)
            foreign = json.loads(json.dumps(records[-1]))
            foreign["payload"]["account_id"] = "other-account"
            foreign["payload"]["response_id"] = "foreign-response"
            (sessions / "foreign.jsonl").write_text(json.dumps(foreign) + "\n")
            environment = {**os.environ, "HOME": temporary, "LC_ALL": "C"}
            result = subprocess.run(
                [
                    "bash",
                    str(SCRIPT),
                    "--codex-home",
                    temporary,
                    "--account-id",
                    "test-account",
                    "--reset-at",
                    "2026-11-18T00:00:00Z",
                    "--show-limits",
                ],
                env=environment,
                text=True,
                capture_output=True,
                timeout=20,
                check=True,
            )
            # Reasoning is included in output. Credit cost: 302.5 + 1210 +
            # 1210 + 302.5 + 1525 = 4550, with each response counted only once.
            for model, percent in expected_percent.items():
                self.assertRegex(
                    result.stdout,
                    rf"{re.escape(model)}: turns \d+ · {re.escape(percent)}% · input 2000000",
                )
            self.assertIn("168.518518518519%", result.stdout)
            self.assertIn("records: response usage 5", result.stdout)
            self.assertEqual(list(home.glob("task_usage_weekly*.json")), [])
            self.assertNotIn("skipped unsupported models", result.stderr)


if __name__ == "__main__":
    unittest.main()
