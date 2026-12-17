#!/usr/bin/env node
process.on("warning", (warning) => {
  if (
    warning.name === "ExperimentalWarning" &&
    warning.message.includes("SQLite")
  ) {
    return;
  }
});
/**
 * FixO CLI — Entry Point
 *
 * Boot sequence:
 * 1. Start the full-screen interactive session on a TTY; keep a compact
 *    inline banner for one-shot and non-interactive commands.
 * 2. Load global config (~/.fixocli/config.json)
 * 3. If first run → run setup wizard
 * 4. Load project config (.freellmapi.yml) if present
 * 5. Print the session header
 * 6. Launch interactive REPL
 */
import fs from "fs";
import path from "path";
import { loadConfig, saveConfig, DEFAULT_API_URL } from "./config.js";
import { runSetupWizard } from "./setup-wizard.js";
import { startREPL } from "./ui/prompt.js";
import type { ProjectConfig } from "./types.js";
import yaml from "js-yaml";

import { C } from "./ui/colors.js";
import {
  renderLogo,
  renderSessionHeader,
} from "./ui/index.js";
import {
  headlessExitCode,
  headlessStatusLine,
} from "./runtime/headless-contract.js";

/* ──────────────────────── CLI Args ──────────────────────── */

function parseArgs(): {
  help: boolean;
  version: boolean;
  verbose: boolean;
  yes: boolean;
  model?: string;
  port?: number;
  task?: string;
  resume?: string;
  sandboxMode?: "guard" | "os-sandbox";
  diagnose: boolean;
  maxTurns?: number;
} {
  const args = process.argv.slice(2);
  const result = {
    help: false,
    version: false,
    verbose: false,
    yes: false,
    diagnose: false,
    model: undefined as string | undefined,
    port: undefined as number | undefined,
    task: undefined as string | undefined,
    resume: undefined as string | undefined,
    sandboxMode: undefined as "guard" | "os-sandbox" | undefined,
    maxTurns: undefined as number | undefined,
  };

  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    switch (arg) {
      case "--help":
      case "-h":
        result.help = true;
        break;
      case "--version":
      case "-V":
        result.version = true;
        break;
      case "--verbose":
      case "-v":
        result.verbose = true;
        break;
      case "--yes":
      case "-y":
        result.yes = true;
        break;
      case "--model":
      case "-m":
        if (i + 1 < args.length) result.model = args[++i];
        break;
      case "--port":
      case "-p":
        if (i + 1 < args.length) result.port = parseInt(args[++i], 10);
        break;
      case "--resume":
      case "-r":
        if (i + 1 < args.length) result.resume = args[++i];
        break;
      case "--max-turns": {
        const raw = i + 1 < args.length ? args[++i] : "";
        const n = Number(raw);
        if (!Number.isInteger(n) || n < 1) {
          console.error(
            `--max-turns requires a positive integer, received '${raw || ""}'.`,
          );
          process.exit(1);
        }
        result.maxTurns = n;
        break;
      }
      case "--task":
      case "-t":
        if (i + 1 < args.length && !result.task) {
          result.task = args.slice(i + 1).join(" ");
          i = args.length; // consume rest
        }
        break;
      case "--sandbox-mode":
        if (i + 1 < args.length) {
          const v = args[++i];
          if (v === "guard" || v === "os-sandbox") {
            result.sandboxMode = v;
          } else {
            console.error(
              `Invalid --sandbox-mode value '${v}'. Expected 'guard' or 'os-sandbox'.`,
            );
            process.exit(1);
          }
        }
        break;
      case "--diagnose":
      case "doctor":
        result.diagnose = true;
        break;
      default:
        // If no flag, treat rest as task
        if (!arg.startsWith("-") && !result.task) {
          result.task = args.slice(i).join(" ");
          i = args.length;
        }
        break;
    }
  }

  return result;
}

function printHelpMessage(): void {
  console.log(`
${C.LAVA}${C.BOLD}FixO CLI${C.RESET} — Autonomous Free Multi-Provider LLM Coding Tool

${C.BOLD}USAGE${C.RESET}
  fixo                           Start interactive REPL
  fixo "fix the bug"             Run a one-shot task
  fixo --help                    Show this help

${C.BOLD}OPTIONS${C.RESET}
  -h, --help          Show help
  -V, --version       Show version
  -v, --verbose       Enable verbose/debug output
  -y, --yes           Allow low-risk actions without repeated prompts
  -m, --model <name>  Set the model (default: auto)
  -p, --port <port>   Proxy server port (default: 3001)
  -t, --task <text>   Run a one-shot task
  -r, --resume <id>   Resume a saved session in BUILD
  --max-turns <n>     Stop after N tool calls. Hitting the cap is incomplete
  --sandbox-mode <m>  Override session sandbox: 'guard' (default) or 'os-sandbox'
  -d, --diagnose      Run system telemetry diagnostics (or: fixo doctor)

${C.BOLD}INTERACTIVE COMMANDS${C.RESET}
  /help               Show all commands
  /model [name|list]  Set model or list available models
  /providers          Connect built-in or custom AI providers
  /mode [mode]        Set PLAN/BUILD/EXPLORE/SCOUT mode
  /select [file]      Pin a file for agent context
  /unselect           Clear all pinned files
  /plan <task>        Generate a structured execution plan
  /run-plan           Execute the last saved plan
  /diff               Show git diff
  /undo               Roll back files. Does not rewind the conversation
  /snapshot [label]   Create a named git snapshot
  /log                Show recent git commits
  /clear              Clear conversation
  /compact            Summarise & compress conversation
  /stats              Show usage statistics
  /session            Manage sessions (list|load|new)
  /resume [id]        List or reload a saved session for this workspace
  /rewind <turn>      Drop later conversation turns. Does not change files
  /runs               List recent FixO task ledgers
  /show-run <id>      Show details of a specific run
  /review             Review current git diff
  /test               Run detected project checks
  /fix-ci             Fix CI failures (paste logs)
  /memory             Show project memory
  /remember <fact>    Add a project fact to memory
  /forget             Clear all project memory
  /index              Build local repo index
  /find <query>       Search the repo index
  /explain <target>   Explain a file or symbol
  /skills             List registered skill profiles
  /doctor             Run FixO diagnostics
  /theme              Toggle Dark Void / Inverted theme
  /exit               Exit

${C.BOLD}EXAMPLES${C.RESET}
  ${C.SNOW4}# Start interactive mode${C.RESET}
  fixo

  ${C.SNOW4}# One-shot task${C.RESET}
  fixo "add input validation to user.ts"

  ${C.SNOW4}# Use a specific model${C.RESET}
  fixo -m gemini-2.5-flash "explain this codebase"
  `);
}

/* ──────────────────────── Project Config ──────────────────────── */

const KNOWN_CONFIG_KEYS = new Set([
  "model",
  "checkCommand",
  "autoCommit",
  "policy",
  "executionMode",
  "maxAttempts",
  "systemPrompt",
  "plugins",
  "trustedPlugins",
]);

function loadProjectConfig(cwd: string): ProjectConfig | undefined {
  const yamlPath = path.join(cwd, ".freellmapi.yml");
  const yamlAltPath = path.join(cwd, ".freellmapi.yaml");

  let configPath: string | undefined;
  if (fs.existsSync(yamlPath)) configPath = yamlPath;
  else if (fs.existsSync(yamlAltPath)) configPath = yamlAltPath;

  if (!configPath) return undefined;

  try {
    const content = fs.readFileSync(configPath, "utf-8");
    const doc = yaml.load(content) as Record<string, unknown>;
    if (!doc || typeof doc !== "object") return undefined;

    for (const key of Object.keys(doc)) {
      if (!KNOWN_CONFIG_KEYS.has(key)) {
        console.warn(
          `${C.YELLOW}⚠ Unknown config key "${key}" in ${path.basename(configPath)}${C.RESET}`,
        );
      }
    }

    const config: ProjectConfig = {};
    if (typeof doc.model === "string") config.model = doc.model;
    if (typeof doc.checkCommand === "string")
      config.checkCommand = doc.checkCommand;
    if (doc.autoCommit !== undefined)
      config.autoCommit = Boolean(doc.autoCommit);
    if (typeof doc.policy === "string")
      config.policy = doc.policy as ProjectConfig["policy"];
    if (typeof doc.executionMode === "string")
      config.executionMode =
        doc.executionMode as ProjectConfig["executionMode"];
    if (doc.maxAttempts !== undefined)
      config.maxAttempts = parseInt(String(doc.maxAttempts), 10);
    if (typeof doc.systemPrompt === "string")
      config.systemPrompt = doc.systemPrompt;
    if (Array.isArray(doc.plugins)) config.plugins = doc.plugins.map(String);
    if (Array.isArray(doc.trustedPlugins))
      config.trustedPlugins = doc.trustedPlugins.map(String);

    return config;
  } catch {
    return undefined;
  }
}

/* ──────────────────────── Main ──────────────────────── */

async function main(): Promise<void> {
  // Node version check (major >= 20)
  const nodeMajor = parseInt(process.versions.node.split(".")[0], 10);
  if (nodeMajor < 20) {
    console.error(
      `${C.RED}Error: FixO CLI requires Node.js version 20.0.0 or higher (current version: ${process.version}).${C.RESET}`,
    );
    process.exit(1);
  }

  const args = parseArgs();
  const fullScreenSession = process.env.NODE_ENV !== "test" &&
    process.env.FIXO_UI !== "inline" &&
    process.stdin.isTTY === true && process.stdout.isTTY === true &&
    !args.task && !args.help && !args.version && !args.diagnose;
  if (!fullScreenSession && !args.help && !args.version && !args.diagnose) {
    renderLogo();
  }

  if (args.help) {
    printHelpMessage();
    process.exit(0);
  }

  if (args.version) {
    try {
      const pkgPath = new URL("../package.json", import.meta.url);
      const pkg = JSON.parse(fs.readFileSync(pkgPath, "utf-8"));
      console.log(`fixo-cli v${pkg.version}`);
    } catch {
      console.log("fixo-cli v1.0.0");
    }
    process.exit(0);
  }

  if (args.diagnose) {
    const { diagnoseFailures } = await import("./agent/telemetry.js");
    const hints = diagnoseFailures();
    console.log(`\n${C.LAVA}${C.BOLD}FixO System Diagnostics${C.RESET}\n`);
    if (hints.length === 0) {
      console.log(
        `${C.GREEN}✔ No systemic failures detected in recent telemetry.${C.RESET}\n`,
      );
    } else {
      for (const hint of hints) {
        const icon =
          hint.severity === "error"
            ? "✖"
            : hint.severity === "warn"
              ? "⚠"
              : "ℹ";
        const color =
          hint.severity === "error"
            ? C.RED
            : hint.severity === "warn"
              ? C.YELLOW
              : C.SNOW4;
        console.log(
          `${color}${icon} [${hint.severity.toUpperCase()}] ${hint.summary} (count: ${hint.count})${C.RESET}`,
        );
        console.log(`  Suggestion: ${hint.suggestion}\n`);
      }
    }
    process.exit(0);
  }

  // ──── Step 1: Load config ────
  let config = loadConfig();

  // Pillar 3 — LSP pre-flight. Run a synchronous PATH check for
  // common language servers and warn (not block) the user if
  // none are present. The full pre-save gate is still wired in
  // via the `LspPreSaveGate` and falls back to a brace-balance
  // check when `FIXO_LSP_FALLBACK=syntax-only` is set.
  try {
    const { checkLspSanity } = await import("./lsp/syntax-fallback.js");
    const sanity = checkLspSanity(process.env);
    if (!sanity.ok) {
      console.warn(
        `${C.YELLOW}⚠  ${sanity.reason}${C.RESET}\n` +
          `${C.SNOW4}   Set FIXO_LSP_FALLBACK=syntax-only to enable brace-balance fallback.${C.RESET}`,
      );
    }
  } catch {
    // best-effort — never block boot on this check
  }

  // ──── Step 2: First-run wizard & Validation ────
  const needsSetup =
    !config._firstRunComplete ||
    (config.provider_mode === "proxy" &&
      (!config.freellmapi_api_key || !config.apiUrl)) ||
    (config.provider_mode === "direct" && !config.directProvider?.name);

  if (needsSetup) {
    config = await runSetupWizard();
    saveConfig(config);
  } else if (
    config.provider_mode === "proxy" &&
    config.freellmapi_api_key &&
    config.apiUrl
  ) {
    // Proxy mode: validate the FreeLLMAPI key by pinging /models.
    // Direct mode skips this — the proxy isn't in the loop at all.
    try {
      const controller = new AbortController();
      const timeoutId = setTimeout(() => controller.abort(), 5000);
      const res = await fetch(`${config.apiUrl}/models`, {
        headers: { Authorization: `Bearer ${config.freellmapi_api_key}` },
        signal: controller.signal,
      });
      clearTimeout(timeoutId);
      if (res.status === 401 || res.status === 403) {
        console.warn(
          `${C.YELLOW}⚠ Warning: API Key appears invalid (HTTP ${res.status}). You may need to re-run setup.${C.RESET}`,
        );
      } else if (res.ok) {
        const payload = await res.json().catch(() => null);
        const { parseProxyCatalog } =
          await import("./agent/providers-manager.js");
        const ids = parseProxyCatalog(payload);
        if (ids.length > 0) {
          const known = new Set(ids);
          const stale = (name?: string) =>
            Boolean(name && name !== "auto" && !known.has(name));
          let changed = false;
          if (stale(config.defaultModel)) {
            config.defaultModel = "auto";
            changed = true;
          }
          if (config.lastSession && stale(config.lastSession.model)) {
            config.lastSession = {
              ...config.lastSession,
              model: "auto",
              updatedAt: new Date().toISOString(),
            };
            changed = true;
          }
          if (changed) {
            saveConfig(config);
            console.log(
              `${C.YELLOW}Saved model is not in the proxy catalog. Switched to auto.${C.RESET}`,
            );
          }
        }
      }
    } catch (_err: unknown) {
      console.warn(
        `${C.YELLOW}⚠ Warning: Could not validate API key (connection failed). Proceeding in offline mode or assuming temporary network issue.${C.RESET}`,
      );
    }
  } else if (config.provider_mode === "direct") {
    if (config.lastSession?.provider && config.lastSession?.model) {
      try {
        const { ProvidersManager } =
          await import("./agent/providers-manager.js");
        ProvidersManager.hydrateVault();
        ProvidersManager.setModelProviderHint(
          config.lastSession.model,
          config.lastSession.provider,
        );
        // Fire-and-forget background cache warm
        ProvidersManager.fetchRemoteModels(config.lastSession.provider).catch(
          () => {},
        );
      } catch (_err: unknown) {
        // best-effort
      }
    } else if (config.directProvider) {
      // Direct mode: hydrate the in-memory vault from the persisted
      // providers store and register a model→provider hint so the
      // first request resolves correctly without the user having to
      // visit the /model picker.
      try {
        const { ProvidersManager } =
          await import("./agent/providers-manager.js");
        ProvidersManager.hydrateVault();
        ProvidersManager.setModelProviderHint(
          config.directProvider.defaultModel,
          config.directProvider.name,
        );
      } catch (_err: unknown) {
        // best-effort — vault hydration failure surfaces later as a
        // clear "no key for provider X" error at request time.
      }
    }
  }

  // ──── Apply CLI overrides ────
  if (args.sandboxMode) {
    config.preferences.safety.sandboxMode = args.sandboxMode;
    if (args.sandboxMode === "os-sandbox") {
      // Loud, visible boot-time check so the user finds out at start
      // — not at the first run_command — if the platform binary is
      // missing.
      try {
        const { probeSandbox } = await import("./runtime/os-sandbox.js");
        const probe = probeSandbox();
        if (!probe.ok) {
          console.warn(
            `${C.YELLOW}⚠ --sandbox-mode os-sandbox requested but unavailable: ${probe.reason}${C.RESET}`,
          );
        }
      } catch (_err: unknown) {
        // best-effort — sandbox check failure is non-blocking at boot
      }
    }
  }

  if (args.port) {
    if (config.apiUrl) {
      try {
        const url = new URL(config.apiUrl);
        url.port = args.port.toString();
        config.apiUrl = url.toString();
      } catch {
        config.apiUrl = `http://localhost:${args.port}/v1`;
      }
    } else {
      config.apiUrl = `http://localhost:${args.port}/v1`;
    }
  }

  // ──── Step 3: Load project config ────
  const cwd = process.cwd();
  
  const os = await import("os");
  const home = os.homedir();
  if (cwd === home || cwd === "/") {
    console.error(
      `${C.RED}Error: FixO CLI cannot be run directly from the home directory (~) or root (/).\n` +
      `Please navigate to a specific project directory before running FixO.${C.RESET}`
    );
    process.exit(1);
  }

  const projectConfig = loadProjectConfig(cwd);

  // ──── Step 3.5: Initialize MCP & Plugins ────
  const { mcpManager, mcpBridgeManager, initializePlugins } =
    await import("./agent/tool-executor.js");
  await mcpManager.initialize();
  await mcpBridgeManager.initialize(cwd);

  const { skillsManager } = await import("./agent/skills.js");
  skillsManager.initialize(cwd);

  await initializePlugins(cwd, projectConfig);

  // Register shutdown hook
  process.on("exit", () => {
    mcpManager.shutdown();
    mcpBridgeManager.shutdown();
  });

  // ──── Apply CLI overrides ────
  const model =
    args.model ??
    projectConfig?.model ??
    config.lastSession?.model ??
    config.defaultModel;
  const verbose = args.verbose;

  // ──── Step 4: Launch ────
  if (args.task) {
    // One-shot mode: route and run task, then exit
    const { routeAndExecute } = await import("./agent/task-router.js");
    const { SingleAgent } = await import("./agent/single-agent.js");
    const { ConversationManager } = await import("./agent/conversation.js");
    const agent = new SingleAgent(verbose);
    const conversation = new ConversationManager();

    const routed = await routeAndExecute(
      args.task,
      {
        task: args.task,
        model: model ?? "auto",
        cwd,
        verbose,
        selectedFiles: [],
        systemPromptOverride: projectConfig?.systemPrompt,
        checkCommand: projectConfig?.checkCommand,
        policy: projectConfig?.policy ?? config.preferences.policy,
        yes: args.yes,
        maxTurns: args.maxTurns,
      },
      {
        agent,
        conversation,
        rl: null,
        verbose,
        projectConfig,
      },
    );
    const result = routed.result;
    const { resolvePlanRequest, planFromResult } = await import("./agent/plan-workflow.js");
    const planRequest = resolvePlanRequest(args.task);
    if (planRequest.planning) {
      const plan = planFromResult(planRequest.task, result);
      if (plan) {
        const { savePlanDocument } = await import("./planner.js");
        const { replacePlanTodos } = await import("./context/todo.js");
        plan.status = "saved";
        savePlanDocument(cwd, plan);
        replacePlanTodos(cwd, plan.phases ?? [], false);
      }
    }

    // Print final stats
    const modelPart = result.model ? `${result.model} · ` : "";
    console.log(
      `\n${C.SNOW4}${modelPart}${result.tokensUsed.total_tokens} tokens · ${result.toolCallCount} tool calls · ${(result.durationMs / 1000).toFixed(1)}s${C.RESET}`,
    );

    try {
      const { SessionManager } = await import("./agent/conversation.js");
      const sessionId = SessionManager.saveSession(
        conversation,
        result.model ?? model ?? "auto",
        result.modifiedFiles,
        result.tokensUsed,
        undefined,
        undefined,
        cwd,
      );
      console.log(`session ${sessionId}`);
    } catch {
      // A missing session id does not change the completion line.
    }

    console.log(planRequest.planning && result.success ? "plan-only" : headlessStatusLine(result));

    const { stopLspManager } = await import("./agent/tool-executor.js");
    await stopLspManager();

    process.exit(headlessExitCode(result.success));
  }

  // Interactive REPL mode — print the session header before
  // handing off to startREPL so the boot sequence is:
  // logo → command grid → session header → › prompt.
  const sessionModel = model ?? "auto";
  const envEndpoint = process.env.FIXO_API_URL?.trim();
  let resolvedEndpoint: string;
  let providerLabel: string;
  if (config.provider_mode === "direct") {
    const { ProvidersManager } = await import("./agent/providers-manager.js");
    const providerName =
      config.lastSession?.provider ?? config.directProvider?.name;
    const def = providerName
      ? ProvidersManager.getDefinition(providerName)
      : undefined;
    resolvedEndpoint = envEndpoint || def?.baseUrl || "direct";
    providerLabel = providerName ?? "auto";
  } else {
    resolvedEndpoint = envEndpoint || config.apiUrl || DEFAULT_API_URL;
    providerLabel = "auto";
  }
  if (!fullScreenSession) renderSessionHeader({
    status: "new",
    startedAt: new Date().toISOString(),
    provider: providerLabel,
    model: sessionModel,
    mode: "BUILD",
    routing: "auto",
    contextWindow: "200k",
    endpoint: resolvedEndpoint,
    endpointFromEnv: Boolean(envEndpoint),
  });
  await startREPL({
    config,
    projectConfig,
    cwd,
    verbose,
    resume: args.resume,
  });

  const { stopLspManager } = await import("./agent/tool-executor.js");
  await stopLspManager();
}

// ──── Run ────
main().catch((error) => {
  console.error(`${C.RED}Fatal error: ${error.message ?? error}${C.RESET}`);
  process.exit(1);
});
