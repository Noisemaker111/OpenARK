# OpenARK memory and handoff fact-check

## What the sources support

- **Standing instructions and agent-written notes.** Codex documents building an instruction chain at startup from the project root to the working directory. Claude Code documents that sessions begin with fresh context, and that auto memory initially loads up to the first 200 lines or 25 KB of `MEMORY.md`. OpenARK already has standing repository instructions and a canonical track board. [Codex instructions](https://learn.chatgpt.com/docs/agent-configuration/agents-md) · [Claude Code memory](https://code.claude.com/docs/en/memory)
- **On-demand retrieval.** Anthropic describes retaining “lightweight identifiers (file paths, stored queries, web links, etc.)” and using tools to load data at runtime. Sourcegraph documents Cody retrieving context from codebases. This supports keeping file pointers and using `openark pack` at the point of need. [Anthropic context engineering](https://www.anthropic.com/research/effective-context-engineering-for-ai-agents) · [Sourcegraph Cody context](https://sourcegraph.com/docs/cody/core-concepts/context)
- **Compaction and handoffs solve different scope problems.** OpenAI documents reducing a conversation's context size while preserving state for subsequent turns. Anthropic's production research system describes saving completed work to external memory, carrying it forward into fresh subagents and letting workers pass lightweight pointers to persistent artifacts. OpenARK's checkpoint works through Git and the CLI, independent of conversation compaction. [OpenAI compaction](https://developers.openai.com/api/docs/guides/compaction) · [Anthropic multi-agent research system](https://www.anthropic.com/research/multi-agent-research-system)
- **Decision records for significant choices.** AWS ADR guidance describes recording a choice, its context, and its consequences. This supports keeping the rationale at the owning project source. It does not establish company-wide Google or Amazon practice, or require an additional append-only OpenARK log. [AWS ADR process](https://docs.aws.amazon.com/prescriptive-guidance/latest/architectural-decision-records/adr-process.html)

## What changed

The previous proposal treated a generated snapshot index and an additional
decision log as necessary. OpenARK already retrieves code facts on demand,
and project decisions belong with the board, owning code, tests or docs.
The gap was saving the state of unfinished work and handing it to a new session.
The vendor material documents specific implementations. It does not establish
industry-wide adoption or quantify the expected reduction in OpenARK calls,
latency or tokens. The earlier claim that a provider switch lost 403 items
was not verified here.

`openark handoff` reads the current scope and constraint from `STATE.md` and
uses the current Git worktree for checkpoints. It returns the checkout and
saved HEAD and flags changed track scope or HEAD. A brief carries references
to authoritative evidence. A checkout match alone does not verify that
evidence, and uncommitted changes can exist at the same HEAD.

See [Start or resume a track](../../../docs/CLI.md#start-or-resume-a-track) for the workflow.

## Verification

In an isolated ASA worktree, `openark handoff 2 2` read the actual live-pass
track and its frozen-code boundary. A checkpoint pointed to the shared ABI
source, the offline FFI evidence referenced by `d6a9ed5`, and the remaining
live receipt check. A second CLI process returned the saved Markdown exactly.
The paired ASE shim read the same board row with its own Git HEAD and no ASA
checkpoint. An unknown track exited with code 2. The CLI regression test
also covers dry run, completed tracks, and a changed HEAD.
