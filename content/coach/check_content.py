#!/usr/bin/env python3
"""Validate the Mix Coach content library against the schema in README.md.

Usage:  python3 content/coach/check_content.py
Exit code 0 when everything passes; prints every problem otherwise.
Requires Python 3.11+ (tomllib). No third-party dependencies.
"""
from __future__ import annotations

import re
import sys
import tomllib
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parent
AXES = ["dead_air", "gain_match", "clipping", "beat_drift", "phrase_alignment", "key_clash"]
MIN_TIPS_PER_AXIS = 8
BANNED = {"\u2014": "em dash", "\u2013": "en dash"}
VAR_RE = re.compile(r"\{([a-z_]+)\}")
ID_RE = re.compile(r"^[a-z0-9_]+(\.[a-z0-9_]+)+$")

errors: list[str] = []


def err(where: str, msg: str) -> None:
    errors.append(f"{where}: {msg}")


def load(path: Path) -> dict:
    with path.open("rb") as f:
        return tomllib.load(f)


def walk_strings(obj, where):
    if isinstance(obj, str):
        yield where, obj
    elif isinstance(obj, dict):
        for k, v in obj.items():
            yield from walk_strings(v, f"{where}.{k}")
    elif isinstance(obj, list):
        for i, v in enumerate(obj):
            yield from walk_strings(v, f"{where}[{i}]")


def sentences(text: str) -> int:
    # Count sentence-ending punctuation; template vars and decimals are safe
    # because values are substituted later and never contain ". " here.
    return len(re.findall(r"[.!?](\s|$)", text.strip()))


def check_banned(doc: dict, fname: str) -> None:
    for where, s in walk_strings(doc, fname):
        for ch, name in BANNED.items():
            if ch in s:
                err(where, f"contains {name}")


def check_scale() -> set[str]:
    doc = load(ROOT / "scale.toml")
    check_banned(doc, "scale.toml")
    for key in ("severity", "set_band"):
        bands = sorted(doc[key], key=lambda b: b["min_score"])
        expect = 0
        for b in bands:
            if b["min_score"] != expect:
                err("scale.toml", f"{key} {b['id']} starts at {b['min_score']}, expected {expect}")
            expect = b["max_score"] + 1
        if expect != 101:
            err("scale.toml", f"{key} bands do not end at 100")
    for b in doc["set_band"]:
        for field in ("id", "headline", "body"):
            if not b.get(field):
                err("scale.toml", f"set_band missing {field}")
    for axis in AXES:
        if axis not in doc.get("metric_hints", {}):
            err("scale.toml", f"metric_hints missing {axis}")
    return {b["id"] for b in doc["severity"]}


def check_axes() -> None:
    doc = load(ROOT / "axes.toml")
    check_banned(doc, "axes.toml")
    ids = [a["id"] for a in doc["axis"]]
    if ids != AXES:
        err("axes.toml", f"axis ids {ids} != {AXES}")


def check_tips(severities: set[str]) -> dict[str, Counter]:
    counts: dict[str, Counter] = {}
    seen: set[str] = set()
    for axis in AXES:
        path = ROOT / "tips" / f"{axis}.toml"
        doc = load(path)
        fname = f"tips/{axis}.toml"
        check_banned(doc, fname)
        if doc.get("axis") != axis:
            err(fname, f"top-level axis = {doc.get('axis')!r}")
        c: Counter = Counter()
        for tip in doc.get("tip", []):
            tid = tip.get("id", "<missing id>")
            w = f"{fname} {tid}"
            for field in ("id", "severity", "context", "title", "what_happened", "fix"):
                if not tip.get(field):
                    err(w, f"missing {field}")
            if tid in seen:
                err(w, "duplicate id")
            seen.add(tid)
            parts = tid.split(".")
            if len(parts) != 3 or parts[0] != axis or parts[1] != tip.get("severity") or not ID_RE.match(tid):
                err(w, "id must be <axis>.<severity>.<slug>")
            if tip.get("severity") not in severities:
                err(w, f"unknown severity {tip.get('severity')!r}")
            title = tip.get("title", "")
            if len(title.split()) > 8:
                err(w, f"title has {len(title.split())} words (max 8)")
            if VAR_RE.search(title):
                err(w, "title must not contain template vars")
            for field in ("what_happened", "fix", "drill"):
                if field in tip:
                    n = sentences(tip[field])
                    if not 1 <= n <= 3:
                        err(w, f"{field} has {n} sentences (want 1 to 3)")
            used = set()
            for field in ("what_happened", "fix", "drill"):
                used |= set(VAR_RE.findall(tip.get(field, "")))
            declared = set(tip.get("vars", []))
            if used != declared:
                err(w, f"vars declared {sorted(declared)} but used {sorted(used)}")
            c[tip.get("severity")] += 1
        total = sum(c.values())
        if total < MIN_TIPS_PER_AXIS:
            err(fname, f"only {total} tips (min {MIN_TIPS_PER_AXIS})")
        for s in severities:
            if c[s] == 0:
                err(fname, f"no tips for severity {s}")
        counts[axis] = c
    return counts


PRACTICE_MODES = {"drill", "free", "guided"}
DRILLS = {"loop", "tempo_ladder", "blind"}
PASS_BANDS = {"none", "mild", "any"}
MAX_REPS = 8  # wheelsync-coach drill::MAX_REPS


def check_practice(w: str, les: dict) -> None:
    """`[lesson.practice]`: how a lesson is practised and passed (see README)."""
    p = les.get("practice")
    scored = les.get("scored_by", [])
    if p is None:
        if scored:
            err(w, "scored_by set but no [lesson.practice]")
        return
    allowed = {"mode", "drill", "reps", "pass_band", "pass_count", "axes"}
    for k in p:
        if k not in allowed:
            err(w, f"practice: unknown field {k}")
    mode = p.get("mode")
    if mode not in PRACTICE_MODES:
        err(w, f"practice: mode {mode!r} not in {sorted(PRACTICE_MODES)}")
    if not scored:
        err(w, "practice needs scored_by axes")
    if p.get("pass_band") not in PASS_BANDS:
        err(w, f"practice: pass_band {p.get('pass_band')!r} not in {sorted(PASS_BANDS)}")
    count = p.get("pass_count")
    if not isinstance(count, int) or count < 1:
        err(w, "practice: pass_count must be a positive integer")
    for a in p.get("axes", []):
        if a not in scored:
            err(w, f"practice: axes entry {a} not in the lesson's scored_by")
    if mode == "drill":
        if p.get("drill") not in DRILLS:
            err(w, f"practice: drill {p.get('drill')!r} not in {sorted(DRILLS)}")
        reps = p.get("reps")
        if not isinstance(reps, int) or not 1 <= reps <= MAX_REPS:
            err(w, f"practice: reps must be 1 to {MAX_REPS}")
        elif isinstance(count, int) and count > reps:
            err(w, "practice: pass_count exceeds reps")
    else:
        for k in ("drill", "reps"):
            if k in p:
                err(w, f"practice: {k} only applies to drill mode")


guided_total = [0]


def check_curriculum() -> list[tuple[str, str, int]]:
    packs = []
    files = sorted((ROOT / "curriculum").glob("*.toml"))
    if len(files) != 8:
        err("curriculum", f"expected 8 packs, found {len(files)}")
    lesson_ids: set[str] = set()
    for path in files:
        fname = f"curriculum/{path.name}"
        doc = load(path)
        check_banned(doc, fname)
        pack = doc.get("pack", {})
        for field in ("id", "order", "name", "blurb", "skills"):
            if field not in pack:
                err(fname, f"pack missing {field}")
        names = pack.get("skill_names")
        if names is not None and len(names) != len(pack.get("skills", [])):
            err(fname, "skill_names must match skills one to one")
        n = sentences(pack.get("blurb", ""))
        if not 2 <= n <= 3:
            err(fname, f"blurb has {n} sentences (want 2 to 3)")
        for a in pack.get("scored_by", []):
            if a not in AXES:
                err(fname, f"pack scored_by unknown axis {a}")
        lessons = doc.get("lesson", [])
        if not 5 <= len(lessons) <= 10:
            err(fname, f"{len(lessons)} lessons (want 5 to 10)")
        for les in lessons:
            lid = les.get("id", "<missing id>")
            w = f"{fname} {lid}"
            for field in ("id", "title", "objective", "skill", "intro", "body"):
                if not les.get(field):
                    err(w, f"missing {field}")
            if not lid.startswith(pack.get("id", "?") + "."):
                err(w, "lesson id must start with pack id")
            if lid in lesson_ids:
                err(w, "duplicate lesson id")
            lesson_ids.add(lid)
            if les.get("skill") not in pack.get("skills", []):
                err(w, f"skill {les.get('skill')!r} not in pack skills")
            if sentences(les.get("objective", "")) != 1:
                err(w, "objective must be one sentence")
            n = sentences(les.get("intro", ""))
            if not 2 <= n <= 3:
                err(w, f"intro has {n} sentences (want 2 to 3)")
            for a in les.get("scored_by", []):
                if a not in AXES:
                    err(w, f"scored_by unknown axis {a}")
            check_practice(w, les)
        guided = sum(
            1 for les in lessons if les.get("practice", {}).get("mode") == "guided"
        )
        guided_total[0] += guided
        packs.append((pack.get("id", "?"), pack.get("name", "?"), len(lessons)))
    if guided_total[0] != 1:
        err("curriculum", f"{guided_total[0]} guided lessons (want exactly 1)")
    return packs


def check_onboarding() -> None:
    doc = load(ROOT / "onboarding.toml")
    check_banned(doc, "onboarding.toml")
    n = len(doc.get("first_mix", {}).get("lines", []))
    if not 3 <= n <= 5:
        err("onboarding.toml", f"first_mix has {n} lines (want 3 to 5)")


def main() -> int:
    severities = check_scale()
    check_axes()
    counts = check_tips(severities)
    packs = check_curriculum()
    check_onboarding()

    print("Tips per axis:")
    for axis, c in counts.items():
        detail = ", ".join(f"{s}={c[s]}" for s in ("none", "mild", "bad"))
        print(f"  {axis:17} {sum(c.values()):3}  ({detail})")
    print(f"  {'total':17} {sum(sum(c.values()) for c in counts.values()):3}")
    print("Curriculum packs:")
    for pid, name, n in packs:
        print(f"  {pid:18} {n:2} lessons  {name}")

    if errors:
        print(f"\n{len(errors)} problem(s):")
        for e in errors:
            print(f"  - {e}")
        return 1
    print("\nAll content checks passed.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
