"""The call-handling steps of telephony.sh must never reuse a Call-ID.

`handling_code <name>` places a call with Call-ID `e2e-handling-code-<name>-<run>`, and `handling_call
<name>` one with `e2e-handling-<name>-<run>`. A caller scenario called `code-dnd-off` therefore shares its
Call-ID with the feature code `dnd-off`: the second INVITE (a different caller, to a different number)
carries the Call-ID of a call the stack has just finished, and is answered with that call's 480 instead of
being routed. The two helpers also write the same SIPp log file, so the failure printed the wrong call.

Run with: python3 -m unittest discover -s deploy/e2e -p 'test_*.py'
"""

import re
import unittest
from collections import Counter
from pathlib import Path

SCRIPT = Path(__file__).parent / "telephony.sh"
CALL_ID_PREFIX = {"handling_code": "e2e-handling-code-", "handling_call": "e2e-handling-"}


def handling_call_ids(text):
    """The Call-ID stem of every handling_code / handling_call invocation in the script."""
    pattern = re.compile(r"^\s*(handling_code|handling_call) (\S+) ", re.MULTILINE)
    return [
        (helper, CALL_ID_PREFIX[helper] + name)
        for helper, name in pattern.findall(text)
    ]


class HandlingCallIds(unittest.TestCase):
    def test_the_extractor_sees_both_helpers(self):
        # Positive control: without it an empty list would pass the uniqueness test below.
        ids = handling_call_ids(SCRIPT.read_text())
        helpers = {helper for helper, _ in ids}
        self.assertEqual(helpers, {"handling_code", "handling_call"})
        self.assertIn("e2e-handling-code-dnd-on", [stem for _, stem in ids])

    def test_no_two_handling_calls_share_a_call_id(self):
        counts = Counter(stem for _, stem in handling_call_ids(SCRIPT.read_text()))
        duplicated = sorted(stem for stem, count in counts.items() if count > 1)
        self.assertEqual(duplicated, [])


if __name__ == "__main__":
    unittest.main()
