# Changelog

All notable changes to FIXO CLI will be documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project adheres to [Semantic Versioning](https://semver.org/).

---

## [Unreleased]

### Rust preview · 2.0.0-alpha.1

- Added the standalone `fixo-rs` executable for Linux, macOS and Windows on x64 and ARM64. The npm commands remain on v1.
- Added a full-screen workspace home, searchable command menu, provider and mode pickers, and `fixo-rs -i "task"` for editing a draft before submission.
- Added guided setup, searchable live and cached model selection, Shift+Tab mode switching, separate conversation turns, recent tool activity and color-coded diffs with hunk navigation.
- Redesigned the terminal home, editor and session panel. Added Ctrl+P command search, inline path attachments, keyboard shortcuts, transcript search, follow-up drafts and saved accessibility preferences.
- Added explicit edit and command grants, verification reports, SQLite-backed undo, terminal and JSON interfaces, and opt-in OS isolation.
- Added a [migration and rollback guide](docs/migration/README.md#migration-and-rollback), a [compatibility inventory](docs/migration/parity.json) and a [live inference benchmark](docs/migration/live-baseline.md).
- Added repeatable installation checks and GitHub-signed provenance for six portable archives. Native publisher signatures and account-backed inference validation remain open.
- Fixed lock release across concurrent process starts, Windows output offsets and duplicate text on interrupted streams.

### TypeScript v1 fixes

- PLAN is now a capability restriction, not a forced response format. Questions about findings and inspection coverage retain the current conversation instead of creating another plan.
- Explicit planning requests use the normal tool-enabled agent, usage counters, cancellation, and session persistence. Audit plans require source-reading evidence; unsuccessful research does not become a fabricated fallback plan.
- Save the actual researched response and its read-file record. Approval executes that content through the normal BUILD workflow; legacy DAG drafts must be regenerated. Revisions preserve prior context.
- Only the user can approve implementation. PLAN exposes structured research tools instead of arbitrary shell execution, cannot write approval metadata, and does not initialize Git when writing planning notes.
- Failed complex runs preserve workspace edits for review. Cancellation prevents dependent pool work from starting; exhausted review attempts are failures, not successful completions.

### Reference patterns and release validation

- Clean-room behavioral references: OpenCode's read-only plan agent and user-approved build transition at revision `388406238bd5ca15564a762840a2362c3a45bd9c`; Grok Build's conversational plan body and separate approve/revise controls at `2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8`. No upstream implementation was copied.
- Regression coverage includes the reported plan → findings question → coverage question sequence, missing research, corrupt plans, approval handoff, cancellation, rejected reviews, and preservation of dirty files.
- Before a stable release, smoke-test the packed CLI with real configured providers in a disposable project: research/plan, revise, save/resume, approve/build, cancel, and verify mouse/paste/modal behavior in supported terminals. Automated mock-provider tests do not establish real-model answer quality or exhaustive codebase coverage.

## [1.1.0] – 2026-10-07

Beta release. This is the first version after `1.0.8` that includes the completion contract, the model catalog gate, and the session commands below.

### Added
- `/resume`, `/rewind <turn>`, `/loop`, `/usage`, `/context-window`, and `/trust`.
- `--max-turns N`. Hitting the cap finishes as incomplete.
- `enter_plan_mode` and `exit_plan_mode`. PLAN mode can write `.fixo/last-plan.json`, `.fixo/plan.md`, and `plan.md`.
- Shift+Tab cycles BUILD, PLAN, and always-approve.
- Project rules from `AGENTS.md`, `CLAUDE.md`, `.cursor/rules`, and `.fixo/rules` load after the folder is trusted.
- Sandbox profiles `strict`, `devbox`, and `read-only`.
- Ctrl+B detaches a foreground command. `get_command_output` reads it.
- `/undo list`, `/undo hunk`, and `/undo hunk-<id>`.
- A full-screen session on a TTY. `FIXO_UI=readline` keeps the scrolling prompt.

### Fixed
- A tool-call cap, a failed check, a cancel, or open todos finish as incomplete and the one-shot process exits 1.
- `/model` lists models from the connected proxy catalog, or from providers that have a saved key. A typed model id must be in that catalog.
- Proxy setup checks the catalog before it saves a key.
- API retries stay on one loader row. `/model` and `/providers` prompts suspend readline before Clack draws.
- Tool success is a real boolean. A non-zero exit, a signal, a patch failure, or a cancel is not shown as success.
- Verification treats a timeout as a failure.
- Project memory uses `node:sqlite` when it exists and a JSON file when it does not, including Node 20.
- A child subagent cannot spawn another child. It receives the task, not the parent transcript, and it copies deny rules only.

### Documentation
- README describes the headless last line: `done`, `incomplete: <reason>`, or `plan-only`.
- `NOTICE` records the Grok Build and OpenCode inspirations. The FixO code is clean-room.

## [1.0.8] – 2026-06-28

### Changed
- Cleanup of unused variables and formatting for the 1.0.8 tag.

## [1.0.7] – 2026-06-27

### Changed
- Default FreeLLMAPI endpoint moved to freellm-for-fixo.
- Legacy config `apiUrl` values migrate to that endpoint.

## [1.0.6] – 2026-06-27

### Fixed
- Workspace guard, LSP manager, and string-replace tool behavior.

### Changed
- Production cleanup and a smaller npm payload.

## [1.0.5] – 2026-06-27

### Added
- Direct-provider BYOK is the default. The FreeLLMAPI proxy is opt-in.
- Opt-in OS sandbox for `run_command`.
- Task router with a live LLM complexity classifier and a keyword short-circuit.
- Automatic post-edit verification in the single-agent loop.
- Local fast, heavy, and default model substitution via `preferences.modelRouting`.
- Tree-sitter symbol extraction in the repo map for TypeScript, JavaScript, Python, Go, and Rust, with configurable walk caps.
- LSP cross-file references for pinned files.
- Partial-work preservation when a worker pool fails, and DAG write-set conflict detection.
- CI and ESLint gates.
- Manual model-registry check script.

### Fixed
- Orchestrator rollback is limited to files the worker touched.

### Removed
- Dead planner façade.

## [1.0.4] – 2026-06-11

### Security
- **decryptKey** now throws on AES-256-GCM decryption failure instead of silently returning ciphertext, preventing corrupted keys from being used as live credentials.
- `getOrCreateRunId()` switched from `Math.random()` to `crypto.randomBytes(6)` for cryptographically secure staging-directory namespace IDs.
- `RETRYABLE_STATUS_CODES` in `agent-client.ts` now includes `504` (Gateway Timeout), matching the canonical set in `retry.ts`.

### Bug Fixes
- Fixed a duplicate `name === 'AbortError'` condition in `defaultIsRetryable` (dead-code bug in `retry.ts`).
- `SIGINT` handler is now deduplicated when both the readline interface and the process fire simultaneously.
- `buildLavaStatusState()` now derives the `transport` field from the actual `provider_mode` config instead of always displaying `'freellmapi'`.
- `getOrCreateRunId()` uses canonical `MUTATION_TOOL_NAMES` set instead of a fragile string-heuristic for mutating action detection.

### Improvements
- Non-null assertions (`!`) in setup-wizard provider registry lookups replaced with proper runtime guards.
- Removed dead empty section headers from `src/ui/prompt.ts`.
- Simplified `buildLavaStatusState()` ternary chain (removed unreachable `else` branch).
- Removed unused `width` variable from `drawSuggestions()`.
- Silent `catch {}` in `exitCleanup` now logs in debug/verbose mode.
- Trailing whitespace removed from `retry.ts`.

### Packaging
- Added `"exports"` field to `package.json` for proper ESM resolution.
- Added `postinstall` script to enforce Node.js >= 20.0.0 at install time.
- `CHANGELOG.md` added to published `files` list.

---

## [1.0.3] – 2025-06-20

### Added
- Atomic staging pipeline with rollback (`AtomicStagingManager`).
- LSP pre-save gate (Pillar 3) for syntax validation before disk writes.
- Semantic loop detector (`SemanticLoopDetector`) to complement hash-based loop trap.
- `run_command_async` / `poll_command_status` / `kill_command` tools for long-running tasks.
- `glob_files` tool using Node.js 22+ native `fs.promises.glob`.

### Security
- AES-256-GCM encryption for API keys at rest in `providers.json`.
- `WorkspaceGuard.assertNotPlatformPath()` prevents agent from modifying its own source files.
- `SCRUB_PATTERNS` expanded to cover OpenAI, Anthropic, OpenRouter, GitHub, Google, AWS, and JWT tokens.
- Provider credential vault (`ProviderKeyVault`) with scoped `withApiKey` callbacks.

---

## [1.0.0] – 2025-05-01

### Added
- Initial release of FixO CLI.
- Multi-provider support: OpenAI, Anthropic, Groq, Google, Mistral, Together, Perplexity, DeepSeek, Cohere, OpenRouter, NVIDIA, xAI, GitHub Models, Ollama, Zen.
- FreeLLMAPI proxy mode with load-balanced failover.
- Interactive setup wizard (`/setup`).
- Loop-trap detection, atomic writes, LSP integration.
- REPL with slash commands, autocomplete, paste attachments, and session history.
