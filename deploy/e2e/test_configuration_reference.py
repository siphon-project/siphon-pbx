#!/usr/bin/env python3
"""docs/configuration.md lists every SIPHON_PBX_* variable, and nothing else.

The reference is only worth reading if it is complete and current, and neither holds by itself: a variable
added to the code or a compose layer and not to the reference is a setting an operator cannot find, and a
row left behind after a variable is removed is a setting that silently does nothing. So the names are read
from both sides and compared, in both directions.

The code side is every mention of a name under the directories the product and its deployment live in, not
only the lines that read one: a variable a compose layer passes, a script reads with `${...}` and Rust
reads through a constant are three different shapes, and one pattern covers all of them. A name followed by
`_` or `*` is a prefix in prose ("SIPHON_PBX_TEAMS_*"), not a variable, and is not matched.
"""

import os
import re
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
REFERENCE = os.path.join(ROOT, "docs", "configuration.md")

# Where the product and its deployment read their settings from.
SCANNED = ["crates", "deploy", "Dockerfile", ".github/workflows", "web/src", "web/vite.config.ts"]
SKIPPED_DIRECTORIES = {"target", "node_modules", "__pycache__", ".git"}

NAME = re.compile(r"SIPHON_PBX_[A-Z0-9_]*[A-Z0-9](?![A-Z0-9_*])")
# The reference documents a variable under a heading of its own: ### `SIPHON_PBX_LISTEN`
DOCUMENTED = re.compile(r"^### `(SIPHON_PBX_[A-Z0-9_]+)`\s*$", re.MULTILINE)

# Names in the tree that are not environment variables, each with the reason. Kept short on purpose: a
# name belongs here only when nothing could ever set it.
NOT_VARIABLES = {
    # A module constant in the REGISTER script: whether it could reach siphon-pbx at load.
    "SIPHON_PBX_REACHABLE",
}


def files_under(path):
    if os.path.isfile(path):
        yield path
        return
    for directory, subdirectories, names in os.walk(path):
        subdirectories[:] = [name for name in subdirectories if name not in SKIPPED_DIRECTORIES]
        for name in names:
            yield os.path.join(directory, name)


def names_in_the_tree():
    """Every SIPHON_PBX_* name the scanned files mention, mapped to the files that mention it."""
    found = {}
    this_file = os.path.abspath(__file__)
    for entry in SCANNED:
        for path in files_under(os.path.join(ROOT, entry)):
            if os.path.abspath(path) == this_file:
                continue
            try:
                with open(path, encoding="utf-8") as handle:
                    text = handle.read()
            except (UnicodeDecodeError, OSError):
                continue
            for name in set(NAME.findall(text)):
                found.setdefault(name, set()).add(os.path.relpath(path, ROOT))
    for name in NOT_VARIABLES:
        found.pop(name, None)
    return found


def names_in_the_reference():
    with open(REFERENCE, encoding="utf-8") as handle:
        return DOCUMENTED.findall(handle.read())


class ConfigurationReference(unittest.TestCase):
    def setUp(self):
        self.tree = names_in_the_tree()
        self.documented = names_in_the_reference()
        # Both sides must have been read, or comparing them proves nothing: an unparsable reference and an
        # empty scan would agree perfectly.
        self.assertGreater(len(self.tree), 50, "the scan found almost no variables; is ROOT right?")
        self.assertGreater(len(self.documented), 50, "the reference parsed to almost no headings")

    def test_every_variable_the_code_reads_is_documented(self):
        missing = sorted(set(self.tree) - set(self.documented))
        print(f"\n{len(self.tree)} names in the tree, {len(self.documented)} documented")
        self.assertEqual(
            missing,
            [],
            "named in the tree but not in docs/configuration.md:\n"
            + "\n".join(f"  {name}  ({', '.join(sorted(self.tree[name]))})" for name in missing),
        )

    def test_every_documented_variable_is_read(self):
        stale = sorted(set(self.documented) - set(self.tree))
        self.assertEqual(
            stale, [], f"documented in docs/configuration.md but named nowhere in the tree: {stale}"
        )

    def test_no_variable_is_documented_twice(self):
        repeated = sorted({name for name in self.documented if self.documented.count(name) > 1})
        self.assertEqual(repeated, [], f"documented more than once: {repeated}")


if __name__ == "__main__":
    unittest.main()
