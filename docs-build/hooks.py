"""Build-time additions to the documentation site, run by mkdocs as a hook.

Two things are added rather than kept as copies in docs/, so that they cannot drift from what ships:

- The flow block reference (flows/blocks.md) is generated from the flow schema the engine validates
  against (crates/siphon-pbx-flow/schema/flow.schema.json) and from the editor's catalogue
  (web/src/flow/catalogue.ts), which gives each block its name and family. A block that is in one and
  not the other fails the build.
- The brand mark and the typefaces are served from web/public, the same files the console bundles.
"""

import json
import re
from pathlib import Path

from mkdocs.exceptions import PluginError
from mkdocs.structure.files import File

ROOT = Path(__file__).resolve().parent.parent
SCHEMA = ROOT / "crates/siphon-pbx-flow/schema/flow.schema.json"
CATALOGUE = ROOT / "web/src/flow/catalogue.ts"
WEB_PUBLIC = ROOT / "web/public"

SERVED_FROM_WEB = [
    "brand/siphon-pbx.svg",
    "brand/siphon-pbx-reversed.svg",
    "favicon.svg",
    "fonts/InterVariable.woff2",
    "fonts/JetBrainsMono-Regular.woff2",
    "fonts/JetBrainsMono-Medium.woff2",
    "fonts/SpaceGrotesk-Regular.woff2",
    "fonts/SpaceGrotesk-Bold.woff2",
]

# Names for the schema's shared definitions when a setting refers to one.
DEFINITION_NAMES = {
    "Id": "id",
    "VariableName": "variable name",
    "LanguageTag": "language tag",
    "NumberRange": "number range",
}


def on_files(files, config):
    files.append(File.generated(config, "flows/blocks.md", content=blocks_page()))
    for path in SERVED_FROM_WEB:
        if not (WEB_PUBLIC / path).is_file():
            raise PluginError(f"web/public/{path} is missing; the site serves it")
        files.append(
            File(
                path,
                src_dir=str(WEB_PUBLIC),
                dest_dir=config["site_dir"],
                use_directory_urls=config["use_directory_urls"],
            )
        )
    return files


def on_config(config):
    # A change to the schema or the catalogue rebuilds the page under `mkdocs serve`.
    config["watch"].extend([str(SCHEMA), str(CATALOGUE)])
    return config


def catalogue():
    """The editor's families and blocks, in the order the palette shows them."""
    source = CATALOGUE.read_text(encoding="utf-8")
    family_block = re.search(r"FAMILY_NAMES[^{]*\{(.*?)\};", source, re.DOTALL)
    if family_block is None:
        raise PluginError("FAMILY_NAMES not found in web/src/flow/catalogue.ts")
    families = dict(re.findall(r'(\w+):\s*"([^"]+)"', family_block.group(1)))
    blocks = re.findall(
        r'\{\s*type:\s*"(\w+)",\s*name:\s*"([^"]+)",\s*family:\s*"(\w+)",\s*icon:\s*"[^"]+",'
        r'\s*description:\s*"((?:[^"\\]|\\.)*)",?\s*\}',
        source,
    )
    if not families or not blocks:
        raise PluginError("could not read the block catalogue in web/src/flow/catalogue.ts")
    return families, blocks


def blocks_page():
    schema = json.loads(SCHEMA.read_text(encoding="utf-8"))
    definitions = schema["$defs"]
    by_type = {}
    for reference in definitions["Block"]["oneOf"]:
        block = definitions[reference["$ref"].rsplit("/", 1)[-1]]
        by_type[block["properties"]["type"]["const"]] = block

    families, blocks = catalogue()
    listed = {block_type for block_type, _, _, _ in blocks}
    if listed != set(by_type):
        raise PluginError(
            "the editor's catalogue and the flow schema list different blocks: "
            f"only in the catalogue {sorted(listed - set(by_type))}, "
            f"only in the schema {sorted(set(by_type) - listed)}"
        )

    lines = [
        "# Flow blocks",
        "",
        "Every block the flow designer offers, grouped as its palette groups them. A block's settings are",
        "the fields it carries in a flow document, and its output ports are where a cable can leave it.",
        "",
        "!!! note \"Generated\"",
        "    This page is built from the flow schema the engine validates against and from the designer's",
        "    block catalogue, so it describes exactly the release it was published with.",
        "",
    ]
    for family, family_name in families.items():
        members = [entry for entry in blocks if entry[2] == family]
        if not members:
            continue
        lines += [f"## {family_name}", ""]
        for block_type, name, _, summary in members:
            block = by_type[block_type]
            lines += [f"### {name}", "", f"`{block_type}`: {unescape(summary)}", ""]
            if block.get("description"):
                lines += [block["description"], ""]
            settings = [
                (key, value) for key, value in block.get("properties", {}).items() if key != "type"
            ]
            if settings:
                lines += ["**Settings**", ""]
                required = set(block.get("required", []))
                for key, value in settings:
                    lines += setting(key, value, key in required, definitions, 0)
                lines += [""]
    return "\n".join(lines) + "\n"


def unescape(text):
    return re.sub(r"\\(.)", r"\1", text)


def setting(key, value, required, definitions, depth):
    """One setting as a list item, with any nested fields or choices indented under it."""
    indent = "    " * depth
    kind, children = describe(value, definitions, depth + 1)
    parts = [f"`{key}`"]
    parts.append("(required)" if required else "(optional)")
    head = " ".join(parts)
    text = f"{indent}- {head}: {kind}."
    description = value.get("description") or referenced_description(value, definitions)
    if description:
        text += f" {description}"
    return [text] + children


def referenced_description(value, definitions):
    reference = value.get("$ref")
    if reference is None:
        return None
    name = reference.rsplit("/", 1)[-1]
    if name in ("Id",):
        return None
    return definitions[name].get("description")


def describe(value, definitions, depth):
    """A short phrase for a setting's type, and list items for anything nested in it."""
    indent = "    " * depth
    children = []
    if "$ref" in value:
        name = value["$ref"].rsplit("/", 1)[-1]
        target = definitions[name]
        if target.get("type") == "object":
            for key, child in target.get("properties", {}).items():
                children += setting(key, child, key in target.get("required", []), definitions, depth)
            return DEFINITION_NAMES.get(name, name), children
        return DEFINITION_NAMES.get(name, name), children
    if "const" in value:
        return f'`"{value["const"]}"`', children
    if "enum" in value:
        return "one of " + ", ".join(f'`"{option}"`' for option in value["enum"]), children
    if "oneOf" in value:
        alternatives = value["oneOf"]
        if all(alternative.get("type") == "object" for alternative in alternatives):
            for alternative in alternatives:
                properties = alternative.get("properties", {})
                discriminator = next(
                    ((key, child["const"]) for key, child in properties.items() if "const" in child),
                    None,
                )
                label = (
                    f'`{discriminator[0]}: "{discriminator[1]}"`' if discriminator else "an object"
                )
                line = f"{indent}- {label}"
                if alternative.get("description"):
                    line += f": {alternative['description']}"
                children.append(line)
                for key, child in properties.items():
                    if discriminator and key == discriminator[0]:
                        continue
                    children += setting(
                        key, child, key in alternative.get("required", []), definitions, depth + 1
                    )
            return "one of the forms below", children
        phrases = []
        for alternative in alternatives:
            phrase, nested = describe(alternative, definitions, depth)
            phrases.append(phrase)
            children += nested
        return " or ".join(phrases), children
    kind = value.get("type")
    if isinstance(kind, list):
        names = [plain_type(entry) for entry in kind if entry != "null"]
        phrase = " or ".join(names) + (" or null" if "null" in kind else "")
    elif kind == "array":
        item_phrase, item_children = describe(value.get("items", {}), definitions, depth)
        children += item_children
        phrase = f"list of {item_phrase}"
    elif kind == "object":
        for key, child in value.get("properties", {}).items():
            children += setting(key, child, key in value.get("required", []), definitions, depth)
        phrase = "object"
    else:
        phrase = plain_type(kind) if kind else "value"
    limits = []
    if "minimum" in value and "maximum" in value:
        limits.append(f"{value['minimum']} to {value['maximum']}")
    elif "minimum" in value:
        limits.append(f"at least {value['minimum']}")
    elif "maximum" in value:
        limits.append(f"at most {value['maximum']}")
    if "maxLength" in value:
        limits.append(f"up to {value['maxLength']} characters")
    if "default" in value:
        limits.append(f"default `{json.dumps(value['default'])}`")
    if limits:
        phrase += f" ({', '.join(limits)})"
    return phrase, children


def plain_type(kind):
    return {
        "string": "text",
        "integer": "whole number",
        "number": "number",
        "boolean": "true or false",
        "object": "object",
        "array": "list",
    }.get(kind, kind)
