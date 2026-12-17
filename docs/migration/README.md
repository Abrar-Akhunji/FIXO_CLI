# FIXO native preview

The `codex/rust-rewrite` branch preserves the TypeScript reference at `62a9c30`. The npm CLI stays on v1. The separate Rust executable is an early preview. Use a disposable repository with no private content for initial evaluation.

## Try it

Build with Rust 1.99.1 and a native C compiler for the bundled SQLite and Tree-sitter dependencies. No Node runtime is used by the binary.

```sh
cargo build --locked --release -p fixo
target/release/fixo-rs --version
target/release/fixo-rs doctor
target/release/fixo-rs verify --check "cargo check --workspace --locked" --json
target/release/fixo-rs migrate --dry-run
```

On Windows the output filename ends in `.exe`. The host build has been exercised on Apple Silicon. Windows isolation, native Windows execution and Linux sandbox testing are outstanding.

For a model-backed experiment, set `FIXO_PROVIDER`, `FIXO_MODEL` and `FIXO_API_KEY` in your environment. Use a separate `FIXO_HOME` for experiments. A custom OpenAI-compatible endpoint can be selected with `FIXO_API_URL`. Requests use HTTPS except for loopback servers. Selecting an endpoint override disables automatic provider credential lookup.

```sh
fixo-rs "/plan review the input parser"
fixo-rs /view-plan
fixo-rs --allow-edit src/parser.rs --check "cargo test" "/run-plan 1"
fixo-rs sessions
fixo-rs --resume SESSION_ID "Which paths did you inspect?"
fixo-rs undo SESSION_ID
```

Use the full executable path if it is outside PATH. Supply the actual revision returned by the plan viewer. You can start the terminal with no arguments or request scrolling mode with `--inline`.

- The model can read ordinary project files and send their content to the chosen provider. Hidden files and selected sensitive names are filtered. Treat the preview as suitable only for trusted test projects.
- File edits require a repeatable `--allow-edit` exact relative filename. The grant lasts for the invocation. Agent-requested arbitrary shell commands, Git pushes and JS plugins are unavailable. `--yes` does not expand access.
- `--check` authorizes a shell command that runs with the current user's permissions by default. Use only commands and repositories you trust. `--trust-project` also enables project-supplied checks. Do not authorize changes to the programs or test scripts that you are relying on for verification.
- `--sandbox-profile strict` requests OS isolation for check processes. On macOS and Linux this uses platform executables. The Windows sandbox remains unavailable and requests fail explicitly. The preview has no comprehensive isolation guarantee.
- Ordinary task runs use SQLite under the v2 state directory. It contains local conversations, tool results and undo data, potentially including source code. The terminal, JSON and JSONL modes share one completion evaluator.
- A failed, stale or missing required check returns exit 1. A completed answer, persisted plan or checked edit returns 0. Only explicit and configured checks count. Repository fingerprinting omits ignored, hidden and selected protected paths. Green checks establish only the behavior covered by those checks.
- `--json` prints one schema-1 result. `--jsonl` emits lifecycle and tool events plus the final result. Raw text fragments are withheld from JSONL to avoid splitting sensitive tokens across events.

## Migration and rollback

The first session-backed invocation imports both session formats, JSON and SQLite project memory, and todo lists. Legacy sessions without an absolute workspace path remain archived but unavailable for automatic resume. The conversation projection contains user and assistant text. The archive retains original records, including snapshots paired to the same ID. Prior approvals are never replayed.

- `migrate --dry-run` validates available import records without initializing v2 storage.
- `migrate` explicitly imports missing records in a transaction. Conflicting IDs block the import.
- `migrate --status` reports imported session count.
- `migrate --rollback` removes imported rows only and prevents another automatic import. Native sessions, native notes and separately imported credentials remain. To resume using v1, run the existing npm command.
- `migrate --credentials NAME` separately copies a built-in provider credential to the OS store. It refuses a conflicting entry. The Linux native keyring can be session-scoped. Test store availability on the target host. The automated tests use synthetic encrypted fixtures and never access personal provider keys.
- v2 reads a subset of legacy settings when no v2 settings file exists. Configure `v2/settings.json` under the selected state root for explicit overrides. Full settings migration and custom-provider conversion are pending.

## Maintenance and acceptance

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --locked -p xtask -- parity
cargo run --locked -p xtask -- startup target/release/fixo-rs
cargo run --locked -p xtask -- release-gate
```

The native test fixture binds a loopback socket. No live provider or billing is needed. The startup utility times 20 fresh processes per command, discarding a warm-up. Keep network and model timing separate.

The [compatibility inventory](parity.json) tracks the v1 definitions, command entries, flags, provider names and test files. Its test-file entries represent whole suites. It does not yet track individual cases, every setting or shortcut. `parity` checks the reference inventory and reports pending or partial work. `release-gate` must fail until all entries have acceptance evidence. It is a necessary condition, not certification of the other release gates.

### Work before cutover

1. Close the remaining permission, crash recovery, credential migration, sandbox and native process control gaps. Include Windows AppContainer and Job Objects, native CI and real filesystem isolation tests.
2. Complete the tool and integration surface, including background jobs, hooks, Git, MCP execution, LSP, richer context and repository indexing. Add multi-agent scheduling, bounded repairs, durable cancellation, model discovery and streaming recovery.
3. Finish terminal command parity, dialogs, history management, inline accessibility and interactive acceptance. Compare full runs with the frozen reference including negative controls and real-provider tests.
4. Run the dependency audits, cross-platform benchmarks and independent accuracy evaluation. Validate packaging, signatures, installers and rollback before switching npm aliases or retiring TypeScript. No publication or deployment is performed by the preview workflow.
