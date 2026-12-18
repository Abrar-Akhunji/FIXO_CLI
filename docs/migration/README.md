# FIXO native guide · 2.0.0-alpha.1

The Rust workspace builds `fixo-rs`. The npm commands `fixo` and `fixo-cli` still use TypeScript. Commit `62a9c30` preserves the pre-migration reference. Use a disposable repository without private content for initial evaluation. Choose a successful [Native preview run](https://github.com/Abrar-Akhunji/FIXO_CLI/actions/workflows/rust-preview.yml?query=branch%3Amain+event%3Apush) and download the `fixo-rs-preview-*` artifact that matches your OS and architecture.

## Try it

Choose a push run where `sign-installers` passed. Extract the downloaded GitHub artifact ZIP. Before unpacking the enclosed tarball, set `ARCHIVE` to the path of the .tar.gz and `REVISION` to the trusted full 40-character commit SHA of the run. Authenticate GitHub CLI and verify the signed build provenance.

```sh
gh attestation verify "$ARCHIVE" --repo Abrar-Akhunji/FIXO_CLI \
  --signer-workflow Abrar-Akhunji/FIXO_CLI/.github/workflows/rust-preview.yml \
  --source-digest "$REVISION" --deny-self-hosted-runners
```

Stop if verification fails. The separate `fixo-rs-signatures` artifact contains the detached signature bundle for use with `--bundle`. GitHub signs the six archive digests. This does not grant Apple notarization or Windows Authenticode trust.

Unpack a verified tarball into a new empty directory with `tar -xzf "$ARCHIVE"`. In its platform subdirectory run `./fixo-rs --version` and `./fixo-rs doctor`. Optional installation copies the running executable into an absolute directory you control. It never overwrites a file, changes PATH or switches the npm command.

```sh
./fixo-rs self-install "$HOME/.local/bin"
"$HOME/.local/bin/fixo-rs" doctor
```

On Windows use PowerShell and `.\fixo-rs.exe self-install "$env:LOCALAPPDATA\Programs\FIXO"`. For upgrades, choose a new versioned directory, verify it and switch your PATH manually. To roll back, restore the prior PATH. Uninstall by removing only the executable you installed. Your profile remains available.

Build with Rust 1.99.1 and a native C compiler for the bundled SQLite and Tree-sitter dependencies. No Node runtime is used by the binary.

```sh
cargo build --locked --release -p fixo
target/release/fixo-rs --version
target/release/fixo-rs doctor
target/release/fixo-rs verify --check "cargo check --workspace --locked" --json
target/release/fixo-rs migrate --dry-run
```

On Windows the output filename ends in `.exe`. The [six-platform run for a280cee](https://github.com/Abrar-Akhunji/FIXO_CLI/actions/runs/50280427277) built, tested, installed and verified the packages on macOS, Linux and Windows, each on ARM64 and x64. Test totals vary because some cases use platform-specific APIs.

For a model-backed experiment, set `FIXO_PROVIDER`, `FIXO_MODEL` and `FIXO_API_KEY` in your environment. Use a separate `FIXO_HOME` for experiments. A custom OpenAI-compatible endpoint can be selected with `FIXO_API_URL`. Requests use HTTPS except for loopback servers. Selecting an endpoint override disables automatic provider credential lookup.

```sh
fixo-rs "/plan review the input parser"
fixo-rs /view-plan
fixo-rs --allow-edit src/parser.rs --check "cargo test" "/run-plan 1"
fixo-rs /sessions
fixo-rs --resume SESSION_ID /usage
fixo-rs --resume SESSION_ID /context-window
fixo-rs --resume SESSION_ID "Which paths did you inspect?"
fixo-rs undo SESSION_ID
```

Use the full executable path if it is outside PATH. Supply the actual revision returned by the plan viewer. After installing, open a terminal in a project directory and run `fixo-rs`. Running `doctor` or `--version` prints information and exits.

### Open the interactive terminal

- Run `fixo-rs -i` to request the full-screen UI explicitly. Add a quoted task to open it as an editable draft. Even a draft like `/exit` waits for Enter. A task without `-i` runs once.
- Ctrl+P, F1 and `/commands` open the command palette. Type a name or description to filter. Enter opens a picker or inserts a command for review. Esc closes the current menu. Ctrl+U clears a search.
- Type `/` for inline suggestions. Use ↑ and ↓ to select and Tab to insert. Enter after moving through suggestions inserts the selected item. A second Enter submits it. Ctrl+R searches prompt history. Ctrl+C clears an active draft and exits at an empty prompt. Ctrl+D or Ctrl+Q exits.
- Alt+Enter inserts a newline. The arrow keys move within multiline drafts. Ctrl+Left and Ctrl+Right move by word when your terminal forwards them. Start typing a follow-up during tool activity to keep a draft. Review it after the turn finishes.
- Type `@` followed by a project path. Tab or a click selects a file. Up to 16 selected files can be attached to one message. Removing the token detaches the file. Typing or pasting a path without accepting a completion does not attach its contents. Normal workspace restrictions and context limits still apply. Scout skips file attachments. Content already sent can remain in conversation history.
- Ctrl+B opens session details. At 100 columns or wider the panel docks on the right. Ctrl+F searches visible transcript text and Ctrl+G opens keyboard help. Ctrl+X followed by M, L, N, B or T opens models, opens sessions, starts a session, toggles the sidebar or changes contrast.
- `/settings` saves appearance preferences in your FIXO profile. Use `--no-color`, `--no-mouse` and `--reduced-motion` for individual launches. Nonempty `NO_COLOR` disables color. When mouse capture is off, use your terminal's normal selection and copy controls.
- `fixo-rs --accessible` or `FIXO_UI=accessible` starts line mode without mouse capture or screen redraws. Use `/help` to list commands. Line mode requires explicit edit permissions. Full-screen pickers and interactive edit review are unavailable in this mode.
- F6 or `/setup` opens guided setup. Select a provider, choose how to authenticate, then enter a model ID or request the provider's catalog. Network discovery requires an explicit choice. Saving a key in the masked field writes it to the OS credential store immediately, even if you cancel a later step. Saving the provider and model as defaults is a separate choice on the last screen. A provider switch starts a new conversation. Endpoint, generic API key and routing overrides can prevent switching.
- F5 or `/model list` requests the selected provider's model list. The current model appears first if available. Type to filter and press Enter to use a model for this session. On a temporary discovery failure FIXO can show a labeled catalog cached for less than 24 hours. Use `/model ID` to set a model manually.
- F2 or `/providers use` opens the provider picker. Enter a model ID after the provider name. Applying the change starts a new conversation. For persistent defaults use `fixo-rs setup` in your shell. Use `fixo-rs provider login ID` for credentials. Keep keys out of chat.
- F3 or `/sessions` opens saved sessions. F4 or `/mode` selects the agent mode. With an empty prompt Shift+Tab cycles Build, Plan and Explore. Select Scout explicitly. Press Esc to close a picker. `/clear` clears the display and paste attachments. `/new` also starts a fresh conversation.
- During a turn, watch the five most recent tool and check events. A check starting does not mean it passed. Read the final status for verification. Use PgUp and PgDn to scroll, or Esc to cancel an active task.
- Review edits with PgUp and PgDn, `[` and `]` for individual hunks, and Home or End to jump to the first or last page. Confirm with Enter. Deny is selected initially. Esc rejects the edit. Use `/diff` to inspect visible tracked changes.

<details>
<summary>See terminal captures from a session with a local test provider</summary>

![Search commands by name or description](terminal-palette.png)

![Reviewing two proposed changes before granting permission](terminal-review.png)

![Tool events and formatted reply after the local checks passed](terminal-conversation.png)

</details>

### Terminal command aliases

| Shortcut | FIXO operation |
| --- | --- |
| `/agents` | `/mode` |
| `/models`, `/m` | `/model` |
| `/auth`, `/connect`, `/login` | `/setup` |
| `/home` | `/clear` |
| `/title` | `/rename` |
| `/fork` | `/snapshot` |
| `/tasks` | `/jobs` |
| `/dashboard` | `/sidebar` |
| `/config` | `/settings` |
| `/t` | `/theme` |
| `/keybinds` | `/shortcuts` |
| `/status` | `/doctor` |
| `/mcps` | `/mcp` |
| `/mem` | `/memory` |
| `/quit` | `/exit` |

### Line mode and project access

- Use `--inline`, `FIXO_UI=inline` or `FIXO_UI=readline` for a scrolling prompt. Redirected input or output selects inline mode automatically. The `-i` flag overrides the environment preference and requires a terminal on both stdin and stdout. It cannot be combined with `--inline`, `--json`, `--jsonl`, `--diagnose` or `--task`.

- The model can read ordinary project files and send their content to the chosen provider. Hidden files and selected sensitive names are filtered. Treat the preview as suitable only for trusted test projects.
- Use `--allow-edit` for each exact relative filename you authorize for the invocation. A rename needs both paths. In full-screen BUILD, an edit without a grant opens a review with Deny selected. You can approve once or allow the same operation on the displayed paths for this task. Use Page Up and Page Down for the bounded preview. Scheduled tasks, workers, pipelines and inline mode cannot prompt. Executing a saved plan still requires explicit file grants. Use `--syntax-check block` to reject parser errors before writing. The default warns. `--yes` does not expand access.
- `--command-timeout-secs N` sets the deadline for each approved shell command, check or Git operation. It defaults to 120 seconds and accepts 1 through 86400. A longer deadline does not let background jobs survive task shutdown.
- `--workspace-limit-mb N` sets a per-scan and per-copy limit for verification, worker workspaces and Windows sandbox copies. It defaults to 256 decimal MB and accepts 1 through 4096. File hashing and copying use a 64 KiB buffer. Larger limits can consume significant disk space with parallel workers. A partial scan can never produce passing evidence.
- Trusted YAML project settings must be ordinary files. Duplicate `checkCommand` entries and multiple YAML documents are rejected.
- `--check` authorizes a shell command that runs with the current user's permissions by default. Use only commands and repositories you trust. `--trust-project` also enables project-supplied checks. Do not authorize changes to the programs or test scripts that you are relying on for verification.
- `doctor sandbox --json` checks all three profiles in temporary directories. Each must read a fixture and protect a sibling file. The probe also runs a temporary copy of the executable against an IPv4 loopback listener. It checks that an unsandboxed client can connect before comparing the child’s result to the listener’s observations for each profile. It sends no application data. Strict mode must block the connection. Read-only and devbox must allow it on macOS and Linux. On Windows all three AppContainer profiles must block it. A missing backend, failed control or inconsistent result returns exit status 1. Plain `doctor` does not launch a process or open a socket.
- `--sandbox-profile strict` requests OS isolation for check processes. On macOS and Linux this uses platform executables. On Windows, shell processes start in a kill-on-close Job Object. Isolation adds a unique AppContainer with no network capability and a temporary copy of the fingerprinted files. Devbox can modify that copy. Shell writes there are discarded. Strict and read-only request read and execute access. Projects that depend on hidden configuration, ignored build inputs or the original checkout path can behave differently. Setup errors fail the command. This backend still needs real Windows acceptance testing. The preview has no comprehensive isolation guarantee.
- FIXO processes using the same profile and canonical workspace coordinate through an OS file lock. Read-only questions can run together. BUILD, language-server exploration, checks and undo need exclusive access. Model tasks, command-line verification and worktree operations retry contention for up to 250 ms and respect cancellation. Undo and interactive verification fail immediately on contention. An unresolved conflict returns `workspace busy` before starting work. An exited process leaves an unlocked file that can be reused. Other editors, separate profiles and nested workspace roots operate independently.
- Ordinary task runs use SQLite under the v2 state directory. It contains local conversations, tool results and undo data, potentially including source code. The terminal, JSON and JSONL modes share one completion evaluator.
- A request to change code needs evidence of action. Adding a todo alone cannot complete it. Failed operations are tracked separately so success on a different file, query or command cannot clear an earlier failure.
- A failed, stale or missing required check returns exit 1. A completed answer, persisted plan or checked edit returns 0. Only explicit and configured checks count. The host compares the source fingerprint after each required check, including file modes on Unix. Fingerprinting omits ignored, hidden and selected protected paths. Green checks establish only the behavior covered by those checks.
- `--json` prints one schema-1 result. `--jsonl` emits lifecycle and tool events plus the final result. Raw text fragments are withheld from JSONL to avoid splitting sensitive tokens across events.

## Provider configuration

- Select a provider before making a request. A model ID by itself does not choose a service. An explicit endpoint without a provider uses the OpenAI wire format. A nonempty legacy proxy key can select proxy mode only when the legacy provider mode is unspecified.
- Run `setup` in a terminal to choose a provider and enter a model ID, or use `setup --provider ID --model MODEL`. The selection is saved under the state root. An explicit v2 provider, model or endpoint takes precedence. Environment and CLI overrides apply to the current process.
- `provider status ID` checks one OS credential entry and reports its presence. It can trigger a system keychain prompt. It does not check environment overrides, print the key or send a network request. The Rust client uses the OS store in place of the v1 in-process provider vault. Tests use mock entries. Live vault operations still require host acceptance.
- Use `provider login ID` for a hidden prompt or pipe a single key on standard input. `provider logout ID confirm` removes the v2 credential. A saved custom provider requires explicit `--provider ID` or `FIXO_PROVIDER` when using the generic `FIXO_API_KEY`. A legacy custom proxy key cannot be imported into the built-in proxy account. Register that endpoint under a new ID and log in separately.
- `/providers use ID MODEL` starts a fresh conversation, clears pinned files, queued images and selected skills, and stops scheduled loops. Restart without endpoint, generic key, tier or fallback overrides to switch. Explicitly resuming a previous conversation still shares its history with the selected provider.
- Register a named endpoint with `provider add ID URL openai` or `provider add ID URL anthropic`. Use `--provider ID` with an explicit model. An existing ID cannot silently change endpoint or protocol.
- Run `migrate --custom-provider ID --dry-run` to inspect a v1 definition. Omit the dry-run flag to import only the name, display label, endpoint and protocol. Use `migrate --credentials ID` separately to import the matching key. Each custom key is bound to the registered ID, URL and protocol.
- Only set `--fallback-provider ID --fallback-model MODEL` if you want that other provider to receive your task, selected files, images, history and tool results. Use `FIXO_FALLBACK_API_KEY` or the fallback provider’s own saved credential. The primary endpoint override and generic key are never forwarded. The task switches for a connection failure, cooldown or temporary HTTP error after eligible retries. Interrupted streams, decoding errors and authentication failures do not trigger this switch. The result records any fallback used.

- `provider ping` sends an authenticated GET to the selected provider’s models endpoint with a four-second timeout. It checks the HTTP status without consulting the model cache or starting a chat. Use `--provider ID` to choose a profile.
- `/providers health` lists chat attempts in this process by request volume. It shows HTTP success over the last 100 attempts, total rate limits and remaining cooldown. Each retry is an attempt. A successful HTTP status does not establish that the stream completed or that edits passed verification.
- Requests can retry connection failures and HTTP 408, 429, 500, 502, 503 or 504 twice with jitter. `Retry-After` accepts seconds or an HTTP date. Delays over 30 seconds defer the endpoint instead of keeping a request open. Consecutive rate, server and connection failures extend local cooldowns up to five, two and three minutes respectively. Longer server delays apply for up to 24 hours in this process.
- `--stream-resume-attempts N` allows 0 to 3 continuations on the same provider for partial text at a complete event boundary. Additional requests may incur charges. Interrupted tool calls and incomplete events are never continued. FIXO buffers resumed text until it can remove an exact replay of the previous response. A response that only repeats the previous text fails the task. The decoder accepts CR, LF and CRLF event streams, including split Unicode characters. Only visible text is eligible for continuation. The default is zero unless the imported v1 stream preference selects automatic recovery or v2 settings enable it.

## Native workflows

- Set `--mode build|plan|explore|scout` or use `/mode`. EXPLORE is read-only. SCOUT exposes only approved web tools and omits pinned files, skills, images, project instructions and the repository map. Switching into or out of SCOUT clears the active conversation. Avoid explicitly resuming confidential history for a web task.
- The full-screen header shows the current mode, provider, selected model and estimated history usage. The percentage covers projected messages and queued images. See `/context` for other overhead. `/model ID` and an explicit choice in `/model list` override the active tier for this conversation. Switching providers clears the override.
- During a task, the full-screen dashboard shows completed requests, files with tracked changes and running jobs. It refreshes after model responses and tool calls. Input and output token totals use provider reports. A dash means no reports and `+` means some requests had no count. Slow displays can skip intermediate frames. Redaction sees the whole stream before subscribers receive a preview.
- Scroll the transcript with Page Up, Page Down, the wheel or the right-hand scrollbar, including while a task runs. Full-screen Markdown wraps fenced code and tables to the available columns. Very narrow or oversized tables fall back to plain text. Credential prompts support cursor keys, Home, End and deletion. Pasting a credential still requires Enter. Escape cancels.
- In the full-screen composer, Tab completes slash commands and `@path` tokens. Ctrl+R searches recent input. Up and Down or Ctrl+P and Ctrl+N browse history. Moving past the most recent entry or pressing Esc during browsing restores the original draft and cursor. Ctrl+A and Ctrl+E move to the start and end of the line. Ctrl+U and Ctrl+K erase back to the start or forward to the end. Ctrl+W removes the preceding word. `--save-history` stores up to 500 filtered single-line entries per workspace. Avoid entering secrets. `/history clear` clears composer history separately from session transcripts.
- Run `undo ID last` or `/undo [ID] last` to undo the latest tracked edit. A native rename restores both paths. Repeat to step back further. FIXO retains up to 64 intermediate file snapshots totaling at most 4 MiB per run, in addition to the original content for full undo. Edits that cancel each other can disappear from the ledger. Older journals support only full undo. Review `diff ID` before restoring a whole run with `undo ID`. An intervening content change or a change to tracked Unix permissions blocks undo on that path.
- Native writes use a temporary file in the destination directory. On Unix the temporary content remains private during journal approval. FIXO drops the temporary file on rejection and records the intended transition in SQLite before publishing. A forced process termination can leave temporary files. FIXO does not sweep unrecognized files from your checkout.
- Use `--rollback-on-failure` to restore journalled file edits on failed, unchecked or cancelled runs. Requests awaiting input keep their changes. The original nonzero status is preserved. Inspect `rolled_back` or `rollback_error` in the result. A conflicting external change stops restoration. This does not reverse shell commands, Git commits, pushes or pull requests. Without the flag use `undo ID` manually.

- On full-screen tasks, a multiple-choice question opens a searchable picker. The answer goes back to the model and grants no permissions. Escape defers the question. Inline and headless tasks return `needs_input` with the choices, so the caller can resume the same history.
- Run `models` or `/model list` to query the chosen provider. Temporary connection and service failures can fall back to a list cached for less than 24 hours. The cache is scoped by endpoint, profile, protocol and credential digest. Changing a key invalidates access to the prior list. Rejected credentials and malformed catalogs produce errors. The result labels the source. Set a tier with `/model-routing fast MODEL` and select it with `--tier fast`. The explicit model flag wins.
- `/map QUERY` ranks paths and exported declarations by query terms, breaking ties by PageRank and path. `/explain` lists up to 50 resolved imports and direct dependents in each direction. It follows static relative JavaScript and TypeScript imports and re-exports, Python relative module imports and conventional Rust file modules. Resolution uses indexed files only. Package aliases, dynamic imports and custom build paths may be missing. For Rust, TypeScript, JavaScript, Python and Go, public symbols are selected using the native syntax tree. `/find` also searches private definitions. `--repo-map` sends a map of up to 8192 bytes with each prompt. `--map-depth` and `--map-files` limit depth and files per directory. Use `/skills show ID`, `/skills use ID` and `/skills clear` to manage the selected skill context. The one-shot equivalent is `--skill ID`. Skills are regular `SKILL.md` files up to 128 KiB. YAML frontmatter can supply `name` and `description`. Project skills require `--trust-project` and take precedence over profile skills of the same name. Read denials apply before discovery. Each selected body is redacted and limited to 8000 characters with a truncation notice. The source file stays intact.
- `search_code` accepts a regular expression or `literal: true`, a file or directory path and an optional `file_pattern`. Results include up to 100 matching lines. Long lines show a redacted excerpt around the first match. Markers report omitted results and entry, input or output limits. Binary files and files over 500,000 bytes are skipped.
- `read_file` accepts optional integer `startLine` and `endLine` together. Line numbers start at one and both ends are included. For files up to 500,000 bytes, excerpts must fit 32,000 bytes and the remaining context budget. The last partial read confines changes to those lines, requires another read after a change, and cannot authorize deleting or renaming the file. An outline alone never confirms file contents.
- `str_replace` works within the last read range. It requires a unique exact target by default, including overlapping matches. Set `expectUnique` to false to use the first match or `replaceAll` to change every match in a fully visible scope. FIXO normalizes LF snippets for consistently CRLF files. If spacing differs it suggests a line to inspect and leaves the file unchanged. The native limit is 500,000 bytes per text file. Approximate matching, untracked mass discard and a whole-repository reset are intentionally excluded.
- Use `/index`, `/find SYMBOL` and `/explain PATH` for a local symbol and import index. The terminal retains the index in memory and reuses unchanged entries. `/select PATH` pins text for subsequent prompts and `/unselect` clears it. Local commands such as `/index`, `/find`, `/view`, `/usage`, `/diff`, `/test` and `/fix-tests` work in a single invocation too. An unsupported slash command returns an error. Use `--task` for a literal prompt beginning with a slash.
- `/trust yes` saves permission for instruction discovery in this canonical workspace. `/trust revoke` clears it for subsequent tasks. This permission does not activate project checks, skills, services or hooks. The explicit `--trust-project` flag stays in force until this process exits.
- For trusted instructions the host considers `.fixo/FIXO.md`, then `FIXO.md` at the root, then the profile copy. It also reads profile `rules/*.md` and, when trusted, `AGENTS.md`, `CLAUDE.md` and Markdown rules under `.fixo`, `.claude` and `.cursor`. The parent reloads guidance before each model request and reports when it changes. SCOUT omits it. The combined limit is 128 KiB. Oversized files, symlinks and read-denied project rules are excluded.
- `/image PATH` or `--image PATH` attaches a project image to the next task. Use `/image list` and `/image clear` to inspect and discard the queue. Each of up to four files can be at most 5 MiB. The client checks file signatures. Image bytes are sent to the provider and omitted from saved transcripts.
- `/memory` lists local facts. `/memory QUERY` ranks up to ten matching notes with TF-IDF and cosine similarity. `/memory history` shows up to 50 recent native task summaries, then imported summaries ordered by descending legacy ID. New completed runs are linked by session ID. This view excludes tool output and assistant responses. Deleting a session also removes its link. With `--recall`, up to five matching facts can enter a task, each limited to 1536 bytes before the truncation marker. SCOUT skips recall. The default keeps these notes local. `/forget confirm` clears native notes, drops the existing memory links and hides imported notes and summaries. Saved sessions remain available through `/sessions`.
- In PLAN mode the model can submit up to three subtasks to `exit_plan_mode` instead of writing a checklist. FIXO orders them by dependencies, turns descriptions into checkboxes and saves a draft. No workers start and listed paths confer no edit permission.
- Run `/plan TASK`, review `/view-plan`, then use `/run-plan REVISION` with explicit edit grants. `/view-plan` lists the files read while planning that remain visible under current rules. The host checks the revision and hashes of inspected files. Saving a new plan replaces its generated phase todos and retains manual items. Starting an approved revision marks its first phase in progress and returns the previously active item to pending. `/todo help` lists local operations. `/forget confirm` clears native workspace notes and hides imported facts. Archived v1 data remains on disk.
- Use `/session` for the full-screen menu, or `/session list`, `/session load ID`, `/session new` and `/session rename ID NAME`. Resume by exact ID, unambiguous ID prefix or unique case-insensitive label within the workspace, in that order. A label can contain letters, numbers, spaces, dots, underscores and dashes up to 64 UTF-16 units. The picker shows the most recent 100 items.
- The menu defaults to keeping a session. `/session delete FULL_ID confirm` permanently deletes the named native record. Imported sessions, unfinished runs and sessions with outstanding undo data are protected. Descendant sessions keep their own conversation copies. Composer history and project memory are independent.
- `/snapshot NAME`, `/rewind TURN` and `/compact` create separate conversation histories. Rewind and compact switch to the new history. `/runs [LIMIT]` lists the last 10 tasks by default, accepts 1 to 100 and excludes snapshots. `/show-run ID` includes a redacted task excerpt of up to 512 characters and start and end times in Unix milliseconds. `/log ID` and `/usage` show the transcript and provider-reported usage. `/usage` follows recorded parent runs even after compaction and rewind. It includes worker and fallback replies. Removing an ancestor breaks that history. A snapshot itself adds no charges. Imported histories may lack recorded usage. Estimates use current local prices, exclude cache discounts and can differ from invoices.
- `/context`, `/context-window` and `/stats` show the estimated message allocation for the next request. `--context-tokens` defaults to 64000 for the parent and each worker. Instructions and tool schemas sit outside this budget and are reported separately using a rough three-byte estimate. When necessary FIXO shortens output previews and drops whole older turns. Current file reads keep their content. If the active turn is still too large, the request stops. This projection leaves the stored messages intact. Resuming starts from a user turn and ignores incomplete tool exchanges. The new branch has its own history. `/context` reports deferred reads and shortened results from the last parent run. Setting `predictiveBudgetPct` to 1 disables the predictive check. Hard limits still apply.
- For parent tool results above 64,000 bytes or 2000 lines, the model receives the beginning and end with a notice. Successful file reads retain all lines in the approved excerpt. `/show-run ID output N` retrieves the retained redacted result using the run ID and number from that notice. This is the tool result after any capture limits. The local database keeps up to 32 such results per workspace, each up to 1 MB. Results expire after seven days and are removed when the database opens or the session is deleted. A notice reports when a copy could not be saved.
- After three identical tool batches with unchanged results and no tracked edits, another identical request stops the task. Polling live jobs is exempt. Repeated access to the same path and range also has a separate eight-access window. Different ranges count separately. An unchanged duplicate read may return a reminder after the third read. Real edits clear the window.
- View tracked changes with `diff ID` or `/diff ID`. `/diff` alone shows visible Git changes against HEAD. It and `/review` omit protected paths and disable external diff programs and text conversion. `/review` checks visible staged and unstaged additions locally against HEAD. It reports up to 100 file and line references for project conventions, confirmation defaults, credential-like text and unfinished work. The output includes a whitespace check. Untracked files and semantic correctness require separate inspection. Undo checks expected contents, including the expected absence of deleted paths. It covers native file tools only. External programs, Git commits and remote operations have independent effects. An interrupted session starts with an incomplete result and keeps completed tool groups. Before publishing a file change, the host records its expected transition in SQLite. On interruption, `diff ID` and `undo ID` compare the path against the before and after hashes. A different value stops recovery. Undo skips files it already restored. This does not recover changes made by shell processes or protect against disk failure.
- `/test` runs approved checks. `/fix-tests` offers failed checks to the model with explicit edit grants. A green run skips the model. The run report keeps the initial failure alongside the subsequent checks. `--repair-attempts N` permits up to three rounds after failed edit verification. Prior failures are retained separately from the final checks. `--workers N` allows up to three one-level delegations. A worker can set `dependsOn` to as many as four earlier job IDs. Missing or unsuccessful prerequisites prevent startup. `jobs ID` and `/jobs ID` show the last saved status and redacted output tail per job. Unfinished entries are checkpoints and never restart processes. After 60 seconds a foreground command returns a job ID for the same process if a background slot is available. A command has a 120 second total deadline and a run can track 16 jobs. The model receives running job IDs and each terminal state change with its exit code when available. The 1500 byte status notice defers excess completions until the next turn. Raw output is only available through tool results. Command jobs retain 64 KiB per stream. Polling reports total byte counts, overflow flags and per-stream deltas. A clipped or incomplete line can be withheld to avoid exposing a partial credential. Large tool responses and saved previews include `previewTruncated` when shortened.
- In the full-screen composer, `/pastes` lists bracketed pastes, `/view ID` previews a paste and `/edit ID` restores it for editing. Use `/view ./1` for a file called `1`. Paste buffers clear after a task and on a conversation reset. `/theme` and `/variant` toggle high contrast. Paste content and MCP registrations are excluded from saved composer history. Submitted content can still appear in session records.
- `/mcp list` shows server sources. `/mcp add NAME COMMAND [ARGS]` saves a workspace registration to the local database. For arguments containing spaces, use `fixo-rs '/mcp add docs ["docs-server","arg with spaces"]'`. Keep credentials out of arguments. `/mcp test NAME` checks the configuration without starting the server. `/mcp remove NAME` removes a workspace entry and can reveal an inherited one. Registration grants no execution rights.
- `/loop 30s PROMPT` schedules read-only prompts for this terminal session, with a five second minimum. Use `/loop list` and `/loop stop all`. These prompts can consume provider credits. `/telemetry on` stores up to 1000 local outcome and count samples across the profile. `/telemetry recent` shows up to 20 from the last 24 hours. `/telemetry report` and the interactive `/doctor` summarize recurring failures in that window. No samples are transmitted. `/telemetry off` stops recording. `/telemetry clear confirm` removes stored samples without deleting sessions.

- Foreground and background BUILD workers with explicit `--allow-edit` grants edit temporary copies of visible files (256 MB per copy by default). Each worker has separate file reads and conversation history. Copies omit Git metadata, ignored files and hidden configuration. Workers cannot launch other workers or run shell commands. The parent checks grants, source hashes, conflicts and configured diagnostics before applying proposals to its journal. The usual final checks still apply.
- With `--workers 2` or `--workers 3`, a BUILD request spanning multiple files can use a dependency graph. FIXO suggests delegation for broad tasks. The model can still solve a task directly. A graph uses one foreground `spawn_subagent` call with `task` and `subtasks` only. Each subtask has an ID, title and persona (`code`, `explore`, `plan` or `reviewer`). Optional fields are `description`, `files` and `dependencies`. Cycles, missing prerequisite IDs and code files outside the parent grants fail before execution. An omitted code file list uses the parent grants. A graph reserves up to eight tool calls per worker from the parent’s remaining budget.
- Independent workers run concurrently in groups with disjoint write targets. The parent checks proposed changes before applying them. A failed group stops later groups. Earlier changes and successful peers’ edits remain available for review unless rollback was requested. The final result still requires the host checks. No Git tool can proceed with unresolved tool failures.
- A reviewer must read every named target and explicitly approve. When the graph contains just a reviewer with explicit writable targets, `--workers 3` and at least one remaining `--repair-attempts` slot can reserve a repair and fresh review. The reservation uses three worker slots and one repair attempt even if the first review succeeds. A second rejection fails the task.
- Cancelling a worker discards its uncollected edits even if the worker finished before the parent received its result. A cancelled prerequisite cannot start a dependent worker. The parent keeps earlier applied edits on failure unless you enabled `--rollback-on-failure`.
- When polling command output with `sinceBytes`, use `stdoutCursor` or `stderrCursor` for the stream you are following. Total byte counts include unfinished lines. The cursor advances after a complete line is safe to display or the job exits. Redaction may cause a line to repeat.
- Collect finished background proposals with `get_command_output` before starting dependent jobs, running Git actions or finishing. A status notification does not apply edits. Uncollected, failed and cancelled workers cannot publish proposals. A conflict detected during preflight rejects the batch. An I/O failure or concurrent change during application can leave earlier edits in the journal. Recover with `undo ID` or enable rollback.
- `--syntax-check sandbox-mock` requires `--allow-lsp` and valid language server diagnostics before native writes, including worker writes. Missing or malformed diagnostics and reported errors block those edits. Warnings alone are permitted. This check is independent of OS isolation.
- With `--allow-lsp`, up to three BUILD file reads can include a list of references in other files. The optional lookup has a 1.5 second deadline per file. It uses up to four declarations and omits hidden paths, denied files and results outside the workspace. Explicit LSP tools have their own timeout. Consecutive queries on the same document reuse a task-local server and synchronize changed text with the advertised full or incremental update mode. If updates are unsupported a changed file gets a fresh server. Switching documents closes the old one. Candidate diagnostics use a separate process. With LSP enabled, `--syntax-check warn` and `block` also send the proposed content to the language server before saving. Block rejects reported errors. When diagnostics are unavailable after two seconds the host reports that fact to the model and relies on its local syntax policy. File access and prior content are checked again before writing.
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

`FIXO_HOME` overrides the profile root. By default macOS uses `~/Library/Application Support/FixO CLI`, Windows uses the roaming data directory under `FixO CLI`, and Linux uses `$XDG_DATA_HOME/fixo-cli` when set or `~/.fixocli` otherwise. Native state lives under `v2/` in the profile. Back up the old profile before importing.

Run `migrate --dry-run --trust-project` to include legacy plugin declarations from the project YAML. The report lists relative script names and project allowlist membership without loading the scripts or importing execution approvals. Omit `--trust-project` to skip the manifest. Port reviewed tools to stdio MCP servers or trusted hooks. There is no automatic JavaScript conversion.

The first session-backed invocation imports both session formats, Markdown, JSON and SQLite project memory, and todo lists. Original `memory.md` files stay in place. Workspaces already imported before Markdown support can run `migrate` to include them. Legacy sessions without an absolute workspace path remain archived but unavailable for automatic resume. The conversation projection contains user and assistant text. Valid legacy labels are preserved, including labels found on a paired snapshot. An explicit unsupported snapshot version or incompatible record kind stops the import. The archive retains original records, including snapshots paired to the same ID. Prior approvals are never replayed.

- `migrate --dry-run` validates available import records without initializing v2 storage.
- `migrate` explicitly imports missing records in a transaction. Conflicting IDs block the import.
- `migrate --status` reports the imported session count without creating or updating the database.
- `migrate --rollback` removes imported rows only and prevents another automatic import. Native sessions, native notes and separately imported credentials remain. To resume using v1, run the existing npm command.
- `migrate --credentials NAME --dry-run` validates the source key, including decryption when needed. It checks registered custom endpoints against legacy metadata. It never opens the OS credential store, so vault availability and conflicts are checked only during import. Migration flags on setup and provider commands are rejected before any changes.
- `migrate --credentials NAME` separately copies a built-in or registered custom provider credential to the OS store. It refuses a conflicting entry. The Linux native keyring can be session-scoped. Test store availability on the target host. The automated tests use synthetic encrypted fixtures and never access personal provider keys.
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

## Live coding benchmark

See [the measured baseline](https://github.com/Abrar-Akhunji/FIXO_CLI/blob/main/docs/migration/live-baseline.md) for the two local models, task results and limitations. Hosted discovery and inference are separate checks. The initial Zen inference requests returned HTTP 429.

Run only with an explicitly chosen model. The following example expects a running OpenAI-compatible server on loopback. For hosted access use a provider ID, model and a dedicated `FIXO_API_KEY` supplied by your environment. Unset endpoint overrides when using a built-in hosted provider. The benchmark sends synthetic prompts and file contents. Each task permits four tool calls. Model requests, including retries, can incur fees. It never runs in normal CI.

```sh
FIXO_PROVIDER=openai FIXO_MODEL=qwen3-small FIXO_API_URL=http://127.0.0.1:18976/v1 \
  cargo run --offline --locked -p xtask -- live-bench target/release/fixo-rs
```

Each case gets a separate workspace and profile. Three single-edit Rust tasks require exact bytes, an independent comparison check and an unchanged neighboring file. The fourth requires an exact read-only answer. No generated program is executed. Standard output contains JSON with elapsed times, request counts and verdicts. A failed case causes a nonzero exit. This tiny suite measures basic tool use and instruction following. It cannot establish general coding accuracy.

## Maintenance and acceptance

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo audit --deny warnings --file Cargo.lock
cargo run --locked -p xtask -- parity
cargo run --locked -p xtask -- startup target/release/fixo-rs
cargo run --locked -p xtask -- package-preview
cargo run --locked -p xtask -- verify-preview
cargo run --locked -p xtask -- archive-preview
cargo run --locked -p xtask -- release-gate
```

The `sandbox-matrix` job validates the six archived reports from the same workflow run. To repeat this check, download the trusted run's `sandbox-*` artifact directories under `target/reports` and run `cargo run --locked -p xtask -- verify-sandboxes target/reports` at that commit. This checks the revision in each filename, OS, architecture, backend, CLI version and individual profile results. Reports are unsigned and require a trusted source. This check does not modify the compatibility inventory or authorize publication.

The audit job installs the same CLI with `cargo install cargo-audit --version 0.23.0 --locked --no-default-features`. It refreshes the public advisory database and checks the complete lockfile, including target-specific dependencies. The audit requires network access.

After the release build, `package-preview` produces an unsigned host directory under `target/preview` with an executable, notices, a dependency list and SHA-256 checksums. The staged documentation includes the compatibility inventory and frozen tool and provider schemas. `archive-preview` needs the host `tar` utility. It checks the staged binary against the release build, creates a `.tar.gz` under `target/artifacts`, extracts it in a temporary directory, verifies the file list and checksums, and starts the extracted executable to confirm its version. The extracted installer must copy the exact release bytes into a fresh directory and refuse to replace an existing executable. Two fresh installed processes then save and retrieve a note in a temporary profile with an empty project directory as the only entry on `PATH`. An adjacent SHA-256 file covers the archive. Checksums detect corruption. They do not establish publisher identity.

The native test fixture binds a loopback socket. No live provider or billing is needed. Provider rows cover the v1 endpoint and protocol, model discovery, authentication headers, a streamed file read, its tool result, usage and a 401 response. The OpenRouter, Zen, NVIDIA and Cerebras adapters identify this client as FIXO instead of inheriting third-party attribution. Live service compatibility, account-specific models, rate limits and billing remain separate release checks. The startup utility times 20 fresh processes per command, discarding a warm-up. Keep network and model timing separate.

`cargo run --locked -p xtask -- contracts` prints the legacy tool argument inventory. The parity check compares it with [the captured schemas](tool-contracts.json). The equivalent `provider-contracts` command captures [provider endpoints and protocols](provider-contracts.json). Executable tests consume the snapshots directly. Git publication tests use local bare repositories and a fake GitHub CLI on Unix. The native tests also check all 33 tool names, 71 argument names and types, and required fields. These checks cover the schema separately from tool behavior.

The [compatibility inventory](parity.json) tracks the v1 definitions, command entries, flags, provider names and test files. Its test-file entries represent whole suites. The inventory also checks 53 individual cases against their original test titles across runtime, OS isolation, sandbox profiles, pre-save diagnostics, stream recovery, background jobs and job notifications. The two sandbox suites are replacements. CI checks the packaged binary on Linux, macOS and Windows for both x64 and ARM64. The matrix job requires six reports for the same commit before it runs the inventory gate. Windows devbox writes go to a disposable copy and all Windows profiles deny network access. Profile overrides can strengthen isolation. Arbitrary additional writable host paths are unsupported. Other suite entries do not establish case-by-case coverage. The runtime replacements use whole-checkout OS locks, explicit grants for shell commands and delegation suggestions based on named files and task wording. `parity` checks the reference inventory and requires a named native test for every partial and accepted entry. Partial rows indicate work in progress. A named test is evidence for that behavior only. Replaced behaviors include task-scoped subprocesses, explicit command grants, bounded local output retention and journal-based undo. The native tool never runs a legacy JavaScript plugin directly. `release-gate` rejects incomplete mappings. It checks the inventory only. Platform results, live provider behavior and distribution readiness require separate evidence.

Native tests use the installed Git and a temporary repository for local review. Search tests inspect requests without sending credentials externally, and exercise HTTP limits on loopback. The Rust workspace accepts only project-relative tool paths. FIXO protects its own source tree when opened from a subdirectory too. Private key blocks cause file reads to fail and code searches to skip the file, even when only a middle line was requested. Redaction recognizes common credential formats after stripping terminal escapes. It cannot identify arbitrary confidential data.

### Before a stable release

1. Keep the six platform jobs, sandbox matrix and dependency audit green for the intended release commit. Test migration and rollback with disposable copies of real v1 profiles, including OS key stores, process interruption during edits and conflicting user changes.
2. Compare representative tasks with the frozen CLI. Check interactive approvals, accessibility, history, dialogs and cancellation on physical terminals. Decide whether any workloads require jobs to survive across prompts. Native jobs currently end before verification. Review and port required JavaScript extensions to MCP or hooks.
3. Run account-backed provider checks with explicit spending limits. Measure task accuracy and latency independently of the deterministic fixtures.
4. Verify signed installers, upgrades and rollback on each supported host before changing npm aliases or retiring the TypeScript reference. The push workflow signs portable archive digests after all platform checks. It never publishes a stable release.
