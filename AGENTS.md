# Agent rules for vana-client

vana-client is retail-parity first. Read the topic you are working on:

- [Retail parity](docs/agents/retail-parity.md): match retail, cite address and build, the decompile over LSB.
- [Core or mod](docs/agents/core-or-mod.md): what goes in core, what ships as a mod, what needs clearing first.
- [MODLOG fragments](docs/agents/modlog.md): where RE findings go and what a fragment holds.
- [Branches, commits and PRs](docs/agents/pull-requests.md): topic branches, attribution, dependencies.
- [Checks and tests](docs/agents/checks.md): what must pass before a push; never fake a test.
- [Code style](docs/agents/code-style.md): comments, spelling, short top-level docs.
- [Reviewing PRs](docs/agents/reviews.md): how to write review findings.

Enforced for Claude Code by `.claude/settings.json` (which also loads this file at session start):

- Force pushes are blocked (`--force-with-lease` is allowed).
- Pushes to `master`, tag pushes, PR merges and release changes ask first.

The hook runs `python3`. Where that isn't on the path (often on Windows), it can't run and these rules aren't enforced:
follow them by hand.
