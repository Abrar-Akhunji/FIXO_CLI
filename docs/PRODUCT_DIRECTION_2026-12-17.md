# FIXO CLI | Product direction and restart plan

> Historical planning memo. The Rust rewrite has since landed as a separate preview. See the [native guide](migration/README.md) and [measured baseline](migration/live-baseline.md) for current status.

**17 December 2026 · Decision memo · Based on v1.1.1 plus the local work in progress**

For the next six weeks, **keep TypeScript**. Make FIXO the tool a maintainer opens when an agent leaves a patch they cannot confidently merge. Start with one reproducible failure in a JavaScript or TypeScript repository. Preserve the developer’s existing edits, isolate the remaining fix, and show the smallest patch you could verify within the agreed budget. Let developers try this alongside their existing assistant, with no account or model key for the first check.

The key question is whether a maintainer will repeatedly run FIXO on real changes because it cuts review and recovery time without missing regressions. A larger feature list, a new language and a high test count cannot answer that question.

## 1. Where work stopped

| Evidence | What it establishes |
| --- | --- |
| [GitHub main at 53ecc47](https://github.com/Abrar-Akhunji/FIXO_CLI/commit/53ecc4710df90b6606d20685c7001e4cb812be4d) and [npm metadata](https://registry.npmjs.org/fixo-cli/1.1.1) | v1.1.1, 8 October 2026. The preceding [feature commit](https://github.com/Abrar-Akhunji/FIXO_CLI/commit/5fd04fb1b60871d2bee4124b67949944e766b238) improved the interactive UI, input, dialogs and provider routing. GitHub searches returned no open issues or PRs. |
| Local state before this memo | 29 modified files (+739/−491 lines) plus three untracked files. Preserve [plan-workflow.ts](../src/agent/plan-workflow.ts), [plan-workflow.test.ts](../src/__tests__/plan-workflow.test.ts) and [execution-safety.test.ts](../src/__tests__/execution-safety.test.ts) with the changes that import them. The package version still reads 1.1.1. |
| [Unreleased changes](../CHANGELOG.md#unreleased) | PLAN restricts tools. Asking about a finding stays in the conversation. Explicit planning gathers source evidence, saves the researched text, supports revision and requires human approval before BUILD. Cancellation, rejected reviews and preservation of existing edits have new coverage. This work has yet to ship. |
| [Last GitHub CI run](https://github.com/Abrar-Akhunji/FIXO_CLI/actions/runs/37807254210) | Three of four jobs passed. [Ubuntu / Node 22](https://github.com/Abrar-Akhunji/FIXO_CLI/actions/runs/37807254210/job/113414654737) raised an uncaught deserialization error inside Node's test runner for completion-contract.test.ts. The log does not establish the root cause. Reproduce separately from the product defects below. |
| Local validation on macOS, Node 24.14.0 | Isolated copy of the working files using the installed dependencies. Build, lint, vendor WASM checks, pack, help and version succeeded. **842 passed, 0 failed, 2 skipped** out of 844. One skip was for an unsupported platform case that did not apply, the other for a host restriction on nested sandbox execution. No fresh dependency install, live-model accuracy run or complete terminal compatibility pass. |
| [npm downloads, 16 Nov–15 Dec](https://api.npmjs.org/downloads/point/2026-11-16:2026-12-15/fixo-cli) | 259 downloads over 30 days. Downloads include repeat and automated installs. Active developers, retention, completed tasks and willingness to pay remain unknown. |

The [July stabilization plan](STABILIZATION_PLAN.md) flags itself as historical. Start with the current [completion tests](../src/__tests__/completion-contract.test.ts) and [CI matrix](../.github/workflows/ci.yml). Reusing July's unchecked list would schedule fixes that already exist.

### What to keep

- **A working agent.** The [CLI](../src/index.ts) and [interactive prompt](../src/ui/prompt.ts) route tasks through [task-router](../src/agent/task-router.ts). The current branch keeps research and approved plans on the conversational path. Complex builds can use [workers](../src/agent/agent-pool.ts). Direct model choice, optional proxy routing and interruption handling already exist.
- **Repository context.** [Repository maps](../src/agent/repo-map.ts), [parsers](../src/agent/parser-adapter.ts), [project memory](../src/project-memory.ts), workspace controls and project rules are useful for selecting likely files and tests. Reading a file is evidence of inspection only.
- **Recovery primitives.** [TaskSession](../src/runtime/task-session.ts) records runs, changes and file hashes. Its undo path already refuses a changed file. [Session snapshots](../src/runtime/session-snapshots.ts) and [the CLI's resume and rewind semantics](v1.md#headless-completion) give a starting point. A saved transcript alone cannot establish whether the checked patch is still on disk.
- **A distinction worth keeping.** User approval, a successful process exit, a completed task and a validated change are four distinct events. FIXO already records parts of all four. Make them visible together.

## 2. The release blocker I reproduced

I used disposable Node projects, stubbed model replies and real file writes and child processes. I ran the one-shot and plan cases through the locally packed CLI entry point. The explicit BUILD cases called the single-agent loop. I then ran the fixture's test command independently. The six non-plan observations also reproduced on a separate build of the Git tag. These deliberately constructed cases show what can go wrong. Their frequency in real use is unknown.

| Scenario | Current observation | Required behavior |
| --- | --- | --- |
| One-shot writes a file, test exits 1 | `done`, exit 0 | Incomplete, failing command shown |
| Same write in explicit BUILD | Incomplete, exit 1 after bounded repair | Keep this control |
| BUILD has a passing typecheck listed before a failing test, with `checkCommand` set to `npm test` | `done`, exit 0 | Run the approved required check and show failure |
| File changed, no test or build command | `done`, exit 0 | Clearly mark as unverified |
| “Add a short note”, model replies without acting | `done`, exit 0, no edit | Ask for clarification or report incomplete unless the requested state already exists and was checked |
| Planning reply asks a question, no phases | `plan-only`, exit 0, no saved plan | Needs input, no claim of a saved plan |
| Valid phased plan | `plan-only`, exit 0, plan saved | Distinguish plan saved from build completed |
| BUILD writes and the test passes | `done`, exit 0 | Keep success for the checks actually run |

**Reproduction.** The companion `fixo-completion-check.mjs` runs these eight cases offline. From an already built FIXO checkout, run `node /path/to/fixo-completion-check.mjs` with Node 24 and npm on the path. The script uses the current `dist/`, so rebuild it after changes. It prints observations and controls. For CI, convert the observations to explicit assertions and let any difference fail the job.

For a minimal independent reproduction, put `typecheck` before `test` in a disposable package's scripts. Have the first command exit 0 and the second exit 1. Use the mock write from [the failing-check test](../src/__tests__/completion-contract.test.ts#L193) with `checkCommand` set to `npm test`. Compare FIXO's final line with the exit code of a separate `npm test`. Then reverse script order and repeat.

**Why these happen**

1. [One-shot construction](../src/index.ts#L555) omits the mode. The [automatic verifier](../src/agent/auto-verifier.ts#L37) only runs for explicit BUILD. Normalize intent once after recognizing PLAN and read-only requests. Use the same final check for workers, resumed tasks and interactive runs.
2. [Project discovery](../src/project-memory.ts#L49) collects matching script names in declaration order. [The runner](../src/test-runner.ts#L7) picks the first test-like script or build. The configured command reaches [the prompt](../src/agent/single-agent.ts#L340), while the [automatic call](../src/agent/single-agent.ts#L998) passes only the working directory. Prefer a trusted, explicit check policy. If detection is ambiguous, present the proposed checks before running them.
3. [Output classification](../src/agent/auto-verifier.ts#L69) searches a formatted string. In a separate local probe, a process that printed `Status: 0` and exited 1 was classified as passing. Preserve the numeric exit code, signal, timeout, spawn error and duration separately from text. Let zero repair attempts mean “check once, never retry”.
4. [The no-action test](../src/__tests__/completion-contract.test.ts#L164) actually expects success for a requested edit with no action. Split chat from mutation fixtures. [The plan parser](../src/agent/plan-workflow.ts#L32) can decline to save a reply, but [the CLI](../src/index.ts#L613) prints the planning status from intent and success. Derive it from the saved artifact. Align [exit documentation](../src/runtime/headless-contract.ts) with actual behavior.

**Proposed compatibility policy**

Keep the existing text format for scripts during the patch release, with real failed required checks exiting nonzero. Introduce versioned JSON with separate `task`, `verification`, `planSaved` and `reason` fields. In a new strict verification command, only passing required checks on the current patch return zero. Document and test the exit behavior of questions, saved plans, skipped checks and missing evidence before changing any legacy default.

## 3. Market evidence

**Start with what developers already do.** In the [2026 Stack Overflow AI survey](https://survey.stackoverflow.co/2026/ai/data), 13,162 people answered the multi-select validation question. 76.5% run AI output locally, 63.9% check it against their repository and 53.0% inspect tests or security implications. Only 9.6% selected using it as-is. [JetBrains' 2026 research](https://devecosystem.jetbrains.com/artificial-intelligence) reports productivity gains alongside more review and correction. Reducing that work is a plausible opportunity. Neither survey measures demand for FIXO.

| Signal from developers | What to test in FIXO |
| --- | --- |
| [Reddit review fatigue](https://www.reddit.com/r/ChatGPTCoding/comments/1xit1hg/my_bottleneck_moved_from_writing_code_to/) and [small requests producing wide diffs](https://www.reddit.com/r/codex/comments/1vf5elq/how_do_you_stop_codexclaude_from_overengineering/) | Show the failing behavior, test and affected functions first. Suggest a smaller candidate patch. Pause before expanding scope. |
| [A user describes tests claimed but never run](https://www.reddit.com/r/ClaudeAI/comments/1yk21cn/your_agents_summary_is_not_evidence_i_started/) | Always attach command, outcome and revision to a claim. The author promotes a related product, so weight this anecdote lightly. The local reproductions above independently justify the fix. |
| [A Codex compaction report](https://github.com/openai/codex/issues/38931), [OpenCode cache-cost discussion](https://www.reddit.com/r/opencode/comments/1vun6em/opencode_compaction_misses_the_entire_cache/) and [an Antigravity CLI interruption](https://www.reddit.com/r/GoogleAntigravityCLI/comments/1v5bhwq/unable_to_complete_agycli_task_due_to_an_error/) | Persist the exact objective, last verified revision, failing command, remaining budget and next action outside compressed model history. Resume only after checking for drift. |
| [Hacker News discussion of cross-model review](https://news.ycombinator.com/item?id=50122951) and [Karpathy's X notes](https://x.com/karpathy/status/2015883857489522876), via a [public summary](https://aidev.wiki-wise.com/karpathy-claude-coding-notes.html) | Let reviewers see assumptions and unsolicited edits. Make a second model optional and measure its value against deterministic checks. |

These are selected reports, some from tool builders, with no reliable denominator. They identify scenarios to test. They cannot rank vendors or establish that reported problems remain open. Direct X access was unavailable, so the X observation is secondary and carries little weight.

### Competitive choices

| Reference | Existing strength to learn from | FIXO decision |
| --- | --- | --- |
| [Claude Code](https://claude.com/resources/articles/building-verification-loops-in-claude-code-with-skills) | Reusable verification workflows with skills | Offer a deterministic command any skill can invoke. Keep the verdict independent of the assistant's wording. |
| [Codex](https://developers.openai.com/codex/noninteractive/) | Headless JSONL lifecycle events | Expose stable events and a final result for CI. Include the patch identity, skipped work and a runnable next step. |
| [Antigravity CLI](https://antigravity.google/docs/cli/artifacts/) | Reviewable artifacts, file decisions and comments | Provide a compact terminal review with a direct path from a requirement to a test and a diff. |
| [OpenCode agents](https://opencode.ai/docs/agents/) and [providers](https://opencode.ai/docs/providers/) | Model choice, plan/build roles and recovery | In the [snapshot service](https://github.com/anomalyco/opencode/blob/297acbc9a6fc51a54fa0cf38cca8b8b9f32c52ba/packages/core/src/snapshot.ts#L35-L68), capture, compare and restore are separate operations. [Revert staging](https://github.com/anomalyco/opencode/blob/297acbc9a6fc51a54fa0cf38cca8b8b9f32c52ba/packages/core/src/session/revert.ts#L35-L65) selects paths. Extend FIXO's existing hash checks with a preview and conflict refusal. |
| [Grok Build](https://github.com/xai-org/grok-build/blob/main/crates/codegen/xai-grok-pager/docs/user-guide/19-plan-mode.md) | Distinct revise and approve actions | Its [pending interaction registry](https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-grok-shell/src/session/pending_interaction.rs#L1-L39) treats approval as a live request. Bind FIXO's approval to a plan revision. Invalidate it when scope changes. |
| [Aider](https://aider.chat/docs/usage/lint-test.html) and [Sentry Seer](https://sentry.io/changelog/seer-pr-iteration/) | Automatic post-edit testing and continuing work on opened PRs, respectively | Keep repairs limited by time, attempts and cost. Start in the local repository before adding hosted infrastructure. |

**The closest substitutes are smaller tools.** [trustbut](https://github.com/isAlmogK/trustbut) already checks whether changed tests fail without the change. [AgentProof](https://github.com/GenRamzi/AgentProof) compares base and candidate trees and checks for weakened tests. [AgentCarry](https://github.com/Jettlin927/agentcarry) transfers task state. [commit-delta](https://github.com/robbyczgw-cla/commit-delta) searches for failure-inducing edits. Their public descriptions establish overlapping features. I did not benchmark them.

That leaves a narrower bet. **Can FIXO rescue a partly finished change, show which parts appear optional under the agreed tests, and get it through review faster than the developer's current workflow?** If an existing verifier solves most of the job, integrate it through an adapter and spend the engineering time on recovery and review.

## 4. The first product to put in a developer's hands

**First user.** A maintainer or small team using Claude Code, Codex, OpenCode or another assistant in a Node repository with runnable tests. They have uncommitted edits, a failing test and a change they need to review today. Start here because FIXO already detects npm, pnpm and Yarn scripts and parses JS/TS. Maintainers' willingness to adopt this workflow is unknown.

**Example.** A checkout rounding bug prompted an agent to change five files. The session hit a limit. One file contains the developer's unrelated pricing experiment. The existing type check passes. The boundary case still fails.

The following interface is a proposal. These commands are not shipped.

```sh
fixo verify --base origin/main --check "npm test" --json
fixo repair --run <id> --scope src/checkout --max-attempts 1
fixo review --run <id> --try-smaller
```

1. **Verify a local change without a key.** Show the comparison base, dirty files, test command, expected cost in time and execution permissions. Support one explicit command and a simple Node project first. Bypass account setup and optional integrations. Run approved checks in an isolated copy and record output. If no trustworthy baseline exists, report only current status.
2. **Repair only what is still failing.** Pin a reproducible test and expected failure before editing. Reuse the existing PLAN → approval → BUILD loop. Retrieve failing stack frames, changed symbols, callers and nearby tests first. Broaden retrieval when needed and record why. Stop on identical failure without progress. Model use requires an explicit provider choice and a budget. Record token counts and flag unknown prices.
3. **Try a smaller patch.** In disposable copies, group related FIXO changes by function or file. Remove one group at a time, rerun the same checks and present a smaller alternative only after testing the final combination. Cap the number of reruns. Treat edits of unknown origin as protected. For imported patches, ask the developer to select which changes may be reconsidered. Never silently drop tests, migrations, public API behavior or unrelated user edits. Green tests say only that the checked behaviors still pass.
4. **Review or resume.** Show one result per requested behavior. List the baseline failure, candidate result, changed functions, skipped checks, time, cost and untouched files. Preview a patch for explicit acceptance. On resume, compare current file hashes with the saved state. A mismatch invalidates affected evidence and requires reconciliation before applying changes.

Illustrative terminal output for the checkout example follows.

```text
Checkout rounding                     ready for review
Boundary test     failed before → passed after
Required checks   42 passed · typecheck passed
Smaller variant   2 of 5 files · same selected checks passed
Protected edit    pricing-experiment.ts · unchanged
Still unknown     browser checkout · no browser test configured
Next              inspect 2-file diff or keep the original
```

**Reliability rules**

- Separate task state (`answered`, `plan_saved`, `needs_input`, `changed`, `blocked`) from verification (`passed`, `failed`, `unverified`, `stale`, `not_applicable`). A question needs no build. A passing build cannot substitute for a required regression test.
- Pin check definitions outside model control. Record baseline and candidate hashes, plan revision, test identities, environment, exact arguments, working directory, process outcomes and elapsed time. Compare test selection and report deleted or skipped tests. For a new regression test, run the same test against the old implementation. If it fails to compile for an unrelated reason, label the comparison inconclusive.
- Keep user changes separate from FIXO changes. Preserve staged, unstaged and untracked work. A Git worktree alone does not reproduce a dirty checkout. If a faithful copy is unavailable, stop and explain the gap. Test the final combined candidate. Check hashes again before applying it.
- Treat repository test scripts as code requiring trust. Apply the same permissions, environment filtering, timeout, cancellation and isolation policy as other commands. A separate directory protects files only partially. Respect requested sandbox settings and disclose when they cannot be applied. Default to local, redacted reports. No upload, cross-provider fallback or transcript import without consent.

## 5. Roadmap and release criteria

The schedule assumes a small team. Adjust it to actual capacity. Each milestone can ship independently once its checks pass.

| Window | Build in this order | Evidence required to move on |
| --- | --- | --- |
| Next 48 hours | Preserve the work in progress as a reviewable change, including all three untracked files. Add the eight fixtures above to the packed CLI suite. Reproduce Ubuntu Node 22 in isolation and in the whole suite. | A failing regression test for each false success. Record Node patch version and compare test-runner output with terminal drawing disabled. Do not hide the failed job with retries. |
| Week 1 | Normalize mode, separate command execution from formatting, honor trusted required checks, fix missing plan handling. Put single-agent and worker paths through a common final check. | Green macOS/Linux CI on supported Node versions. Test the packed artifact with two real provider families in disposable projects. Run plan → follow-up → revise → resume → approve → cancel. Confirm keyboard, paste, mouse and dirty-file preservation. |
| Weeks 2–3 | Ship a preview of keyless verification, one Node project, an explicit approved check, text and JSON reports, one failing-before/passing-after demo. Start observing real users in week 1. | A fresh user can check an existing diff without setup or a model. No false passes on the deterministic fixtures. Record time to first useful result. |
| Weeks 4–6 | Add bounded repair, interrupted-run recovery, stale evidence handling and a smaller-patch experiment. Test one monorepo before expanding workspace support. | Compare against the same agent alone and against that agent plus a standalone verifier. Keep smaller-patch mode only if review time falls without additional regressions. |
| Weeks 7–12, contingent | Add a CI check and selected editor or agent integrations chosen by pilot usage. Expand to Python or another ecosystem only when repeatedly requested. | Repeat use across multiple repositories and real requests for team policy or CI features. |

**First pull request after preserving the current work.** Add an end-to-end fixture where the CLI writes a file and the required test exits 1. Compare one-shot and explicit BUILD. Fix the missing mode and command selection, then make the final verdict depend on process results. A typecheck followed by a failing required test must exit nonzero in either order. Include timeout, cancellation, no command, a misleading output line and a passing control. Leave provider expansion and UI changes out of this PR.

## 6. Measure accuracy and market fit separately

**Engineering evaluation.** Freeze a first set of 30 tasks from 4–6 repositories. Include 10 real bug fixes, 5 interrupted or partial patches, 5 dirty-workspace changes, 5 misleading green or missing checks and 5 planning or clarification tasks. Reserve 10 unseen cases. Keep known regressions in a separate permanent suite. Use fresh issues and independently written tests. [Anthropic's evaluation guide](https://www.anthropic.com/research/demystifying-evals-for-ai-agents) discusses repeated trials and grading. [OpenAI's SWE-bench audit](https://openai.com/index/why-we-no-longer-evaluate-swe-bench-verified/) explains why benchmark contamination and broken tests matter.

- Run the tag, candidate and OpenCode on the same pinned model when supported, with identical repository snapshots, prompts, budgets and permissions. Compare Claude Code, Codex, Grok Build and Antigravity separately as complete products where access permits. Do not attribute a model difference to the CLI. For the verification-only comparison, hand each tool the **same patch**.
- Score first-attempt success and reliability over three attempts on a subset. Use hidden tests and blinded human review for behavior and scope. Include negative controls where the agent must decline to claim success. Record timeouts, environmental failures, blocked and unverified results separately. Report counts alongside rates.
- **Primary outcome** = independently accepted tasks without manual correction / all eligible tasks attempted. **False success** = claimed successes rejected by independent checks / all claimed successes. Also track the fraction of tasks attempted that receive a success claim, so refusing everything cannot win. Report review minutes, p95 wall time, unnecessary changed files, token cost per accepted task including failed attempts, and user edits lost.
- Block release on any known false success in the fixed regression suite or any loss of user work. A clean run of 30 tasks is preliminary evidence only. Publish failures, versions, sample size and rerun instructions with results.

**Demand experiment.** Recruit 12 maintainers who already use at least one agent. Ask them to show the last patch they had to redo, how they knew it was wrong, what they paid in time and what they did next. Observe two comparable tasks per participant, alternating which workflow goes first. Time from opening the diff to accepting or rejecting it. Track corrections and regressions for seven days. Ask for a second real use without reminders.

Proposed pilot thresholds, chosen for a decision and subject to revision before the trial, are **8 of 12** getting a useful result, **5 of 12** returning independently in week two and a **25% median reduction** in paired review time with no observed increase in regressions. Report the raw pairs. This small pilot cannot establish statistical equivalence. If people value checking but decline repair, ship a verifier that works with their chosen assistant. If a simple test script performs as well, stop expanding the product and investigate the remaining friction.

**Distribution and revenue.** Replace the [README comparison table](https://github.com/Abrar-Akhunji/FIXO_CLI/blob/62a9c30/README.md#L15) and “free autonomous” lead with a recorded, reproducible demo of FIXO catching its own false pass. Publish the fixture and timing. Make the local check free, BYOK repair optional, and the model destination visible. Test paid shared policy and CI history only with teams requesting them. Seek two actual paid pilot commitments before building a hosted service. No evidence yet supports a price or a claim of market fit.

## 7. Rust decision

[Codex has a Rust implementation](https://github.com/openai/codex/tree/main/codex-rs) and [Grok Build publishes Rust sources](https://github.com/xai-org/grok-build). Their implementation choices do not measure FIXO's bottleneck.

| Locally packed development build | Median | p95 |
| --- | ---: | ---: |
| `node dist/index.js --version` | 179.9 ms | 181.3 ms |
| `node dist/index.js --help` | 181.4 ms | 185.0 ms |

Fresh processes, one warm-up discarded and 20 measured runs per flag, warm filesystem cache, macOS, Node 24.14.0, existing dependencies. These measurements exclude provider work, real indexing, time to interactive input and actual tests. They cannot predict time saved by Rust.

1. Add timing spans for launch, configuration, repository discovery, first useful action, model waits, tools, verification, repaint, peak memory and cancellation. Profile small, medium and large repositories on Linux and macOS. Separate warm and cold caches.
2. Load the REPL and provider integrations lazily for lightweight commands. Cache repository analysis by file hash, bound concurrency and remove redundant scans. Re-measure the same tasks.
3. If a local component still takes at least 20% of representative elapsed time, or misses an agreed interaction target, prototype **one** Rust helper for that component, such as indexing or diff computation. Use versioned input and output plus parity tests and a TypeScript fallback.
4. A proposed adoption gate is at least 15% better end-to-end p95 on the affected workload, or meeting a previously missed interaction target, with unchanged correctness and acceptable install, packaging and support costs. A full rewrite needs evidence of several pervasive constraints. The current failures are control-flow and evidence problems.

Defer more providers, another terminal redesign, a plugin marketplace, additional autonomous workers, hosted orchestration and a full port. Revisit each when a specific user problem and a measurable outcome justify it.

---

**Research boundary.** This review used the local Graphify report (`graphify-out/GRAPH_REPORT.md`), targeted source and diff inspection, Git history, GitHub Actions logs, npm metadata, local experiments and linked public material available on 17 December 2026. Before this memo was added, the graph reported 236 files and 0 input / 0 output tokens for its own extraction. It is ignored by Git. Competitor capabilities reflect documentation and selected public source, without a comparative live-agent benchmark. Product interfaces, milestones, pilot thresholds and revenue proposals above are recommendations.
