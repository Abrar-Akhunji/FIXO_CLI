# FIXO native preview

The `codex/rust-rewrite` branch preserves the TypeScript reference at `62a9c30`. The npm CLI stays on v1. The separate Rust executable is an early preview. Use a disposable repository with no private content for initial evaluation. The stable cutover remains blocked by the [compatibility inventory](parity.json) and platform testing.

## Try it

Build with Rust 1.99.1 and a native C compiler for the bundled SQLite and Tree-sitter dependencies. No Node runtime is used by the binary.

```sh
cargo build --locked --release -p fixo
target/release/fixo-rs --version
target/release/fixo-rs doctor
target/release/fixo-rs verify --check "cargo check --workspace --locked" --json
target/release/fixo-rs migrate --dry-run
```

On Windows the output filename ends in `.exe`. The host build has been exercised on Apple Silicon. The sandbox crate, including its tests, has been compile-checked for Windows x64, Windows ARM64, Linux x64 and Linux ARM64. Native Windows and Linux testing remains outstanding.

For a model-backed experiment, set `FIXO_PROVIDER`, `FIXO_MODEL` and `FIXO_API_KEY` in your environment. Use a separate `FIXO_HOME` for experiments. A custom OpenAI-compatible endpoint can be selected with `FIXO_API_URL`. Requests use HTTPS except for loopback servers. Selecting an endpoint override disables automatic provider credential lookup.

```sh
fixo-rs "/plan review the input parser"
fixo-rs /view-plan
fixo-rs --allow-edit src/parser.rs --check "cargo test" "/run-plan 1"
fixo-rs sessions
fixo-rs --resume SESSION_ID /usage
fixo-rs --resume SESSION_ID /context-window
fixo-rs --resume SESSION_ID "Which paths did you inspect?"
fixo-rs undo SESSION_ID
```

Use the full executable path if it is outside PATH. Supply the actual revision returned by the plan viewer. You can start the terminal with no arguments or request scrolling mode with `--inline`.

- The model can read ordinary project files and send their content to the chosen provider. Hidden files and selected sensitive names are filtered. Treat the preview as suitable only for trusted test projects.
- Use `--allow-edit` for each exact relative filename you authorize for the invocation. A rename needs both paths. In full-screen BUILD, an edit without a grant opens a review with Deny selected. You can approve once or allow the same operation on the displayed paths for this task. Use Page Up and Page Down for the bounded preview. Scheduled tasks, workers, pipelines and inline mode cannot prompt. Executing a saved plan still requires explicit file grants. Use `--syntax-check block` to reject parser errors before writing. The default warns. `--yes` does not expand access.
- `--check` authorizes a shell command that runs with the current user's permissions by default. Use only commands and repositories you trust. `--trust-project` also enables project-supplied checks. Do not authorize changes to the programs or test scripts that you are relying on for verification.
- `--sandbox-profile strict` requests OS isolation for check processes. On macOS and Linux this uses platform executables. On Windows, shell processes start in a kill-on-close Job Object. Isolation adds a unique AppContainer with no network capability and a temporary copy of the fingerprinted files. Devbox can modify that copy. Shell writes there are discarded. Strict and read-only request read and execute access. Projects that depend on hidden configuration, ignored build inputs or the original checkout path can behave differently. Setup errors fail the command. This backend still needs real Windows acceptance testing. The preview has no comprehensive isolation guarantee.
- Ordinary task runs use SQLite under the v2 state directory. It contains local conversations, tool results and undo data, potentially including source code. The terminal, JSON and JSONL modes share one completion evaluator.
- A failed, stale or missing required check returns exit 1. A completed answer, persisted plan or checked edit returns 0. Only explicit and configured checks count. The host compares the source fingerprint after each required check, including file modes on Unix. Fingerprinting omits ignored, hidden and selected protected paths. Green checks establish only the behavior covered by those checks.
- `--json` prints one schema-1 result. `--jsonl` emits lifecycle and tool events plus the final result. Raw text fragments are withheld from JSONL to avoid splitting sensitive tokens across events.

## Provider configuration

- Run `setup` in a terminal to choose a provider and enter a model ID, or use `setup --provider ID --model MODEL`. The selection is saved under the state root. An explicit v2 provider, model or endpoint takes precedence. Environment and CLI overrides apply to the current process.
- Use `provider login ID` for a hidden prompt or pipe a single key on standard input. `provider logout ID confirm` removes the v2 credential. A saved custom provider requires explicit `--provider ID` or `FIXO_PROVIDER` when using the generic `FIXO_API_KEY`. A legacy custom proxy key cannot be imported into the built-in proxy account. Register that endpoint under a new ID and log in separately.
- `/providers use ID MODEL` starts a fresh conversation, clears pinned files, queued images and selected skills, and stops scheduled loops. Restart without endpoint, generic key, tier or fallback overrides to switch. Explicitly resuming a previous conversation still shares its history with the selected provider.
- Register a named endpoint with `provider add ID URL openai` or `provider add ID URL anthropic`. Use `--provider ID` with an explicit model. An existing ID cannot silently change endpoint or protocol.
- Run `migrate --custom-provider ID --dry-run` to inspect a v1 definition. Omit the dry-run flag to import only the name, display label, endpoint and protocol. Use `migrate --credentials ID` separately to import the matching key. Each custom key is bound to the registered ID, URL and protocol.
- Only set `--fallback-provider ID --fallback-model MODEL` if you want that other provider to receive your task, selected files, images, history and tool results. Use `FIXO_FALLBACK_API_KEY` or the fallback provider’s own saved credential. The primary endpoint override and generic key are never forwarded. The task switches for a connection failure, cooldown or temporary HTTP error after eligible retries. Interrupted streams, decoding errors and authentication failures do not trigger this switch. The result records any fallback used.

- Requests can retry connection failures and HTTP 408, 429, 500, 502, 503 or 504 twice with jitter. `Retry-After` accepts seconds or an HTTP date. Delays over 30 seconds defer the endpoint instead of keeping a request open. Consecutive rate, server and connection failures extend local cooldowns up to five, two and three minutes respectively. Longer server delays apply for up to 24 hours in this process.
- `--stream-resume-attempts N` allows 0 to 3 continuations on the same provider for partial text at a complete event boundary. Additional requests may incur charges. Interrupted tool calls and incomplete events are never continued. The default is zero unless the imported v1 stream preference selects automatic recovery or v2 settings enable it.

## Native workflows

- Set `--mode build|plan|explore|scout` or use `/mode`. EXPLORE is read-only. SCOUT exposes only approved web tools and omits pinned files, skills, images, project instructions and the repository map. Switching into or out of SCOUT clears the active conversation. Avoid explicitly resuming confidential history for a web task.
- In the full-screen composer, Tab completes slash commands and `@path` tokens. Ctrl+R searches recent input. `--save-history` stores up to 500 filtered single-line entries per workspace. Avoid entering secrets. `/history clear` clears composer history separately from session transcripts.
- Use `--rollback-on-failure` to restore journalled file edits on failed, unchecked or cancelled runs. Requests awaiting input keep their changes. The original nonzero status is preserved. Inspect `rolled_back` or `rollback_error` in the result. A conflicting external change stops restoration. This does not reverse shell commands, Git commits, pushes or pull requests. Without the flag use `undo ID` manually.

- On full-screen tasks, a multiple-choice question opens a searchable picker. The answer goes back to the model and grants no permissions. Escape defers the question. Inline and headless tasks return `needs_input` with the choices, so the caller can resume the same history.
- Run `models` or `/model list` to query the chosen provider. A failed request can fall back to a list cached for less than 24 hours, scoped to the endpoint. The result labels the source. Set a tier with `/model-routing fast MODEL` and select it with `--tier fast`. The explicit model flag wins.
- `/map QUERY` ranks paths and declarations by query terms and import frequency. `--repo-map` sends a map of up to 8192 bytes with each prompt. `--map-depth` and `--map-files` limit depth and files per directory. Use `/skills show ID`, `/skills use ID` and `/skills clear` to manage the selected skill context. The one-shot equivalent is `--skill ID`. Skills are regular `SKILL.md` files up to 128 KiB. YAML frontmatter can supply `name` and `description`. Project skills require `--trust-project` and take precedence over profile skills of the same name. Read denials apply before discovery. Only the selected skill body is sent.
- `search_code` accepts a regular expression or `literal: true`, a file or directory path and an optional `file_pattern`. Results include up to 100 matching lines. Long lines show a redacted excerpt around the first match. Markers report omitted results and entry, input or output limits. Binary files and files over 500,000 bytes are skipped.
- `read_file` accepts optional integer `startLine` and `endLine` together. Line numbers start at one and both ends are included. For files up to 500,000 bytes, excerpts must fit 32,000 bytes and the remaining context budget. The last partial read confines changes to those lines, requires another read after a change, and cannot authorize deleting or renaming the file. An outline alone never confirms file contents.
- Use `/index`, `/find SYMBOL` and `/explain PATH` for a local symbol and import index. The terminal retains the index in memory and reuses unchanged entries. `/select PATH` pins text for subsequent prompts and `/unselect` clears it. Local commands such as `/index`, `/find`, `/view`, `/usage`, `/diff`, `/test` and `/fix-tests` work in a single invocation too. An unsupported slash command returns an error. Use `--task` for a literal prompt beginning with a slash.
- `/trust yes` saves permission for instruction discovery in this canonical workspace. `/trust revoke` clears it for subsequent tasks. This permission does not activate project checks, skills, services or hooks. The explicit `--trust-project` flag stays in force until this process exits.
- For trusted instructions the host considers `.fixo/FIXO.md`, then `FIXO.md` at the root, then the profile copy. It also reads profile `rules/*.md` and, when trusted, `AGENTS.md`, `CLAUDE.md` and Markdown rules under `.fixo`, `.claude` and `.cursor`. The parent reloads guidance before each model request and reports when it changes. SCOUT omits it. The combined limit is 128 KiB. Oversized files, symlinks and read-denied project rules are excluded.
- `/image PATH` or `--image PATH` attaches a project image to the next task. Use `/image list` and `/image clear` to inspect and discard the queue. Each of up to four files can be at most 5 MiB. The client checks file signatures. Image bytes are sent to the provider and omitted from saved transcripts.
- Run `/plan TASK`, review `/view-plan`, then use `/run-plan REVISION` with explicit edit grants. The host checks the revision and hashes of inspected files. Saving a new plan replaces its generated phase todos and retains manual items. Starting an approved revision marks its first phase in progress and returns the previously active item to pending. `/todo help` lists local operations. `/forget confirm` clears native workspace notes and hides imported facts. Archived v1 data remains on disk.
- Use `/session` for the full-screen menu, or `/session list`, `/session load ID`, `/session new` and `/session rename ID NAME`. Resume by exact ID, unambiguous ID prefix or unique case-insensitive label within the workspace, in that order. A label can contain letters, numbers, spaces, dots, underscores and dashes up to 64 UTF-16 units. The picker shows the most recent 100 items.
- The menu defaults to keeping a session. `/session delete FULL_ID confirm` permanently deletes the named native record. Imported sessions, unfinished runs and sessions with outstanding undo data are protected. Descendant sessions keep their own conversation copies. Composer history and project memory are independent.
- `/snapshot NAME`, `/rewind TURN` and `/compact` create separate conversation histories. Rewind and compact switch to the new history. `/runs [LIMIT]` lists the last 10 tasks by default, accepts 1 to 100 and excludes snapshots. `/show-run ID` includes a redacted task excerpt of up to 512 characters and start and end times in Unix milliseconds. `/log ID` and `/usage` show the transcript and provider-reported usage. `/usage` follows recorded parent runs even after compaction and rewind. It includes worker and fallback replies. Removing an ancestor breaks that history. A snapshot itself adds no charges. Imported histories may lack recorded usage. Estimates use current local prices, exclude cache discounts and can differ from invoices.
- `/context`, `/context-window` and `/stats` show the estimated message allocation for the next request. `--context-tokens` defaults to 64000 for the parent and each worker. Instructions and tool schemas sit outside this budget and are reported separately using a rough three-byte estimate. When necessary FIXO shortens output previews and drops whole older turns. Current file reads keep their content. If the active turn is still too large, the request stops. Original stored tool messages are unchanged.
- View tracked changes with `diff ID` or `/diff ID`. `/diff` alone shows visible Git changes against HEAD. It and `/review` omit protected paths and disable external diff programs and text conversion. `/review` checks visible staged and unstaged additions locally against HEAD. It reports up to 100 file and line references for project conventions, confirmation defaults, credential-like text and unfinished work. The output includes a whitespace check. Untracked files and semantic correctness require separate inspection. Undo checks expected contents, including the expected absence of deleted paths. It covers native file tools only. External programs, Git commits and remote operations have independent effects. An interrupted session starts with an incomplete result and keeps completed tool groups. Before publishing a file change, the host records its expected transition in SQLite. On interruption, `diff ID` and `undo ID` compare the path against the before and after hashes. A different value stops recovery. Undo skips files it already restored. This does not recover changes made by shell processes or protect against disk failure.
- `/test` runs approved checks. `/fix-tests` offers failed checks to the model with explicit edit grants. A green run skips the model. The run report keeps the initial failure alongside the subsequent checks. `--repair-attempts N` permits up to three rounds after failed edit verification. Prior failures are retained separately from the final checks. `--workers N` allows up to three one-level delegations. A worker can set `dependsOn` to as many as four earlier job IDs. Missing or unsuccessful prerequisites prevent startup. `jobs ID` and `/jobs ID` show the last saved status and redacted output tail per job. Unfinished entries are checkpoints and never restart processes. After 60 seconds a foreground command returns a job ID for the same process if a background slot is available. A command has a 120 second total deadline and a run can track 16 jobs. The model receives running job IDs and each terminal state change with its exit code when available. The 1500 byte status notice defers excess completions until the next turn. Raw output is only available through tool results. Command jobs retain 64 KiB per stream. Polling reports total byte counts, overflow flags and per-stream deltas. A clipped or incomplete line can be withheld to avoid exposing a partial credential. Large tool responses and saved previews include `previewTruncated` when shortened.
- In the full-screen composer, `/pastes` lists bracketed pastes, `/view ID` previews a paste and `/edit ID` restores it for editing. Use `/view ./1` for a file called `1`. Paste buffers clear after a task and on a conversation reset. `/theme` and `/variant` toggle high contrast. Paste content and MCP registrations are excluded from saved composer history. Submitted content can still appear in session records.
- `/mcp list` shows server sources. `/mcp add NAME COMMAND [ARGS]` saves a workspace registration to the local database. For arguments containing spaces, use `fixo-rs '/mcp add docs ["docs-server","arg with spaces"]'`. Keep credentials out of arguments. `/mcp test NAME` checks the configuration without starting the server. `/mcp remove NAME` removes a workspace entry and can reveal an inherited one. Registration grants no execution rights.
- `/loop 30s PROMPT` schedules read-only prompts for this terminal session, with a five second minimum. Use `/loop list` and `/loop stop all`. These prompts can consume provider credits. `/telemetry on` stores up to 1000 local outcome and count samples across the profile. `/telemetry recent` shows up to 20 from the last 24 hours. `/telemetry report` and the interactive `/doctor` summarize recurring failures in that window. No samples are transmitted. `/telemetry off` stops recording. `/telemetry clear confirm` removes stored samples without deleting sessions.

- Foreground and background BUILD workers with explicit `--allow-edit` grants edit temporary copies of visible files (256 MB total per copy). Each worker has separate file reads and conversation history. Copies omit Git metadata, ignored files and hidden configuration. Workers cannot launch other workers or run shell commands. The parent checks grants, source hashes, conflicts and configured diagnostics before applying proposals to its journal. The usual final checks still apply.
- Collect finished background proposals with `get_command_output` before starting dependent jobs, running Git actions or finishing. A status notification does not apply edits. Uncollected, failed and cancelled workers cannot publish proposals. A conflict detected during preflight rejects the batch. An I/O failure or concurrent change during application can leave earlier edits in the journal. Recover with `undo ID` or enable rollback.
- `--syntax-check sandbox-mock` requires `--allow-lsp` and valid language server diagnostics before native writes, including worker writes. Missing or malformed diagnostics and reported errors block those edits. Warnings alone are permitted. This check is independent of OS isolation.
- With `--allow-lsp`, up to three BUILD file reads can include a list of references in other files. The optional lookup has a 1.5 second deadline per file. It uses up to four declarations and omits hidden paths, denied files and results outside the workspace. Explicit LSP tools have their own timeout. With LSP enabled, `--syntax-check warn` and `block` also send the proposed content to the language server before saving. Block rejects reported errors. When diagnostics are unavailable after two seconds the host reports that fact to the model and relies on its local syntax policy. File access and prior content are checked again before writing.
- Use `--trust-project worktree list` to inspect local checkouts. `worktree create BRANCH [BASE [NAME]]` creates a clean sibling checkout. `worktree merge BRANCH [NAME]` only fast-forwards, `worktree remove BRANCH [NAME]` refuses even ignored files and `worktree delete-branch BRANCH` requires a merged branch. Supply `--trust-project` on every call. No model output creates, merges, or removes a checkout. These operations require a trusted repository and run outside OS isolation.

## Explicit grants

Treat these as execution permissions for a trusted workspace. Interactive invocations retain their flags across prompts. Do not combine untrusted workspaces with external program access.

| Grant | Behavior |
| --- | --- |
| `--allow-command TEXT` | One use of the exact shell text at the workspace root per task. Background jobs expose bounded output and are cancelled before completion if unfinished. Commands can change files outside the undo ledger. |
| `--allow-branch NAME`, `--allow-commit MESSAGE` | Start from a clean Git working tree. Only tracked run edits are selected for the commit. A commit requires passing checks. |
| `--allow-push REMOTE:BRANCH`, `--allow-pr HEAD:BASE` | Authorize remote effects on an exact branch after checks. The host checks the branch and commit again after verification. Push requires one unchanged destination for the remote and sends the checked commit ID. The draft PR uses the installed GitHub CLI and requires an unchanged Git remote list. Use these only with trusted Git configuration, remotes, hooks and credentials. |
| `--allow-lsp` | Start installed TypeScript, Pyright, Go or Rust language servers for definition, references and hover. Locations use zero-based UTF-16 coordinates. Results exclude paths outside the workspace and denied files and return up to 128 locations. Servers can execute project code. |
| `--allow-mcp SERVER:TOOL` | Start a configured stdio server and expose the named tool. Server settings come from ~/.freellmapi/mcp.json unless FIXO_HOME is set, then trusted project .fixo.yml or .fixo.yaml then v2/mcp.json and finally the workspace registration. Later sources override earlier ones. Server environment overrides are disabled. |
| `--trust-project --allow-hook ID` | Run a named pre- or post-tool hook from .fixo/hooks.json with JSON input. Modified arguments pass through authorization again. Delegation is disabled when hook grants are present. |
| `--allow-url URL`, `--allow-search QUERY` | Fetch exactly the HTTPS URL or search for the exact query. DuckDuckGo is the default. Redirects are disabled. HTML pages are converted to bounded Markdown. Search results include deduplicated destinations and excerpts. Links are never followed automatically. |

`--search-provider brave,tavily,ddg` selects the order for `--allow-search QUERY`. Only listed providers can receive the query. A missing key skips that service. A failed request or no usable results advances to the next one. Each request has an eight second deadline. Search stops at the first usable response and returns up to ten results. Supply `BRAVE_API_KEY` or `TAVILY_API_KEY` through the environment or use `provider login search-brave` or `provider login search-tavily` to store separate OS credentials. Search never borrows the model provider key. Each service may charge for queries.

Imported bash and edit denials plus restrictive .fixo/permissions.json and v2/permissions.json rules can reduce tool access. Legacy allow rules do not grant new capabilities. OS isolation disables external servers, web tools, hooks and Git grants. Shell checks can still run under the requested backend. The full-screen review grants file operations only. Shell commands are matched byte for byte after argument assembly. The native Bash parser also checks individual commands in a sequence against restrictive rules. This extra check cannot authorize a command or account for all shell expansion. Unresolved ask rules block execution. Invalid restrictive rules are errors. Approving a shell command in guard mode authorizes all effects of that command, including writes outside the project.

## Migration and rollback

The first session-backed invocation imports both session formats, JSON and SQLite project memory, and todo lists. Legacy sessions without an absolute workspace path remain archived but unavailable for automatic resume. The conversation projection contains user and assistant text. Valid legacy labels are preserved, including labels found on a paired snapshot. An explicit unsupported snapshot version or incompatible record kind stops the import. The archive retains original records, including snapshots paired to the same ID. Prior approvals are never replayed.

- `migrate --dry-run` validates available import records without initializing v2 storage.
- `migrate` explicitly imports missing records in a transaction. Conflicting IDs block the import.
- `migrate --status` reports imported session count.
- `migrate --rollback` removes imported rows only and prevents another automatic import. Native sessions, native notes and separately imported credentials remain. To resume using v1, run the existing npm command.
- `migrate --credentials NAME` separately copies a built-in provider credential to the OS store. It refuses a conflicting entry. The Linux native keyring can be session-scoped. Test store availability on the target host. The automated tests use synthetic encrypted fixtures and never access personal provider keys.
- v2 reads legacy model selection, routing, stream recovery, tool budgets, large-file limits and pre-save preferences when `v2/settings.json` is absent. An existing v1 isolation requirement still applies with v2 settings. `--sandbox-mode strict|read-only|devbox` enables OS isolation and cannot weaken that requirement.
- For optional USD estimates, map each exact `provider/model` to nonnegative input and output prices per million tokens under `usd_per_million` in `v2/settings.json`. For example, a fictional profile could use `{"example/model":{"input":2,"output":8}}`. Missing prices or incomplete usage reports leave the affected route unpriced.
- Example `v2/settings.json` under the state root using the default tool and read limits

```json
{
  "tool_calls": {"softLimit": 50, "hardLimit": 100, "autoExtend": true, "investigationMultiplier": 3},
  "read_limits": {"largeFileGateBytes": 15360, "largeFileGateLines": 350, "predictiveBudgetPct": 0.85},
  "syntax_check": "warn",
  "stream_resume_attempts": 0,
  "model_routing": {},
  "usd_per_million": {}
}
```

## Maintenance and acceptance

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --locked -p xtask -- parity
cargo run --locked -p xtask -- startup target/release/fixo-rs
cargo run --locked -p xtask -- package-preview
cargo run --locked -p xtask -- verify-preview
cargo run --locked -p xtask -- release-gate
```

After the release build, `package-preview` produces an unsigned host directory under `target/preview` with an executable, notices, a dependency list and SHA-256 checksums. Checksums detect corruption. They do not establish publisher identity.

The native test fixture binds a loopback socket. No live provider or billing is needed. Provider rows cover the v1 endpoint and protocol, model discovery, authentication headers, a streamed file read, its tool result, usage and a 401 response. The OpenRouter, Zen, NVIDIA and Cerebras adapters identify this client as FIXO instead of inheriting third-party attribution. Live service compatibility, account-specific models, rate limits and billing remain separate release checks. The startup utility times 20 fresh processes per command, discarding a warm-up. Keep network and model timing separate.

`cargo run --locked -p xtask -- contracts` prints the legacy tool argument inventory. The parity check compares it with [the captured schemas](tool-contracts.json). The equivalent `provider-contracts` command captures [provider endpoints and protocols](provider-contracts.json). Executable tests consume the snapshots directly. Git publication tests use local bare repositories and a fake GitHub CLI on Unix. The native tests also check all 33 tool names, 71 argument names and types, and required fields. These checks cover the schema separately from tool behavior.

The [compatibility inventory](parity.json) tracks the v1 definitions, command entries, flags, provider names and test files. Its test-file entries represent whole suites. It does not yet track individual cases, every setting or shortcut. `parity` checks the reference inventory and requires a named native test for every partial and accepted entry. Partial rows indicate work in progress. A named test is evidence for that behavior only. `release-gate` must fail until all entries have acceptance evidence. It is a necessary condition, not certification of the other release gates.

Native tests use the installed Git and a temporary repository for local review. Search tests inspect requests without sending credentials externally, and exercise HTTP limits on loopback. The Rust workspace accepts only project-relative tool paths. FIXO protects its own source tree when opened from a subdirectory too. Private key blocks cause file reads to fail and code searches to skip the file, even when only a middle line was requested. Redaction recognizes common credential formats after stripping terminal escapes. It cannot identify arbitrary confidential data.

### Work before cutover

1. Close the remaining permission, crash recovery, credential migration, sandbox and native process control gaps. Run the Windows AppContainer and Job Object tests on both native architectures and exercise Linux namespace isolation.
2. Complete the remaining behavior gaps. These include long-lived background processes, larger workspaces for isolated worker edits, broader stream recovery tests, full terminal workflows and migration of existing extensions. Reconcile all prior suites with native negative controls.
3. Finish terminal command parity, dialogs, history management, inline accessibility and interactive acceptance. Compare full runs with the frozen reference including negative controls and real-provider tests.
4. Run the dependency audits, cross-platform benchmarks and independent accuracy evaluation. Validate packaging, signatures, installers and rollback before switching npm aliases or retiring TypeScript. No publication or deployment is performed by the preview workflow.
