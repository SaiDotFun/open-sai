# The Sai Agent Skill Is Edited in Jiyuu and Bundled

## Status

Implemented

## Context

The CLI needs a version of the Sai agent skill it can show and install
offline. Agents also need to open the exact source of that copy or choose
another revision.

## Decision

Edit the Sai agent skill under `ai-skills/sai/` in Unique-Divine/jiyuu.
Run the `scripts/sync_skill.py` script to copy it into `skills/sai/` in
open-sai. The script records the upstream commit in `skills/sai/.source.json`,
and the Rust build embeds the copy.
[SaiDotFun/open-sai#324](https://github.com/SaiDotFun/open-sai/pull/324)

## Consequences

Changes to `skills/sai/` come through the sync script. Use `sai skill source`
to find the pinned and latest source links. The commands `sai skill show` and
`sai skill install` use the bundled copy by default. With `--ref`, both read
from the public Jiyuu repository at the requested branch, tag, or commit.
[SaiDotFun/open-sai#319](https://github.com/SaiDotFun/open-sai/pull/319)
