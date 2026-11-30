#!/usr/bin/env python3
"""Tests for guard.py: python3 .claude/hooks/test_guard.py (run inside a git checkout)."""
import json
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
GUARD = os.path.join(HERE, "guard.py")
CWD = os.getcwd()


def run(tool, **inp):
    out = subprocess.run([sys.executable, GUARD], input=json.dumps({"tool_name": tool, "tool_input": inp, "cwd": CWD}),
                         capture_output=True, text=True, check=True).stdout
    return json.loads(out)["hookSpecificOutput"]["permissionDecision"] if out else "allow"


CASES = [
    ("Write", {"file_path": "/tmp/x.txt"}, "allow"),
    ("Bash", {"command": "git push origin develop"}, "allow"),
    ("Bash", {"command": "git push -u origin claude/topic"}, "allow"),
    ("Bash", {"command": "git push origin master"}, "ask"),
    ("Bash", {"command": "git push origin HEAD:master"}, "ask"),
    ("Bash", {"command": "git -C ../x push --force origin +master"}, "deny"),
    ("Bash", {"command": "cd x && git push upstream HEAD:refs/heads/master"}, "ask"),
    ("Bash", {"command": "git push origin :master"}, "ask"),
    ("Bash", {"command": "git push --all origin"}, "deny"),
    ("Bash", {"command": "git push upstream HEAD:fix/some-pr-branch"}, "allow"),
    ("Bash", {"command": "git push origin v1.2.3:refs/tags/v1.2.3"}, "ask"),
    ("Bash", {"command": "git push --follow-tags origin claude/x"}, "ask"),
    ("Bash", {"command": "gh pr merge 12 --squash"}, "ask"),
    ("Bash", {"command": "git push --force origin claude/x"}, "deny"),
    ("Bash", {"command": "git push -uf origin claude/x"}, "deny"),
    ("Bash", {"command": "git push origin +claude/x"}, "deny"),
    ("Bash", {"command": "git push origin v1.0:refs/tags/v1.0 master"}, "ask"),
    ("Bash", {"command": "git push --tags --force origin claude/x"}, "deny"),
    ("Bash", {"command": "gh pr merge 1; git push --force origin claude/x"}, "deny"),
    ("Bash", {"command": "git push origin master && git push --all origin"}, "deny"),
    ("Bash", {"command": "git push --force-with-lease origin claude/x"}, "allow"),
    ("Bash", {"command": "gh api -X PUT repos/a/b/pulls/5/merge"}, "ask"),
    ("Bash", {"command": "gh release create v1.0.0"}, "ask"),
    ("Bash", {"command": "gh pr view 12 --json state"}, "allow"),
    ("Bash", {"command": "git commit -m 'merge develop' && git log"}, "allow"),
]

fails = 0
for tool, inp, want in CASES:
    got = run(tool, **inp)
    if got != want:
        fails += 1
        print(f"FAIL {tool} {inp}: got {got}, want {want}")
print(f"{len(CASES) - fails}/{len(CASES)} pass")
sys.exit(1 if fails else 0)
