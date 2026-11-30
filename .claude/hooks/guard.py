#!/usr/bin/env python3
"""PreToolUse guard for agent sessions (rules in AGENTS.md).

Denies: force pushes (--force-with-lease is allowed), git push --all / --mirror.
Asks first: git pushes to master, tag pushes, gh pr merge, merge API calls, gh release changes.
"""
import json
import re
import shlex
import subprocess
import sys

PROTECTED = {"master"}
SEP = re.compile(r"&&|\|\||[;|\n&()`]|\$\(")


ASKS = []


def decide(kind, reason):
    """A deny ends the check at once; an ask waits, so a deny later in the command wins."""
    if kind == "ask":
        ASKS.append(reason)
        return
    emit(kind, reason)


def emit(kind, reason):
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": kind,
        "permissionDecisionReason": reason,
    }}))
    sys.exit(0)


def git(cwd, *args):
    r = subprocess.run(["git", "-C", cwd, *args], capture_output=True, text=True)
    return r.stdout.strip() if r.returncode == 0 else ""


def segments(cmd):
    for part in SEP.split(cmd):
        try:
            toks = shlex.split(part, comments=True)
        except ValueError:
            toks = part.split()
        while toks and re.match(r"^\w+=", toks[0]):
            toks.pop(0)
        while toks and toks[0] in ("sudo", "env", "command", "exec", "time", "nice"):
            toks.pop(0)
        if toks:
            yield toks


def check_push(args, cwd):
    """args: tokens after `push`."""
    pos, flags = [], set()
    it = iter(args)
    for a in it:
        if a in ("-o", "--push-option", "--repo", "--receive-pack", "--exec"):
            next(it, None)
        elif a.startswith("-"):
            flags.add(a.split("=")[0])
        else:
            pos.append(a)
    if flags & {"-f", "--force"} or any(re.fullmatch(r"-[a-zA-Z]*f[a-zA-Z]*", f) for f in flags) or any(
            p.startswith("+") for p in pos[1:]):
        decide("deny", "Force push. Merge master into the branch instead; --force-with-lease is allowed (AGENTS.md).")
    if flags & {"--all", "--mirror", "--branches"}:
        decide("deny", "git push --all/--mirror reaches master; push one topic branch.")
    if flags & {"--tags", "--follow-tags"}:
        decide("ask", "Pushing tags publishes a release point; needs the maintainer's OK.")
    current = git(cwd, "rev-parse", "--abbrev-ref", "HEAD")
    refspecs = pos[1:]
    if not refspecs:
        refspecs = [current]
    for spec in refspecs:
        spec = spec.lstrip("+")
        src, _, dst = spec.partition(":")
        dst = dst or src
        if dst == "HEAD":
            dst = current
        if dst.startswith("refs/tags/") or (not dst.startswith("refs/") and git(cwd, "show-ref", "--verify", "refs/tags/" + dst)):
            decide("ask", f"Pushing tag {dst} needs the maintainer's OK.")
        name = dst.removeprefix("refs/heads/")
        if name in PROTECTED:
            decide("ask", f"Direct push to '{name}' needs the maintainer's OK. Otherwise push a topic branch and open a PR (AGENTS.md).")


def check_bash(cmd, cwd):
    for toks in segments(cmd):
        prog = toks[0].rsplit("/", 1)[-1]
        if prog == "git":
            i, gcwd = 1, cwd
            while i < len(toks) and toks[i].startswith("-"):
                if toks[i] in ("-C", "-c") and i + 1 < len(toks):
                    if toks[i] == "-C":
                        gcwd = toks[i + 1]
                    i += 1
                i += 1
            if i < len(toks) and toks[i] == "push":
                check_push(toks[i + 1:], gcwd)
        elif prog == "gh" and len(toks) > 2:
            sub = toks[1:3]
            if sub == ["pr", "merge"]:
                decide("ask", "Merging a PR needs the maintainer's OK.")
            if toks[1] == "release" and toks[2] in ("create", "edit", "upload", "delete"):
                decide("ask", "Release changes need the maintainer's OK.")
            if toks[1] == "api" and any(re.search(r"/pulls/\d+/merge\b", t) for t in toks):
                decide("ask", "Merging a PR needs the maintainer's OK.")


def main():
    data = json.load(sys.stdin)
    tool, inp = data.get("tool_name", ""), data.get("tool_input", {})
    cwd = data.get("cwd") or "."
    if tool == "Bash":
        check_bash(inp.get("command", ""), cwd)
    if ASKS:
        emit("ask", " ".join(dict.fromkeys(ASKS)))


if __name__ == "__main__":
    main()
