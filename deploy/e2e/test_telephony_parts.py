"""The parts deploy/e2e/telephony.sh is split into, checked without a stack.

The script runs as parallel CI jobs, each one part (SIPHON_PBX_E2E_PART=<part>/<parts>), and every scenario
is written `if step <tag> "<name>"; then ... fi`, where the tag is the part that owns it and, after a `+`,
the other parts that also run it. What is proven here is what a job cannot see for itself:

  * every scenario has a well-formed tag, so none is left to no part and none to two;
  * every part owns at least one, so the union of the parts is exactly the scenarios in the file;
  * a part runs whatever one of its scenarios takes from an earlier one: a variable that earlier scenario
    assigned or a function it defined. That is a reading of the text, not a run, so it finds the
    dependencies a person adds without thinking of the split; state a scenario leaves in the stack is not
    visible to it, and CI running each part is what proves that.
"""

import re
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("telephony.sh")

STEP = re.compile(r'^if step (\S+) "(.*)"; then$')
TAG = re.compile(r"^([1-9])(?:\+([1-9]+))?$")
ASSIGN = re.compile(r"(?:^|[\s;(])(?:local\s+|declare\s+(?:-\w+\s+)?|read\s+(?:-\w+\s+)*)?([A-Za-z_][A-Za-z0-9_]*)=")
FOR = re.compile(r"^\s*for\s+(\w+)\s+in")
USE = re.compile(r"\$\{?([A-Za-z_][A-Za-z0-9_]*)")
FUNCTION = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)\(\) *\{")
# A jq definition that happens to share its name with a shell function defined further down.
NOT_SHELL_FUNCTIONS = {"seconds"}


# A port that a scenario mentions without relying on a phone registered from it: the earlier scenario that
# registered it is not needed. Each is a SIPp source port a call or a subscription is sent from, not a
# phone the stack has to ring. Keyed by (scenario name prefix, port).
NOT_A_REGISTRATION = {
    ("a busy lamp: one phone watches another", "5079"),  # the watcher authenticates, and a SUBSCRIBE binds nothing
    ("an organisation is deleted only once disabled", "5107"),  # a voicemail caller's source port
}
# The registrar's contact limit in this stack, which a registration beyond it answers 503 with Retry-After.
MAX_CONTACTS = 3
OPERATOR_DROP = "DELETE /operator/system/registrations"

REGISTER_PHONE = re.compile(
    r'(?:if\s+!?\s*)?register_phone\s+office\.test\s+("?\$?\w+"?)\s+("[^"]*"|\S+)(?:\s+(\S+))?(?:\s+(\d{4}))?'
)
CALL_OUT_FROM = re.compile(r"call_out_from\s+(\S+)\s+\S+\s+(\d{4})")
HANDLING_REGISTER = re.compile(r'handling_register\s+("?\$\w+"?)\s+\S+\s+(\d{4})')
FORWARD_PUT = re.compile(r'api_call PUT "/extensions/\$handling_a/forwarding"\s+(\S+)')
FLOW_PUBLISHED = re.compile(r'^(\w+)="\$\(publish_flow', re.M)
FLOW_DELETED = re.compile(r'api_call DELETE "/flows/\$(\w+)"')
NAMED_EXTENSION = re.compile(r"POST /extensions '\{\"number\":\"\d+\"")
PORT = re.compile(r"\b(5[01]\d\d)\b")


def registrations(scenario):
    """The (extension, port) a scenario registers, in order. The extension is as the script writes it."""
    found = []
    for line in code(scenario.text.split("\n")):
        line = line.strip()
        match = REGISTER_PHONE.match(line)
        if match and not line.startswith('register_phone office.test "$extension"'):
            port = match.group(4) or (match.group(3) if (match.group(3) or "").isdigit() else None) or "5071"
            found.append((match.group(1).strip('"'), port))
        match = CALL_OUT_FROM.match(line)
        if match:
            found.append((match.group(1).strip('"'), match.group(2)))
        if re.match(r"(refused_)?call_out_from_201\b", line):
            found.append(("201", "5079"))
        match = HANDLING_REGISTER.match(line)
        if match:
            found.append((match.group(1).strip('"'), match.group(2)))
    return found


def code(lines):
    return [line for line in lines if not line.lstrip().startswith("#")]


class Scenario:
    def __init__(self, index, name, owner, setup, lines):
        self.index = index
        self.name = name
        self.owner = owner
        self.parts = {owner} | {int(digit) for digit in setup}
        self.lines = lines
        body = code(lines[1:])
        self.assigned = set()
        for line in body:
            self.assigned.update(match.group(1) for match in ASSIGN.finditer(line))
            loop = FOR.match(line)
            if loop:
                self.assigned.add(loop.group(1))
        self.used = {m.group(1) for line in body for m in USE.finditer(line)}
        self.defined = {m.group(1) for line in body if (m := FUNCTION.match(line))}
        self.text = "\n".join(body)


def load():
    lines = SCRIPT.read_text().split("\n")
    parts = int(re.search(r"^e2e_parts=(\d+)$", "\n".join(lines), re.M).group(1))
    starts = [i for i, line in enumerate(lines) if line.startswith("if step ")]
    prelude = lines[: starts[0]]
    bounds = starts + [len(lines)]
    scenarios = []
    malformed = []
    for index, (begin, end) in enumerate(zip(bounds, bounds[1:])):
        match = STEP.match(lines[begin])
        tag = TAG.match(match.group(1)) if match else None
        if not tag:
            malformed.append(lines[begin])
            continue
        scenarios.append(Scenario(index, match.group(2), int(tag.group(1)), tag.group(2) or "", lines[begin:end]))
    return parts, prelude, scenarios, malformed


class TelephonyParts(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.parts, cls.prelude, cls.scenarios, cls.malformed = load()

    def test_every_scenario_has_a_part_tag(self):
        self.assertEqual([], self.malformed)
        bare = [
            line
            for line in SCRIPT.read_text().split("\n")
            if line.startswith("step ") and not line.startswith('step "passed"')
        ]
        self.assertEqual([], bare, "a scenario written without the if/fi form is never left out of a part")

    def test_every_part_owns_scenarios_and_every_scenario_has_one_owner(self):
        self.assertGreater(len(self.scenarios), 100)
        for part in range(1, self.parts + 1):
            owned = [s for s in self.scenarios if s.owner == part]
            self.assertTrue(owned, f"part {part}/{self.parts} owns no scenario")
        for scenario in self.scenarios:
            self.assertLessEqual(scenario.owner, self.parts, scenario.name)
            self.assertTrue(
                all(1 <= part <= self.parts for part in scenario.parts),
                f"{scenario.name}: a tag names a part this script does not have",
            )

    def test_the_union_of_the_parts_is_every_scenario(self):
        for scenario in self.scenarios:
            self.assertTrue(scenario.parts, scenario.name)
        ran = set()
        for part in range(1, self.parts + 1):
            ran |= {s.index for s in self.scenarios if part in s.parts}
        self.assertEqual({s.index for s in self.scenarios}, ran)

    def test_the_stack_is_started_and_set_up_by_every_part(self):
        for scenario in self.scenarios[:3]:
            self.assertEqual(set(range(1, self.parts + 1)), scenario.parts, scenario.name)

    def test_a_part_runs_what_its_scenarios_take_from_earlier_ones(self):
        in_prelude = set()
        for line in code(self.prelude):
            in_prelude.update(m.group(1) for m in ASSIGN.finditer(line))
            function = FUNCTION.match(line)
            if function:
                in_prelude.add(function.group(1))
        writer = {}
        definer = {}
        wants = {s.index: {} for s in self.scenarios}
        for scenario in self.scenarios:
            for name in scenario.used - scenario.assigned:
                if name in writer and name not in in_prelude:
                    wants[scenario.index].setdefault(writer[name], []).append(name)
            for name, index in definer.items():
                if index != scenario.index and re.search(rf"(?<![\w-]){re.escape(name)}(?![\w-])", scenario.text):
                    wants[scenario.index].setdefault(index, []).append(name)
            for name in scenario.assigned - in_prelude:
                writer[name] = scenario.index
            for name in scenario.defined - NOT_SHELL_FUNCTIONS:
                definer[name] = scenario.index
        problems = []
        for scenario in self.scenarios:
            for index, names in wants[scenario.index].items():
                missing = scenario.parts - self.scenarios[index].parts
                if missing:
                    problems.append(
                        f"parts {sorted(missing)} run '{scenario.name}' but not '{self.scenarios[index].name}',"
                        f" which gives it {sorted(set(names))}"
                    )
        self.assertEqual([], problems)

    def test_a_part_runs_the_scenario_that_registered_a_phone_it_rings_or_calls_from(self):
        latest = {}
        problems = []
        for scenario in self.scenarios:
            own = {port for _, port in registrations(scenario)}
            for port in sorted(set(PORT.findall(scenario.text)) - own):
                registrar = latest.get(port)
                if registrar is None or any(
                    scenario.name.startswith(name) and port == excluded for name, excluded in NOT_A_REGISTRATION
                ):
                    continue
                missing = scenario.parts - self.scenarios[registrar].parts
                if missing:
                    problems.append(
                        f"parts {sorted(missing)} run '{scenario.name}', which uses port {port}, but not "
                        f"'{self.scenarios[registrar].name}', which registered a phone there"
                    )
            for _, port in registrations(scenario):
                latest[port] = scenario.index
        self.assertEqual([], problems)

    def test_no_part_holds_more_bindings_for_extension_201_than_the_registrar_allows(self):
        for part in range(1, self.parts + 1):
            bindings = set()
            for scenario in self.scenarios:
                if part not in scenario.parts:
                    continue
                if OPERATOR_DROP in scenario.text:
                    bindings = set()
                for extension, port in registrations(scenario):
                    if extension == "201":
                        bindings.add(port)
                        self.assertLessEqual(
                            len(bindings),
                            MAX_CONTACTS,
                            f"part {part}: {sorted(bindings)} are 201's bindings by '{scenario.name}'",
                        )

    def test_a_part_creates_the_extensions_the_script_names_before_it_derives_a_free_number(self):
        # `max + 1` hands out the next free extension number, so a part that skips the scenario creating a
        # numbered extension (a lift at 204) derives that very number for its own, and a later scenario that
        # expects the number to be unregistered finds a phone on it. Every part that derives a number after
        # a scenario creating a named one runs that scenario too, which keeps the numbers off each other.
        creators = [s for s in self.scenarios if NAMED_EXTENSION.search(s.text)]
        problems = []
        for deriver in self.scenarios:
            if "max + 1" not in deriver.text:
                continue
            for creator in creators:
                if creator.index < deriver.index and deriver.parts - creator.parts:
                    problems.append(
                        f"parts {sorted(deriver.parts - creator.parts)} run '{deriver.name}', which derives a free "
                        f"extension number, but not '{creator.name}', which creates one by its number"
                    )
        self.assertEqual([], problems)

    def test_a_part_that_publishes_a_flow_also_runs_the_scenario_that_deletes_it(self):
        # A live flow is state the stack keeps and later scenarios are judged against: while one leaves a voice
        # block with no bot named, a second bot is refused. A scenario that publishes a flow into a variable
        # and a later one that deletes it by that variable go together, in every part that runs the first.
        published = {}
        problems = []
        for scenario in self.scenarios:
            for match in FLOW_DELETED.finditer(scenario.text):
                creator = published.get(match.group(1))
                if creator is not None and creator.index != scenario.index and creator.parts - scenario.parts:
                    problems.append(
                        f"parts {sorted(creator.parts - scenario.parts)} run '{creator.name}', which publishes "
                        f"${match.group(1)}, but not '{scenario.name}', which deletes it"
                    )
            for match in FLOW_PUBLISHED.finditer(scenario.text):
                published[match.group(1)] = scenario
        self.assertEqual([], problems)

    def test_an_extensions_forward_is_cleared_before_a_scenario_that_expects_a_plain_ring(self):
        # The scenarios that set a forward on the call-handling extension each end by setting or clearing it, and
        # a later scenario that sets none of its own takes the extension as it finds it, plain. A part that runs
        # one that leaves a forward set and skips the one that clears it hands that scenario a forwarded phone.
        def state(scenario, before):
            for body in FORWARD_PUT.findall(scenario.text):
                before = "dirty" if body.strip() != "'{}'" else "clean"
            return before

        for part in [None] + list(range(1, self.parts + 1)):
            now = "clean"
            for scenario in self.scenarios:
                if part is not None and part not in scenario.parts:
                    continue
                if "$handling_a" in scenario.text and not FORWARD_PUT.search(scenario.text):
                    self.assertEqual(
                        "clean",
                        now,
                        f"{'the full run' if part is None else f'part {part}'} leaves a forward set on the "
                        f"call-handling extension before '{scenario.name}', which expects a plain ring",
                    )
                now = state(scenario, now)


if __name__ == "__main__":
    unittest.main()
