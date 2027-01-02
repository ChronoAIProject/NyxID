#!/usr/bin/env python3
"""Require a checked contract on every Rust function in the rules module."""

import json
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path

ROOT = Path("crates/nyxid-programs/src/rules")
FORBIDDEN = re.compile(
    r"\b(?:assume\w*|admit|axiom|external\w*|verifier|uninterp|unsafe|exec|"
    r"todo|unimplemented|cfg|cfg_attr|include\w*|path|macro\w*|verus_verify|verus_only)\b"
)
FUNCTION = re.compile(r"\bfn\s+(\w+)")
GHOST = re.compile(r"#\[cfg\(verus_only\)\]\s+(verus|proof)!\s*\{")
CONTRACT = re.compile(
    r"#\[cfg_attr\(verus_only, verus_spec\(\w+\s*=>\s*ensures\s+"
    r"(?:(?!\)\)\]).)+\)\)\]\s*(?:pub\s+)?fn\s+(\w+)", re.S
)


def block_end(text, start, opening, closing):
    depth = 1
    for index in range(start, len(text)):
        depth += {opening: 1, closing: -1}.get(text[index], 0)
        if not depth:
            return index + 1
    raise ValueError(f"unclosed {opening}")


# An import can give a contract another meaning, and a macro can hold proof code.
NO_PLAIN_CODE = re.compile(r"#|\buse\b|\b(?!(?:matches|if|while|return)\b)\w+\s*!\s*[({\[]")
# A new name can change what a contract means, and an early exit can skip a proof.
ADDED = re.compile(r"['?]|\b(?:const|static|type|mod|struct|enum|union|trait|impl|extern|let|return|break|continue)\b")


def executable_body(text, start, end):
    """Locate an edit in the same restricted Rust subset as inventory()."""
    # Preserve offsets while hiding comments, whole proof blocks and all
    # attributes (including loop contracts nested inside a function body).
    def hide(match):
        if match.start() < end and start < match.end():
            raise ValueError("edit touches a comment")
        return " " * len(match[0])

    text = re.sub(r"//[^\n]*", hide, text)
    if re.search(r"""["']|/\*""", text):
        raise ValueError("unsupported literal or block comment")
    while True:
        ghost = GHOST.search(text)
        attr = re.search(r"#!?\[", text)
        if not attr:
            break
        if ghost and ghost.start() == attr.start():
            stop = block_end(text, ghost.end(), "{", "}")
        else:
            stop = block_end(text, attr.end(), "[", "]")
        if attr.start() < end and start < stop:
            raise ValueError("edit touches a contract or proof")
        text = text[:attr.start()] + " " * (stop - attr.start()) + text[stop:]

    if FORBIDDEN.search(text) or re.search(
            r"\b(requires|ensures|invariant\w*|decreases|spec|proof|verus|assert|reveal|hide)\b", text):
        raise ValueError("unexpected specification or proof in executable code")
    for function in FUNCTION.finditer(text):
        body = text.index("{", function.end()) + 1
        stop = block_end(text, body, "{", "}")
        if body <= start < stop - 1 and end <= stop:
            return text[:body], text[stop - 1:]
    raise ValueError("edit must be inside one executable function")


def check_edit(control, text):
    find, replace = control["find"], control["replace"]
    try:
        if not find or text.count(find) != 1 or find == replace:
            raise ValueError("expected one unique executable change")
        if NO_PLAIN_CODE.search(replace):
            raise ValueError("an edit adds no import, attribute or macro")
        if Counter(ADDED.findall(replace)) - Counter(ADDED.findall(find)):
            raise ValueError("an edit adds no item, variable, early exit, character or lifetime")
        start = text.index(find)
        original = executable_body(text, start, start + len(find))
        changed = text.replace(find, replace, 1)
        if executable_body(changed, start, start + len(replace)) != original:
            raise ValueError("edit changed the function boundary")
    except ValueError as error:
        sys.exit(f"{control['id']}: {error}")


def inventory(file, prefix):
    """Accept a small Rust subset so flags, macros or strings cannot hide a body."""
    source = re.sub(r"//.*", "", file.read_text())
    if '"' in source or "'" in source or "/*" in source:
        sys.exit(f"{file}: use line comments and keep literals containing delimiters out of rules")
    source = source.replace("#[cfg(verus_only)]\nuse vstd::prelude::*;", "")
    if file.name == "mod.rs":
        source = source.replace("#![cfg_attr(verus_only, feature(proc_macro_hygiene))]", "")

    proofs = set()
    while block := GHOST.search(source):
        end = block_end(source, block.end(), "{", "}")
        body = source[block.end():end - 1]
        if bad := FORBIDDEN.search(body):
            sys.exit(f"{file}: forbidden in proofs: {bad[0]}")
        if FUNCTION.findall(body) != re.findall(r"\b(?:spec|proof)\s+fn\s+(\w+)", body):
            sys.exit(f"{file}: move executable functions outside proof blocks")
        proofs.update(re.findall(r"\bproof\s+fn\s+(\w+)", body))
        source = source[:block.start()] + source[end:]

    rules = FUNCTION.findall(source)
    if rules != CONTRACT.findall(source) or len(set(rules)) != len(rules):
        sys.exit(f"{file}: each rule needs its own name and ensures clause")
    constants = re.findall(r"\bconst\s+(\w+)", source)
    source = source.replace("#[cfg_attr(verus_only, verus_verify)]", "")
    source = re.sub(r"#\[cfg_attr\(verus_only, verus_verify\(dual_spec\(\w+\)\)\)\]", "", source)
    source = source.replace("#[cfg_attr(verus_only, verus_spec(", "")
    source = re.sub(r"#\[derive\((?:Clone, Copy, )?Debug, PartialEq, Eq\)\]", "", source)
    source = source.replace("#[trigger]", "")
    if bad := FORBIDDEN.search(source) or re.search(r"#|\b(?!(?:matches|if|while|return)\b)\w+\s*!\s*[({\[]", source):
        sys.exit(f"{file}: unsupported rule syntax: {bad[0]}")
    modules = re.findall(r"\bmod\s+(\w+)\s*;", source)
    if len(modules) != len(re.findall(r"\bmod\b", source)) or (modules and file != ROOT / "mod.rs"):
        sys.exit(f"{file}: each module needs a file next to mod.rs")
    qualified = [{prefix + n for n in names} for names in (rules, proofs, constants)]
    return modules, *qualified


def check(report):
    lib = re.sub(r"//[^\n]*|/\*.*?\*/", "", (ROOT.parent / "lib.rs").read_text(), flags=re.S)
    if (len(re.findall(r"(?m)^pub mod rules;$", lib)) != 1
            or re.search(r"#\[[^]]*\]\s*pub mod rules;", lib)
            or (ROOT.parent / "rules.rs").exists()):
        sys.exit("lib.rs must compile the verified rules/mod.rs unconditionally")
    modules, rules, proofs, constants = inventory(ROOT / "mod.rs", "program_rules::")
    files = {ROOT / "mod.rs"}
    for module in modules:
        file = ROOT / f"{module}.rs"
        _, functions, lemmas, values = inventory(file, f"program_rules::{module}::")
        files.add(file)
        rules.update(functions)
        proofs.update(lemmas)
        constants.update(values)
    if files != set(ROOT.rglob("*.rs")):
        sys.exit("unverified source file in rules")
    result = report["verification-results"]
    if (not result["success"] or result["errors"] or not result["is-verifying-entire-crate"]
            or not rules or not proofs):
        sys.exit("Verus must successfully verify the entire rules module")
    if missing := (rules | proofs | constants) - report["func-details"].keys():
        sys.exit(f"Verus skipped {sorted(missing)}")
    if result["verified"] < len(rules | proofs):
        sys.exit("fewer verified functions than rules and proofs")
    for label, names in (("rules", rules), ("proofs", proofs)):
        print(f"Verified {len(names)} {label}: " + ", ".join(sorted(n.split("::")[-1] for n in names)))
    return {"rules": sorted(rules), "lemmas": sorted(proofs)}


def read_controls(path):
    """Python keeps only the last of two equal keys, so a control could get lost."""
    def unique(pairs):
        found = dict(pairs)
        if len(found) != len(pairs):
            names = [name for name, _ in pairs]
            sys.exit(f"Duplicate key in {path.name}: {next(n for n in names if names.count(n) > 1)}")
        return found
    return json.loads(path.read_text(), object_pairs_hook=unique)


def challenge(work):
    # OpenChrono v0.5.7 reports a count only. Give it one named control
    # per invocation, recording the ID only after that control succeeds.
    crate = work / "crate"
    manifest = read_controls(crate / "proof-controls.json")
    config = crate / "one-control.json"
    verified = []
    for control in manifest["proof_controls"]:
        config.write_text(json.dumps({**manifest, "proof_controls": [control]}))
        output = subprocess.run([work / "openchrono", "gates", "proof-controls",
                                 "--root", crate, "--config", config.name],
                                stdout=subprocess.PIPE, text=True)
        if output.returncode:
            sys.exit(f"{control['id']}: {output.stdout}")
        result = json.loads(output.stdout)
        if result["status"] != "passed" or result["results"]["proof_controls"]["controls_verified"] != 1:
            sys.exit(f"{control['id']}: expected one verified control")
        verified.append(control["id"])
    (work / "controls.json").write_text(json.dumps(verified))


if __name__ == "__main__":
    if sys.argv[2:3] == ["--controls"]:
        work = Path(sys.argv[3])
        ROOT = work / "crate/src/rules"
    coverage = check(json.loads(Path(sys.argv[1]).read_text()))
    if sys.argv[2:3] == ["--controls"]:
        (work / "coverage.json").write_text(json.dumps(coverage))
        challenge(work)
    elif len(sys.argv) == 3:
        Path(sys.argv[2]).write_text(json.dumps(coverage))
