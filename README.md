# FIXO CLI

[![Native preview](https://github.com/Abrar-Akhunji/FIXO_CLI/actions/workflows/rust-preview.yml/badge.svg?branch=main)](https://github.com/Abrar-Akhunji/FIXO_CLI/actions/workflows/rust-preview.yml)
[![v1 CI](https://github.com/Abrar-Akhunji/FIXO_CLI/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Abrar-Akhunji/FIXO_CLI/actions/workflows/ci.yml)
[![Apache 2.0](https://img.shields.io/badge/license-Apache%202.0-blue)](LICENSE)

**FIXO is a terminal coding assistant that checks its work.** Give it a failing test, choose which files it may edit, and inspect the patch and verification results before keeping the change.

[Website](https://fixo.firehox.com/) · [Install and verify](docs/migration/README.md#try-it) · [Provider setup](docs/migration/README.md#provider-configuration) · [Migration](docs/migration/README.md#migration-and-rollback) · [Changelog](CHANGELOG.md)

| Choose your CLI | Command | Distribution |
| --- | --- | --- |
| Rust preview · `2.0.0-alpha.1` | `fixo-rs` | [Six native builds](https://github.com/Abrar-Akhunji/FIXO_CLI/actions/workflows/rust-preview.yml?query=branch%3Amain+event%3Apush) or build from source. No Node.js runtime required. |
| TypeScript v1 | `fixo` or `fixo-cli` | [npm package](https://www.npmjs.com/package/fixo-cli) · [v1 guide](docs/v1.md) |

The Rust CLI is an **alpha**. Installing it leaves the npm commands in place. FIXO is Apache-2.0 licensed. Hosted model usage can cost money.

## Get started

Download the archive for your OS and CPU from a successful push run with a green `sign-installers` job. [Verify the GitHub attestation](docs/migration/README.md#try-it) against the commit before extracting the tarball. The archives cover macOS, Linux and Windows on x64 and ARM64. The signature covers the archive digest. Apple notarization and Windows Authenticode are separate release steps.

Or build from source with the [pinned Rust toolchain](rust-toolchain.toml) and a native C compiler.

```sh
git clone https://github.com/Abrar-Akhunji/FIXO_CLI.git
cd FIXO_CLI
cargo build --locked --release -p fixo
./target/release/fixo-rs --version
./target/release/fixo-rs doctor
```

On Windows use `.\target\release\fixo-rs.exe`. For optional per-user installation on macOS or Linux, run `./target/release/fixo-rs self-install "$HOME/.local/bin"`. This refuses to replace an existing file. Add that directory to your PATH or use the full executable path in the examples.

### Try a local check

In a trusted Rust project, run the following without a model or API key.

```sh
fixo-rs verify --check "cargo test" --json
```

A check runs a shell command with your permissions by default. Review the command and the project first. For isolation options and platform differences, see the [native guide](docs/migration/README.md#try-it).

### Connect a model

```sh
fixo-rs providers
fixo-rs setup
```

For guided setup, run `fixo-rs` and type `/connect` or `/connect openrouter`. Choose where to keep the API key, enter it at the hidden prompt, then pick a model. If the OS credential store is unavailable, choose **Encrypt a key locally with a passphrase** or **Use a key for this session only**. Use **Test access before saving** to catch rejected credentials. Saving the provider and model as defaults is a separate choice.

On macOS, ordinary requests check Keychain without opening a password dialog. If macOS requires your approval, type **`/unlock`** in the terminal and authorize access in the system dialog. Review the restored draft before sending. FIXO reuses the key for this session. `/lock` clears the in-memory key. You can also choose a temporary key in `/connect`.

Use `/connect status` to see the active selection without opening Keychain, `/connect test` to check access without sending a chat, and `/model save` to keep the current model. OpenRouter checks the key directly. Other providers may expose public catalogs, so a successful check alone cannot guarantee model access. For [custom endpoints and local inference](docs/migration/README.md#provider-configuration), use `/connect add`.

Model requests can include source files and tool output. Start in a disposable project without secrets. Use a separate `FIXO_HOME` to try a fresh profile. Existing v1 users should [preview the import](docs/migration/README.md#migration-and-rollback) with `fixo-rs migrate --dry-run` before starting a session.

### Repair a failing test

For a Rust project where the relevant code lives in `src/lib.rs`, run the following from the project root. Substitute your file and check.

```sh
fixo-rs --allow-edit src/lib.rs --check "cargo test" /fix-tests
fixo-rs /runs
```

If the initial check passes, FIXO skips the model. Otherwise it offers the failure to the model and reruns the check after edits. Substitute the resulting run ID below.

```sh
fixo-rs show-run RUN_ID
fixo-rs diff RUN_ID
```

Use `fixo-rs undo RUN_ID` to restore tracked edits. Shell side effects fall outside the undo history. Missing, failed or stale required checks produce a nonzero exit. Passing a check establishes only what that check tested.

## Work interactively

Open a terminal in your project folder and run **`fixo-rs`**. The npm command `fixo` still launches TypeScript v1. Type `/start` for a guided choice of tasks or `/overview` for a local introduction without an API key.

![FIXO Rust home screen showing the workspace, provider, mode and command shortcuts](docs/terminal.png)

Once connected, try **Can you explain this project?** Brief answers are the default. For a standalone overview question, FIXO can send your provider a short README excerpt, an excerpt from one source file and selected project paths. Use `/overview` to inspect the introduction locally. Use `/style` to change the saved preference.

Press **F6** or enter `/setup` to choose a provider, configure access and select a model. You can keep the selection for this session or save it as the default. If you submit a question before choosing a provider, FIXO opens setup and restores your draft for review.

| Shortcut | Command | Action |
| --- | --- | --- |
| Ctrl+P or F1 | `/commands` | Search commands by name or description. Try a few words in any order. |
| Ctrl+F | `/search` | Jump to a message in the current transcript |
| Ctrl+B | `/sidebar` | Show session context and files touched |
| Ctrl+G | `/shortcuts` | Open the keyboard guide |
| Ctrl+X | | Show clickable shortcuts. Press C to connect, M for models, V for streaming, D for changes or Esc to dismiss |
| Alt+B / Alt+F | | Move one word left or right, including while drafting the next message |
| Shift+arrows or Shift+Home/End | | Select text in a draft. Type to replace it or press Esc to clear the selection |
| Ctrl+C with text selected | | Copy when idle. During a running task, Ctrl+C cancels the task |
| Alt+Backspace / Alt+D | | Delete the previous or next word. Ctrl+Z undoes an edit |
| F2 | `/providers use` | Switch provider and enter a model ID |
| F3 | `/sessions` | Resume a conversation |
| F4 | `/mode` | Choose Build, Plan, Explore or Scout |
| F5 | `/model list` | Fetch and search available models |
| F6 | `/setup` | Open guided setup |

Type `/` to see commands in place. Use ↑ and ↓ to move through matches, then Tab to insert. Type `@` and select a file with Tab to include its contents in your next message. FIXO checks file permissions before reading it. Remove the reference to detach the file.

Use `/settings` for high contrast, reduced motion, monochrome output or terminal mouse selection. Run `fixo-rs --accessible` for plain, scrolling lines with numbered choices, hidden key entry and text-based edit review. Type `/commands` to search actions or `/terminal-setup` to check your terminal.

Use Shift+Tab to cycle Build, Plan and Explore. During an edit request, use `[` and `]` to jump between changes. Esc denies the edit. The [terminal guide](docs/migration/README.md#open-the-interactive-terminal) covers credential storage and keyboard controls.

Run `fixo-rs -i "Explain the test failures"` to edit a draft before submitting it. A task supplied without `-i` runs once. Use `--inline` for a scrolling session or `/exit` to quit.

| Goal | Commands |
| --- | --- |
| Get started | `/start`, `/overview`, `/commands` |
| Work on a draft in full screen | Ctrl+Z / Ctrl+Y to undo or redo typing, Ctrl+X then S to save in memory, `/drafts` to restore, F7 for your editor |
| Ask a separate question | `/btw QUESTION` sends one independent request without tools or chat history |
| Revisit a turn or branch the conversation | `/timeline` keeps project files unchanged |
| Copy an answer or save a conversation | `/copy`, `/export notes.md` |
| Choose answer length | `/style brief`, `/style balanced`, `/style detailed` |
| Recover a failed response | `/retry` to review before sending, `/providers health` to check the wait after a rate limit |
| Adjust reasoning on Groq GPT-OSS | `/effort` for auto, low, medium or high. Use `/style` separately for answer length |
| Change response delivery | `/stream auto`, `/stream off` for a buffered answer, `/stream on` for streaming only |
| Restore tracked edits | `/undo last`, `/undo`, `/redo` in the current session |
| Understand the project | `/index`, `/find SYMBOL`, `/explain PATH` |
| Plan before editing | `/plan TASK`, `/view-plan`, `/run-plan REVISION` |
| Review work | `/diff`, `/review`, `/test`, `/fix-tests` |
| Check a short review or an exact Rust constant lookup | `/evidence` rechecks the cited lines, flags changes and respects current access rules |
| Continue a session | `/sessions`, `/resume`, `/usage`, `/context-window` |

Read the [permissions guide](docs/migration/README.md#explicit-grants) before enabling shell commands, Git writes, MCP servers, project hooks or language servers. Use `--json` for a single result and `--jsonl` for progress events and a final result.

## Evidence and limitations

The [tested alpha build](https://github.com/Abrar-Akhunji/FIXO_CLI/actions/runs/50280427277) passed 1,768 test executions across six hosts, the dependency audit, sandbox checks and installer verification. These include repeated tests across platforms. The [compatibility inventory](docs/migration/parity.json) tracks 33 tools, 54 commands, 19 flags, 13 direct provider definitions and 95 legacy test suites. It records intentional changes as well as preserved behavior.

In the [four-task benchmark](docs/migration/live-baseline.md), the updated Rust CLI with local Qwen3 0.6B passed all 12 attempts across three repeats, up from 6 in the original baseline. The latest runs use the model for the nine edits and resolve three exact integer lookups locally. In a separate interactive test, Groq repaired a planted formatting error in `ryu` after a more specific prompt. The initial prompt failed. These small tests cover specific prompts. Review proposed changes and run your own project checks.

## Contributing

The [Cargo workspace](Cargo.toml) contains the CLI in [apps/fixo](apps/fixo), shared [crates](crates) and release tooling in [xtask](xtask). [src](src) contains the v1 TypeScript implementation. The [landing page](website) is maintained separately from the CLI binaries.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --locked -p xtask -- release-gate
```

See [maintenance and acceptance](docs/migration/README.md#maintenance-and-acceptance) for packaging, benchmarks and release criteria. Please include your OS, CPU, CLI version, reproduction steps and redacted output in [bug reports](https://github.com/Abrar-Akhunji/FIXO_CLI/issues).

[Apache License 2.0](LICENSE) · [Notices](NOTICE)
