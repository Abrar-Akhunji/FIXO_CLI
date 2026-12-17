import { commandRegistry } from "./commands/index.js";
import { stopAllLoops } from "./commands/loop-command.js";
import type { AbortableTask, CommandContext } from "./commands/types.js";
/**
 * Interactive REPL shell for FixO CLI.
 * Provides command handling, file pinning, model selection,
 * and routes user input to the SingleAgent.
 */
import readline from "readline";
import fs from "fs";
import path from "path";
import os from "os";
import * as p from "./prompts.js";
import { SingleAgent } from "../agent/single-agent.js";
import { ConversationManager, SessionManager, suggestSessionLabel } from "../agent/conversation.js";
import { GitManager } from "../git/git-manager.js";
import type { AgentContext, ProjectConfig } from "../types.js";
import type { ChatContentBlock } from "../shared/types.js";
import { getStateDir, type FreeLLMConfig } from "../config.js";
import { WorkspaceGuard } from "../workspace-guard.js";
import { listRuns, showRun } from "../runtime/task-session.js";
import { checkPermission } from "../agent/permissions.js";
import { redactedEnv, redactSecrets } from "../runtime/redaction.js";
import { buildIndex, explainIndexedTarget, findInIndex } from "../indexer.js";
import {
  mcpManager,
  mcpBridgeManager,
  detachCurrentForegroundCommand,
} from "../agent/tool-executor.js";
import { getBackgroundJobRegistry } from "../runtime/background-jobs.js";
import { ProvidersManager } from "../agent/providers-manager.js";

import { C, colors } from "./colors.js";
import { COMMANDS_WITH_DESC, printHelp, formatInputPaths } from "./render.js";
import { renderStatusBar, type CLIState } from "./render-primitives.js";
import { SessionScreen } from "./session-screen.js";
import { renderMarkdown } from "./markdown-stream.js";
import {
  classifyBracketedPaste,
  completeActiveToken,
  isSlashPrefix,
  nextHighlight,
  rankSlashCommands,
  replaceComposerLine,
} from "./composer-input.js";
import { loadPlan, savePlanDocument } from "../planner.js";
import { PLAN_RESEARCH_INSTRUCTIONS, planFromResult, resolvePlanRequest } from "../agent/plan-workflow.js";
import { replacePlanTodos } from "../context/todo.js";
import { reviewGeneratedPlan } from "./commands/task-commands.js";

const c = colors;

/* ──────────────────────── Stats Tracker ──────────────────────── */

export interface SessionStats {
  totalPromptTokens: number;
  totalCompletionTokens: number;
  totalToolCalls: number;
  totalTasks: number;
  totalDurationMs: number;
}

/* ──────────────────────── REPL ──────────────────────── */

export interface PromptOptions {
  config: FreeLLMConfig;
  projectConfig?: ProjectConfig;
  cwd: string;
  verbose: boolean;
  resume?: string;
}

export async function startREPL(options: PromptOptions): Promise<void> {
  const { config, projectConfig, cwd, verbose, resume } = options;

  // ──── Initialize components ────
  const agent = new SingleAgent(verbose);
  const conversation = new ConversationManager();
  const git = new GitManager(cwd);
  const guard = new WorkspaceGuard(cwd);

  // Initialize local skills and local MCP bridge
  const { skillsManager } = await import("../agent/skills.js");
  skillsManager.initialize(cwd);
  await mcpBridgeManager.initialize(cwd);

  const bgReg = getBackgroundJobRegistry(cwd);
  const onBgJobFinished = (job: any) => {
    const exitText =
      job.exitCode === 0
        ? `${c.green}exited with code 0${c.reset}`
        : `${c.red}failed with code ${job.exitCode ?? "?"}${c.reset}`;
    process.stdout.write(
      `\n  ${c.dim}[bg-job]${c.reset} ${c.bold}${job.id}${c.reset} (${(job.cmd || "").slice(0, 40)}) ${exitText}\n`,
    );
    if (isPrompting) {
      rl.prompt(true);
    }
  };
  bgReg.on("job-finished", onBgJobFinished);

  const { randomUUID } = await import("node:crypto");
  let currentSessionId: string = randomUUID();
  let currentSessionLabel: string | undefined;
  let sessionModifiedFiles: string[] = [];
  let restoredTokenUsage: { prompt: number; completion: number } | undefined;
  let currentMode: "PLAN" | "BUILD" | "EXPLORE" | "SCOUT" = "BUILD";
  let alwaysApprove = false;

  let currentModel = projectConfig?.model ?? config.defaultModel ?? "auto";
  conversation.setContextLimit(currentModel);
  let selectedFiles: string[] = [];
  // Image (or future non-text) blocks the user has queued with
  // `/image`. Drained into AgentContext.pendingAttachments on the
  // next non-slash input, then cleared.
  let pendingAttachments: ChatContentBlock[] = [];

  // ──── --resume <id> ────
  if (resume) {
    try {
      const { loadSnapshot, listSnapshots } =
        await import("../runtime/session-snapshots.js");
      const result = loadSnapshot(cwd, resume);
      if (!result.ok || !result.snapshot) {
        const { SessionManager } = await import("../agent/conversation.js");
        let saved: Awaited<ReturnType<typeof SessionManager.findSession>> | null =
          null;
        try {
          saved = SessionManager.findSession(resume);
        } catch {
          saved = null;
        }
        if (
          saved &&
          (!saved.cwd || path.resolve(saved.cwd) === path.resolve(cwd))
        ) {
          conversation.importHistory(saved.history);
          conversation.setSummary(saved.summary || "");
          currentModel = saved.model;
          conversation.setContextLimit(currentModel);
          currentMode = "BUILD";
          currentSessionId = saved.sessionId;
          currentSessionLabel = saved.label;
          sessionModifiedFiles = [...(saved.modifiedFiles || [])];
          restoredTokenUsage = {
            prompt: saved.tokenUsage?.prompt_tokens || 0,
            completion: saved.tokenUsage?.completion_tokens || 0,
          };
          console.log(
            `\n${c.green}✓ Resumed session${c.reset} ${c.dim}${saved.sessionId}${c.reset}`,
          );
          console.log(
            `  ${c.dim}messages=${saved.history.length} model=${saved.model} mode=BUILD${c.reset}`,
          );
        } else {
          console.log(
            `\n${c.red}✗ Resume failed: ${result.error ?? "unknown error"}${c.reset}`,
          );
          const available = listSnapshots(cwd);
          if (available.length > 0) {
            console.log(
              `\n${c.dim}Available snapshots for this workspace:${c.reset}`,
            );
            for (const s of available.slice(0, 5)) {
              console.log(
                `  ${c.cyan}${s.id}${c.reset}  ${c.dim}(${s.items} items, ${s.tokens} tokens)${c.reset}`,
              );
            }
          }
          const sessions = SessionManager.listSessions(cwd);
          if (sessions.length > 0) {
            console.log(
              `\n${c.dim}Saved sessions for this workspace:${c.reset}`,
            );
            for (const s of sessions.slice(0, 5)) {
              console.log(
                `  ${c.cyan}${s.sessionId}${c.reset}  ${c.dim}(${s.messageCount} msgs)${c.reset}`,
              );
            }
          }
          process.exit(1);
        }
      } else {
        const snap = result.snapshot;
        conversation.restoreFromSnapshot(
          snap.conversation.map((m) => ({
            role: m.role,
            content: m.content,
            name: m.name,
          })),
          snap.summary ?? "",
          snap.tokens,
        );
        currentModel = snap.model;
        conversation.setContextLimit(currentModel);
        currentMode = "BUILD";
        selectedFiles = [...snap.selectedFiles];
        currentSessionId = snap.id;
        currentSessionLabel = snap.label;
        restoredTokenUsage = { prompt: snap.tokens, completion: 0 };
        console.log(
          `\n${c.green}✓ Resumed session${c.reset} ${c.dim}${snap.id}${c.reset}`,
        );
        console.log(
          `  ${c.dim}messages=${snap.conversation.length} tokens=${snap.tokens} model=${snap.model} mode=BUILD${c.reset}`,
        );
        if (snap.summary) {
          console.log(`  ${c.dim}summary: ${snap.summary}${c.reset}`);
        }
      }
    } catch (err) {
      console.log(
        `\n${c.red}✗ Resume failed: ${(err as Error).message}${c.reset}`,
      );
      process.exit(1);
    }
  }

  let isPrompting = false;
  let isTaskRunning = false;
  let currentRunningAgent: AbortableTask | null = null;
  let activeSuggestionsCount = 0;
  interface AutocompleteOption {
    display: string;
    value: string;
    desc: string;
  }

  let currentMatches: AutocompleteOption[] = [];
  let highlightedIndex = 0;
  let workspaceFiles: string[] = [];
  import("../indexer.js")
    .then(({ loadIndex }) => loadIndex(cwd))
    .then((index) => {
      workspaceFiles = index.files.map((f) => f.path);
    })
    .catch(() => {
      // Ignore
    });

  let lastPromptRow = 0;
  let mouseReportingEnabled = false;
  let lastSuggestionFrame = "";

  const restoredHistory = conversation.exportHistory();
  let stats: SessionStats = {
    totalPromptTokens: restoredTokenUsage?.prompt ?? 0,
    totalCompletionTokens: restoredTokenUsage?.completion ?? 0,
    totalToolCalls: restoredHistory.filter((message) => message.role === "tool").length,
    totalTasks: restoredHistory.filter((message) => message.role === "user").length,
    totalDurationMs: 0,
  };

  // ──── Paste State ────
  interface PasteAttachment {
    id: number;
    content: string;
    lines: number;
  }
  let pendingPastes: PasteAttachment[] = [];
  let pasteIdCounter = 1;
  let isPasting = false;
  let pasteBuffer = "";
  const screenQueue: Array<{ text: string; pastes: PasteAttachment[] }> = [];
  let screenProcessing = false;

  /** Builds the inline token string that goes INTO the rl line buffer. */
  function pasteToken(id: number, lineCount: number): string {
    return `[Paste #${id} +${lineCount} lines]`;
  }

  // Inline sessions receive a compact banner from `src/index.ts`;
  // interactive TTY sessions paint their welcome state in SessionScreen.

  if (projectConfig?.systemPrompt) {
    console.log(`${c.dim}📋 Project config loaded (.freellmapi.yml)${c.reset}`);
  }

  const historyFile = path.join(getStateDir(), "readline-history.txt");
  const legacyHistoryFile = path.join(os.homedir(), ".fixo_history");
  let commandHistory: string[] = [];
  try {
    const source = fs.existsSync(historyFile) ? historyFile : legacyHistoryFile;
    if (fs.existsSync(source)) {
      commandHistory = fs
        .readFileSync(source, "utf-8")
        .split("\n")
        .filter(Boolean);
    }
  } catch (error: unknown) {
    if (
      process.env.DEBUG ||
      process.env.VERBOSE ||
      process.argv.includes("--verbose")
    ) {
      const msg = error instanceof Error ? error.message : String(error);
      console.warn(
        `[Debug Warning] Failed to read command history from ${historyFile}: ${msg}`,
      );
    }
  }

  // ──── Create readline interface ────
  const rl = readline.createInterface({
    input: process.stdin,
    output: process.stdout,
    terminal: true,
    history: commandHistory,
    historySize: 1000,
    completer: (line: string) => {
      const list = COMMANDS_WITH_DESC.map((c) => c.cmd);
      if (line.startsWith("/")) {
        const matches = list.filter((cmd) => cmd.startsWith(line));
        return [matches, line];
      }
      return [[], line];
    },
  });

  const sessionScreen = SessionScreen.openIfEnabled({
    mode: currentMode,
    model: currentModel,
    provider: config.provider_mode === "direct" ? config.lastSession?.provider ?? config.directProvider?.name : "FreeLLMAPI",
    session: currentSessionLabel ?? currentSessionId.slice(0, 8),
    contextUsed: conversation.getTotalTokens(),
    contextLimit: conversation.getContextLimit(),
    sessionTokens: stats.totalPromptTokens + stats.totalCompletionTokens,
    turns: stats.totalTasks,
    toolCalls: stats.totalToolCalls,
  });
  if (sessionScreen) {
    // Readline keeps its well-tested editing/history state, but the screen
    // paints the visible composer. Its ordinary cursor-control writes would
    // otherwise land inside the transcript and displace the bottom input.
    (rl as any)._writeToOutput = () => {};
    const pause = rl.pause.bind(rl);
    const resumeInput = rl.resume.bind(rl);
    rl.pause = (() => {
      // In-session dialogs own input through the screen dispatcher. Pausing
      // stdin here would starve them; only external terminal owners suspend.
      return sessionScreen.ownsActivity() ? rl : pause();
    }) as typeof rl.pause;
    rl.resume = (() => {
      const result = resumeInput();
      return result;
    }) as typeof rl.resume;
    if (conversation.getMessageCount() > 0) {
      sessionScreen.setConversationHistory(conversation.exportHistory());
    }
  }

  const syncSessionScreen = (): void => {
    sessionScreen?.setMeta({
      mode: currentMode,
      model: currentModel,
      provider: config.provider_mode === "direct" ? config.lastSession?.provider ?? config.directProvider?.name : "FreeLLMAPI",
      session: currentSessionLabel ?? currentSessionId.slice(0, 8),
      contextUsed: conversation.getTotalTokens(),
      contextLimit: conversation.getContextLimit(),
      sessionTokens: stats.totalPromptTokens + stats.totalCompletionTokens,
      turns: stats.totalTasks,
      toolCalls: stats.totalToolCalls,
    });
  };

  // ──── Lava status bar ────
  // The new lava-redesign status bar lives directly above the REPL
  // prompt. It re-renders on every mode change and every model
  // change, plus whenever the user starts a new turn (via
  // `promptForInput` below).
  //
  // Show the actual agent mode. Collapsing EXPLORE and SCOUT to BUILD
  // made the status bar misleading after Tab or /mode.
  const buildLavaStatusState = (): CLIState => {
    const modeForState: CLIState["mode"] =
      alwaysApprove
        ? "ALWAYS-APPROVE"
        : currentMode;
    let contextPercent = 0;
    try {
      const used = conversation.getTotalTokens();
      const limit = conversation.getContextLimit();
      if (limit > 0) {
        contextPercent = Math.min(100, Math.round((used / limit) * 100));
      }
    } catch {
      // Conversation not yet hydrated — show 0% rather than NaN.
    }
    let providersCount = 0;
    try {
      providersCount = ProvidersManager.list().length;
    } catch {
      // Vault not yet available — show 0.
    }
    const currentBranch = git.isGitRepo() ? git.getCurrentBranch() : "";
    return {
      mode: modeForState,
      routing: "auto",
      model: currentModel,
      // Show '(detached HEAD)' instead of bare 'detached' so the
      // status bar is unambiguous — the previous label read as "the
      // CLI is detached from the API server" to several users.
      branch: currentBranch || "(detached HEAD)",
      contextPercent,
      providersCount,
      transport: config.provider_mode === "direct" ? "direct" : "freellmapi",
    };
  };

  const drawLavaStatusBar = (): void => {
    if (sessionScreen) {
      syncSessionScreen();
      return;
    }
    // renderStatusBar writes a single `\r` line (no newline) so the
    // REPL prompt can sit on the same row as a redo. For the
    // normal "above the prompt" layout we want a full line of its
    // own, so we manually append a newline after the renderer
    // returns.
    renderStatusBar(buildLavaStatusState());
    process.stdout.write("\n");
    if (pendingPastes.length > 0) {
      const tokens = pendingPastes
        .map((p) => pasteToken(p.id, p.lines))
        .join("  ");
      process.stdout.write(`${c.dim}  ${tokens}${c.reset}\n`);
    }
  };

  // Surface the result of a live model fetch as a one-line status.
  // Invoked from /providers add and /providers test so the user
  // immediately sees whether the live API was reachable or whether
  // the picker will fall back to the cached / registry list.
  const refreshModelsForProvider = async (name: string): Promise<void> => {
    try {
      const result = await ProvidersManager.fetchRemoteModels(name);
      if (result.source === "live") {
        console.log(
          `${c.green}✓ Fetched ${result.models.length} models from live API.${c.reset}`,
        );
      } else if (result.source === "cache") {
        const ageHours = Math.max(
          0,
          Math.round(
            (Date.now() - Date.parse(result.fetchedAt)) / (60 * 60 * 1000),
          ),
        );
        console.log(
          `${c.yellow}⚠ Live fetch unavailable — using cached list (~${ageHours}h old).${c.reset}`,
        );
      } else if (result.source === "no-key") {
        console.log(
          `${c.yellow}No API key for ${name}. Run /providers add ${name}.${c.reset}`,
        );
      } else {
        console.log(
          `${c.yellow}${name} did not return models.${c.reset}`,
        );
      }
    } catch (err: any) {
      console.log(
        `${c.dim}  (model list refresh skipped: ${err?.message ?? err})${c.reset}`,
      );
    }
  };

  // ──── Mouse Reporting Helpers ────
  function enableMouseReporting() {
    if (process.stdout.isTTY && !mouseReportingEnabled) {
      process.stdout.write("\x1b[?1000h\x1b[?1006h");
      mouseReportingEnabled = true;
    }
  }

  function disableMouseReporting() {
    if (process.stdout.isTTY && mouseReportingEnabled) {
      process.stdout.write("\x1b[?1003l\x1b[?1000l\x1b[?1006l");
      mouseReportingEnabled = false;
    }
  }

  function disableMouseReportingSync() {
    try {
      if (process.stdout.isTTY && mouseReportingEnabled) {
        fs.writeSync(1, "\x1b[?1003l\x1b[?1000l\x1b[?1006l");
        mouseReportingEnabled = false;
      }
    } catch (e: any) {
      if (
        process.env.DEBUG ||
        process.env.VERBOSE ||
        process.argv.includes("--verbose")
      ) {
        console.warn(
          `[Debug Warning] Failed to disable mouse reporting: ${e.message || e}`,
        );
      }
    }
  }

  // Register synchronous exit cleanups
  const exitCleanup = () => {
    try {
      sessionScreen?.close();
    } catch {
      // The terminal is already going away.
    }
    try {
      if (process.stdout.isTTY) {
        fs.writeSync(1, "\x1b[?2004l");
      }
    } catch (e) {
      if (process.env.DEBUG || process.env.VERBOSE) {
        console.warn("[exit] writeSync failed:", e);
      }
    }
    try {
      const hist = (rl as any).history;
      if (Array.isArray(hist)) {
        fs.mkdirSync(path.dirname(historyFile), { recursive: true });
        fs.writeFileSync(historyFile, hist.join("\n"), "utf-8");
      }
    } catch (error: unknown) {
      if (
        process.env.DEBUG ||
        process.env.VERBOSE ||
        process.argv.includes("--verbose")
      ) {
        const msg = error instanceof Error ? error.message : String(error);
        console.warn(
          `[Debug Warning] Failed to write history file on exit: ${msg}`,
        );
      }
    }
    disableMouseReportingSync();
    bgReg.off("job-finished", onBgJobFinished);
    stopAllLoops();
    mcpManager.shutdown();
    mcpBridgeManager.shutdown();
    // Restore the original `process.stdin.emit` so a Ctrl-C or
    // uncaught-exit doesn't leave the monkey-patch installed.
    // Previously this was only done on `/exit`, so SIGINT and
    // SIGTERM corrupted subsequent stdin listeners.
    try {
      (process.stdin as { emit: unknown }).emit = originalEmit;
      process.stdin.off("keypress", keypressHandler);
    } catch {
      // ignore — process may already be tearing down
    }
  };
  process.on("exit", exitCleanup);

  // ──── Double-Ctrl+C (and task-abort) handler ────
  const SIGINT_RESET_MS = 2000;

  let lastSigintTime = 0;
  let sigintResetTimer: NodeJS.Timeout | null = null;
  // Dedup guard: prevents double-firing when both `rl` and `process` SIGINT listeners fire.
  let sigintHandling = false;
  const cancelRunningTurn = () => {
    screenQueue.length = 0;
    sessionScreen?.setQueuedCount(0);
    sessionScreen?.setActivity("Cancelling current turn…");
    currentRunningAgent?.abort();
  };

  const sigintHandler = () => {
    if (sigintHandling) return;
    sigintHandling = true;
    try {
      if (isTaskRunning && currentRunningAgent) {
        // A task is running — cancel it instead of exiting
        cancelRunningTurn();
        return;
      }

      const now = Date.now();
      if (now - lastSigintTime > SIGINT_RESET_MS) {
        // First press (or after reset window)

        lastSigintTime = now;
        // Write the hint and ask readline to redraw its actual composer.
        clearSuggestions(true);
        process.stdout.write(
          `\n${c.yellow}⚠ Press Ctrl+C again to exit${c.reset}\n`,
        );
        drawLavaStatusBar();
        if (isPrompting) rl.prompt(true);
        // Auto-reset after the window expires
        if (sigintResetTimer) clearTimeout(sigintResetTimer);
        sigintResetTimer = setTimeout(() => {
          sigintResetTimer = null;
        }, SIGINT_RESET_MS);
        return;
      }

      // Second press within the window — exit
      if (sigintResetTimer) clearTimeout(sigintResetTimer);
      sigintResetTimer = null;

      exitCleanup();
      console.log("\n\n👋 FixO CLI session ended safely. Core engine offline.");
      process.exit(0);
    } finally {
      sigintHandling = false;
    }
  };
  // Listen on both the readline interface (catches Ctrl+C during rl.question())
  // and the process (fallback for non-readline scenarios).
  rl.on("SIGINT", sigintHandler);
  process.on("SIGINT", sigintHandler);

  const sigtermHandler = () => {
    exitCleanup();
    process.exit(0);
  };
  process.on("SIGTERM", sigtermHandler);

  const uncaughtExceptionHandler = (err: Error) => {
    exitCleanup();
    console.error("\n🔥 Uncaught Exception:", err instanceof Error ? err.message : String(err));
    process.exit(1);
  };
  process.on("uncaughtException", uncaughtExceptionHandler);

  // ──── Suggestion Box Helpers ────
  function clearSuggestions(afterNewline = false) {
    if (sessionScreen) {
      sessionScreen.setSuggestions([]);
      activeSuggestionsCount = 0;
      lastSuggestionFrame = "";
      return;
    }
    if (activeSuggestionsCount > 0) {
      disableMouseReporting();
      if (afterNewline) {
        readline.cursorTo(process.stdout, 0);
        process.stdout.write("\x1b[J");
      } else {
        const currentCursor = rl.cursor;
        readline.moveCursor(process.stdout, 0, 1);
        readline.cursorTo(process.stdout, 0);
        process.stdout.write("\x1b[J");
        readline.moveCursor(process.stdout, 0, -1);
        readline.cursorTo(process.stdout, 4 + currentCursor);
      }
      activeSuggestionsCount = 0;
    }
    lastSuggestionFrame = "";
  }

  async function promptSuspension<T>(fn: () => Promise<T>): Promise<T> {
    clearSuggestions(true);
    if (sessionScreen?.ownsActivity()) return fn();
    rl.pause();
    // readline remains subscribed to `keypress` even while paused. If left
    // attached, it echoes each character of a Clack password prompt and can
    // handle Ctrl+C behind Clack's back. Give the modal exclusive key input.
    const readlineKeyListeners = process.stdin.rawListeners("keypress");
    for (const listener of readlineKeyListeners) {
      process.stdin.off("keypress", listener as (...args: any[]) => void);
    }
    passthroughStdin = true;
    // Clack owns its input while this prompt is open. Leaving bracketed paste
    // enabled sends its escape delimiters to Clack, which does not share our
    // composer parser and can make pasted API keys appear to be rejected.
    if (process.stdout.isTTY) process.stdout.write("\x1b[?2004l");
    try {
      return await fn();
    } finally {
      passthroughStdin = false;
      if (process.stdin.isTTY) {
        process.stdin.setRawMode(true);
        process.stdout.write("\x1b[?2004h");
      }
      for (const listener of readlineKeyListeners) {
        process.stdin.on("keypress", listener as (...args: any[]) => void);
      }
      process.stdin.resume();
      rl.resume();
    }
  }

  function drawSuggestions(matches: AutocompleteOption[]) {
    const frameKey = `${rl.line}\0${rl.cursor}\0${highlightedIndex}\0${matches.map((item) => item.value).join("\0")}`;
    if (activeSuggestionsCount > 0 && frameKey === lastSuggestionFrame) return;
    clearSuggestions();
    if (matches.length === 0) return;
    if (sessionScreen) {
      const start = Math.max(0, highlightedIndex - 5);
      const visible = matches.slice(start, start + 6);
      sessionScreen.setSuggestions(
        visible.map((item) => `${item.display}  ${item.desc}`),
        highlightedIndex - start,
      );
      activeSuggestionsCount = visible.length;
      lastSuggestionFrame = frameKey;
      return;
    }

    // Mouse capture prevents the terminal's native wheel scrollback. Keep
    // suggestions keyboard-first by default; explicit opt-in is available
    // for terminals where clicking the popup matters more than scrollback.
    if (process.env.FIXO_MOUSE_SUGGESTIONS === "1") enableMouseReporting();

    const currentCursor = rl.cursor;
    let output = "\n";
    const cols = process.stdout.columns || 80;
    const innerWidth = Math.max(6, Math.min(56, cols - 2));
    const displayLimit = Math.min(25, innerWidth - 5);
    const descLimit = Math.max(0, innerWidth - displayLimit - 5);
    const fit = (value: string, width: number) =>
      width === 0 ? "" : (value.length > width
        ? `${value.slice(0, Math.max(0, width - 1))}…`
        : value).padEnd(width);
    const borderTop = `${c.snow}┌${"─".repeat(innerWidth)}┐${c.reset}\n`;
    const borderBottom = `${c.snow}└${"─".repeat(innerWidth)}┘${c.reset}`;
    output += borderTop;

    let startIndex = 0;
    if (highlightedIndex >= 8) {
      startIndex = highlightedIndex - 7;
    }
    const visibleMatches = matches.slice(startIndex, startIndex + 8);

    visibleMatches.forEach((item, index) => {
      const actualIndex = startIndex + index;
      const isHighlighted = actualIndex === highlightedIndex;
      const prefix = isHighlighted ? "❯ " : "  ";

      const displayStr = item.display;
      const descStr = item.desc || "";

      const dispText = fit(displayStr, displayLimit);
      const descText = fit(descStr, descLimit);

      if (isHighlighted) {
        output += `${c.snow}│${c.reset} ${C.VOID3}${C.LAVA}${prefix}${dispText} ${C.SNOW2}${descText}${C.RESET} ${c.snow}│${c.reset}\n`;
      } else {
        output += `${c.snow}│${c.reset} ${prefix}${dispText} ${c.dim}${descText}${c.reset} ${c.snow}│${c.reset}\n`;
      }
    });

    if (matches.length > 8) {
      const remaining = matches.length - 8;
      const moreStr = fit(`… and ${remaining} more matches`, innerWidth - 2);
      output += `${c.snow}│${c.reset} ${c.dim}${moreStr}${c.reset} ${c.snow}│${c.reset}\n`;
    }
    output += borderBottom;

    activeSuggestionsCount =
      visibleMatches.length + (matches.length > 8 ? 1 : 0) + 2;
    lastSuggestionFrame = frameKey;
    process.stdout.write(output);

    readline.moveCursor(process.stdout, 0, -activeSuggestionsCount);
    readline.cursorTo(process.stdout, 4 + currentCursor);

    // Request cursor position asynchronously
    if (mouseReportingEnabled) process.stdout.write("\x1b[6n");
  }

  function getActiveToken(lineStr: string, cursorOffset: number) {
    const beforeCursor = lineStr.slice(0, cursorOffset);
    const tokenStart = Math.max(
      beforeCursor.lastIndexOf(" "),
      beforeCursor.lastIndexOf("\t"),
      beforeCursor.lastIndexOf("\n"),
    ) + 1;
    const trigger = beforeCursor[tokenStart];
    if (trigger !== "/" && trigger !== "@") {
      return { trigger: null, query: "", index: -1 };
    }
    return { trigger, query: beforeCursor.slice(tokenStart + 1), index: tokenStart };
  }

  function getSuggestions(
    lineStr: string,
    cursorOffset: number,
  ): {
    options: AutocompleteOption[];
    trigger: "/" | "@" | null;
    query: string;
    triggerIndex: number;
  } {
    const active = getActiveToken(lineStr, cursorOffset);
    if (!active.trigger) {
      return { options: [], trigger: null, query: "", triggerIndex: -1 };
    }

    const q = active.query.toLowerCase();

    if (active.trigger === "/") {
      const ranked = rankSlashCommands(
        `/${active.query}`,
        COMMANDS_WITH_DESC.map((item) => item.cmd),
      );
      const matches = ranked
        .map((command) => COMMANDS_WITH_DESC.find((item) => item.cmd === command))
        .filter((item): item is (typeof COMMANDS_WITH_DESC)[number] => item !== undefined);
      const options = matches.map((m) => ({
        display: m.cmd,
        value: m.cmd + " ",
        desc: m.desc,
      }));
      return {
        options,
        trigger: "/",
        query: active.query,
        triggerIndex: active.index,
      };
    } else {
      const options: AutocompleteOption[] = [];

      const subagents = [
        { name: "code", desc: "Code Agent: read and modify workspace files" },
        { name: "test", desc: "Test Agent: write, run, or fix tests" },
        {
          name: "doc",
          desc: "Documentation Agent: edit markdown and docstrings",
        },
        {
          name: "reviewer",
          desc: "Reviewer Agent: audit diffs and code modifications",
        },
      ];
      for (const sa of subagents) {
        const key = "@" + sa.name;
        if (!active.query || sa.name.toLowerCase().startsWith(q)) {
          options.push({
            display: key,
            value: key + " ",
            desc: sa.desc,
          });
        }
      }

      try {
        const list = skillsManager.getSkills();
        for (const s of list) {
          const key = "@" + s.name;
          if (!active.query || s.name.toLowerCase().startsWith(q)) {
            options.push({
              display: key,
              value: key + " ",
              desc: s.description || "Skill profile",
            });
          }
        }
      } catch (error: unknown) {
        if (
          process.env.DEBUG ||
          process.env.VERBOSE ||
          process.argv.includes("--verbose")
        ) {
          const msg = error instanceof Error ? error.message : String(error);
          console.warn(`[Debug Warning] Failed to load skills list: ${msg}`);
        }
      }

      const matchingFiles = workspaceFiles.filter(
        (f) =>
          f.toLowerCase().includes(q) ||
          path.basename(f).toLowerCase().startsWith(q),
      );
      matchingFiles.sort((a, b) => {
        const baseA = path.basename(a).toLowerCase();
        const baseB = path.basename(b).toLowerCase();
        const aStarts = baseA.startsWith(q);
        const bStarts = baseB.startsWith(q);
        if (aStarts && !bStarts) return -1;
        if (!aStarts && bStarts) return 1;
        return a.localeCompare(b);
      });

      for (const file of matchingFiles.slice(0, 12)) {
        const key = "@" + file;
        options.push({
          display: "@" + path.basename(file),
          value: key + " ",
          desc: file,
        });
      }

      return {
        options,
        trigger: "@",
        query: active.query,
        triggerIndex: active.index,
      };
    }
  }

  // ──── Keypress registration ────
  readline.emitKeypressEvents(process.stdin);
  if (process.stdin.isTTY) {
    process.stdin.setRawMode(true);
    process.stdout.write("\x1b[?2004h");
  }

  const keypressHandler = (_char: any, key: any) => {
    if (sessionScreen && sessionScreen.ownsActivity()) {
      process.nextTick(() => sessionScreen.setComposer(rl.line, rl.cursor));
    }
    // Intercept Ctrl+B to detach running foreground command to background pool
    if (key && key.name === "b" && key.ctrl) {
      const detached = detachCurrentForegroundCommand();
      if (detached.ok) {
        process.stdout.write(
          `\n  ${c.cyan}⚡ Detached process to background:${c.reset} [${detached.jobId}] ${(detached.command || "").slice(0, 50)}\n`,
        );
        if (isPrompting) {
          rl.prompt(true);
        }
        return;
      }
    }

    if (!isPrompting) return;
    // Intercept Escape to cancel a running task even when readline is in a question state
    if (key && key.name === "escape") {
      if (isTaskRunning && currentRunningAgent) {
        cancelRunningTurn();
        return;
      }
      return;
    }
    if (
      key &&
      (key.name === "up" ||
        key.name === "down" ||
        key.name === "tab" ||
        key.name === "enter" ||
        key.name === "return")
    ) {
      return;
    }
    process.nextTick(() => {
      if (!isPrompting) return;
      const line = rl.line;
      const cursor = rl.cursor;
      const suggs = getSuggestions(line, cursor);
      if (suggs.trigger) {
        const oldMatchesCount = currentMatches.length;
        currentMatches = suggs.options;
        if (currentMatches.length !== oldMatchesCount) {
          highlightedIndex = 0;
        }
        drawSuggestions(currentMatches);
      } else {
        clearSuggestions();
        currentMatches = [];
      }
    });
  };

  process.stdin.on("keypress", keypressHandler);

  let mouseBuffer = "";
  let passthroughStdin = false;

  function replacePromptLine(value: string, cursor = value.length): void {
    // rl.write(Ctrl-U) is cursor-relative and can leave the old slash prefix
    // in readline's hidden buffer even when the screen looks correct.
    replaceComposerLine(rl as any, value, cursor);
    sessionScreen?.setComposer(value, cursor);
  }

  function applyHighlightedSuggestion(): void {
    const selected = currentMatches[highlightedIndex];
    const active = getActiveToken(rl.line, rl.cursor);
    const next = completeActiveToken(rl.line, rl.cursor, active.index, selected?.value ?? "");
    if (!next) return;
    clearSuggestions();
    replacePromptLine(next.line, next.cursor);
    currentMatches = [];
  }

  function getPasteTokenAtCursorForBackspace(line: string, cursor: number) {
    const regex = /\[Paste #(\d+) \+\d+ lines\]/g;
    let match;
    while ((match = regex.exec(line)) !== null) {
      const start = match.index;
      const end = regex.lastIndex;
      if (cursor > start && cursor <= end) {
        return { id: parseInt(match[1], 10), start, end };
      }
    }
    return null;
  }

  function getPasteTokenAtCursorForDelete(line: string, cursor: number) {
    const regex = /\[Paste #(\d+) \+\d+ lines\]/g;
    let match;
    while ((match = regex.exec(line)) !== null) {
      const start = match.index;
      const end = regex.lastIndex;
      if (cursor >= start && cursor < end) {
        return { id: parseInt(match[1], 10), start, end };
      }
    }
    return null;
  }

  // Monkey-patch process.stdin.emit to intercept keypress and mouse events
  const originalEmit = process.stdin.emit as any;
  (process.stdin as any).emit = function (event: string, ...args: any[]) {
    if (event === "data") {
      if (sessionScreen?.inputDialog(args[0]?.toString() ?? "")) return true;
      if (passthroughStdin || (sessionScreen && !sessionScreen.ownsActivity())) {
        return originalEmit.apply(this, [event, ...args]);
      }
      const rawData = args[0];
      if (rawData) {
        let str = mouseBuffer + rawData.toString();
        mouseBuffer = "";

        if (!isPasting && isPrompting) {
          if (str === "\r" || str === "\n" || str === "\r\n") {
            const active = getActiveToken(rl.line, rl.cursor);
            const suggestions = getSuggestions(rl.line, rl.cursor).options;
            if (suggestions.length > 0 &&
                (active.trigger === "@" ||
                 (isSlashPrefix(rl.line) && suggestions[0].value.trim() !== rl.line))) {
              currentMatches = suggestions;
              highlightedIndex = Math.min(highlightedIndex, suggestions.length - 1);
              applyHighlightedSuggestion();
              return true;
            }
          }
          if (str === "\t" && currentMatches.length > 0) {
            applyHighlightedSuggestion();
            return true;
          }
          if (currentMatches.length > 0 && (str === "\x1b[A" || str === "\x1b[B")) {
            highlightedIndex = nextHighlight(
              highlightedIndex,
              currentMatches.length,
              str === "\x1b[A" ? -1 : 1,
            );
            drawSuggestions(currentMatches);
            return true;
          }
          if (currentMatches.length > 0 && str === "\x1b") {
            clearSuggestions();
            currentMatches = [];
            return true;
          }
        }

        // ── Bracketed Paste Interception ──────────────────────────────
        // This fires when the terminal supports bracketed paste mode
        // (\x1b[?2004h is enabled in promptForInput on every render).
        if (str.includes("\x1b[200~")) {
          const parts = str.split("\x1b[200~");
          // Any characters before the paste-start marker are real keystrokes
          if (parts[0]) {
            originalEmit.apply(this, ["data", Buffer.from(parts[0])]);
          }
          isPasting = true;
          pasteBuffer = "";
          str = parts.slice(1).join("\x1b[200~");
        }

        if (isPasting) {
          // The terminator may arrive in a later stdin chunk. Search the
          // accumulated bytes, not only the most recent data event.
          const accumulated = pasteBuffer + str;
          if (accumulated.includes("\x1b[201~")) {
            const parts = accumulated.split("\x1b[201~");
            pasteBuffer = parts[0];
            isPasting = false;

            const rawLines = pasteBuffer.split(/\r\n|\r|\n/);
            // Trim a single trailing empty line that terminals often append
            if (rawLines.length > 0 && rawLines[rawLines.length - 1] === "") {
              rawLines.pop();
            }

            const pasted = classifyBracketedPaste(pasteBuffer);
            if (pasted.kind === "block") {
              const id = pasteIdCounter++;
              pendingPastes.push({
                id,
                content: pasted.text,
                lines: pasted.lines,
              });
              injectTokenIntoPrompt(pasteToken(id, pasted.lines));
            } else if (pasted.text) {
              rl.write(pasted.text);
              sessionScreen?.setComposer(rl.line, rl.cursor);
            }

            pasteBuffer = "";
            str = parts.slice(1).join("\x1b[201~");
            if (str.length === 0) return true;
          } else {
            // Still accumulating paste data
            pasteBuffer = accumulated;
            return true;
          }
        }

        // ── Heuristic Paste Fallback ──────────────────────────────────
        // For terminals that strip bracketed paste codes, multi-line
        // pastes arrive as a single large data chunk containing \n chars.
        // Humans cannot produce this pattern; only paste events do.
        //
        // Guards:
        //   1. Not already in isPasting mode (handled above).
        //   2. The chunk is NOT a bare Enter keypress.
        //   3. At least 3 non-empty lines AND total length > 80 chars.
        //      (Prevents firing on "2\n" or any short accidental newline.)
        if (!isPasting && str.includes("\n")) {
          const isJustEnter = str === "\r" || str === "\n" || str === "\r\n";
          if (!isJustEnter && str.length > 80) {
            const rawLines = str.split(/\r\n|\r|\n/);
            // Remove a single trailing empty line
            if (rawLines.length > 0 && rawLines[rawLines.length - 1] === "") {
              rawLines.pop();
            }
            const nonEmptyLines = rawLines.filter((l) => l.trim().length > 0);
            if (nonEmptyLines.length >= 3) {
              const id = pasteIdCounter++;
              pendingPastes.push({
                id,
                content: str.replace(/\r\n/g, "\n"),
                lines: rawLines.length,
              });
              injectTokenIntoPrompt(pasteToken(id, rawLines.length));
              // Swallow the chunk so readline never sees the \n characters
              return true;
            }
          }
        }

        // Intercept cursor position response
        if (str.startsWith("\x1b[") && str.endsWith("R")) {
          const match = str.match(/\x1b\[(\d+);(\d+)R/);
          if (match) {
            lastPromptRow = parseInt(match[1], 10);
            return true;
          }
        }

        // Remove fully-formed SGR mouse events
        str = str.replace(/\x1b\[<[0-9;]+[Mm]/g, "");

        // Buffer any trailing partial SGR mouse event
        const partialIdx = str.lastIndexOf("\x1b[<");
        if (partialIdx !== -1) {
          const remaining = str.slice(partialIdx);
          if (!/[Mm]/.test(remaining)) {
            mouseBuffer = remaining;
            str = str.slice(0, partialIdx);
          }
        }

        // Process mouse events for suggestions list if present in raw data
        const mouseMatches = rawData
          .toString()
          .match(/\x1b\[<(\d+);(\d+);(\d+)([Mm])/g);
        if (mouseMatches) {
          for (const rawMatch of mouseMatches) {
            const m = rawMatch.match(/\x1b\[<(\d+);(\d+);(\d+)([Mm])/);
            if (m) {
              const [_, buttonStr, colStr, rowStr, action] = m;
              const button = parseInt(buttonStr, 10);
              const clickColumn = parseInt(colStr, 10);
              const clickRow = parseInt(rowStr, 10);
              const isPressed = action === "M";

              if (button === 64 || button === 65) {
                const overSuggestions =
                  activeSuggestionsCount > 0 && lastPromptRow > 0;
                if (overSuggestions) {
                  highlightedIndex = nextHighlight(
                    highlightedIndex,
                    currentMatches.length,
                    button === 64 ? -1 : 1,
                  );
                  drawSuggestions(currentMatches);
                } else {
                  sessionScreen?.handleMouse(button, clickColumn, clickRow, action as "M" | "m");
                }
              } else if (sessionScreen?.handleMouse(button, clickColumn, clickRow, action as "M" | "m")) {
                return true;
              } else if (activeSuggestionsCount > 0 && lastPromptRow > 0) {
                  const boxStartRow = lastPromptRow + 1;
                  let startIndex = 0;
                  if (highlightedIndex >= 8) {
                    startIndex = highlightedIndex - 7;
                  }
                  const clickedItemIndex = clickRow - boxStartRow - 1;
                  const actualHoveredIndex = startIndex + clickedItemIndex;

                  if (
                    actualHoveredIndex >= 0 &&
                    actualHoveredIndex < currentMatches.length &&
                    clickedItemIndex < Math.min(currentMatches.length, 8)
                  ) {
                    // Mouse hover/motion
                    if (button === 35 || button === 32) {
                      if (highlightedIndex !== actualHoveredIndex) {
                        highlightedIndex = actualHoveredIndex;
                        drawSuggestions(currentMatches);
                      }
                    }
                    // Left click press
                    else if (button === 0 && isPressed) {
                      highlightedIndex = actualHoveredIndex;
                      const selected = currentMatches[highlightedIndex];
                      if (selected) {
                        const line = rl.line;
                        const cursor = rl.cursor;
                        const active = getActiveToken(line, cursor);
                        if (active.index !== -1) {
                          const beforeTrigger = line.slice(0, active.index);
                          const afterCursor = line.slice(cursor);
                          const newLine =
                            beforeTrigger + selected.value + afterCursor;

                          replacePromptLine(
                            newLine,
                            beforeTrigger.length + selected.value.length,
                          );
                        }
                        clearSuggestions();
                      }
                      return true;
                    }
                  }
              }
            }
          }
        }

        // If the remaining string is empty, forward an empty buffer rather than swallowing
        args[0] = str.length > 0 ? Buffer.from(str) : Buffer.alloc(0);
      }
    }

    if (event === "keypress") {
      if (sessionScreen?.hasDialog()) return true;
      if (sessionScreen && !sessionScreen.ownsActivity()) {
        return originalEmit.apply(this, [event, ...args]);
      }
      const [_char, key] = args;

      if (sessionScreen && isPrompting && key?.name === "pageup") {
        sessionScreen.scrollPage(1);
        return true;
      }
      if (sessionScreen && isPrompting && key?.name === "pagedown") {
        sessionScreen.scrollPage(-1);
        return true;
      }

      if (key && key.name === "b" && key.ctrl) {
        const detached = detachCurrentForegroundCommand();
        if (detached.ok) {
          process.stdout.write(
            `\n  ${c.cyan}⚡ Detached process to background:${c.reset} [${detached.jobId}] ${(detached.command || "").slice(0, 50)}\n`,
          );
          if (isPrompting) {
            rl.prompt(true);
          }
          return true; // swallow keypress
        }
      }

      if (isPrompting && key) {
        if (key.name === "backspace") {
          const line = rl.line;
          const cursor = rl.cursor;
          const tokenMatch = getPasteTokenAtCursorForBackspace(line, cursor);
          if (tokenMatch) {
            const { id, start, end } = tokenMatch;
            pendingPastes = pendingPastes.filter((p) => p.id !== id);
            const newLine = line.slice(0, start) + line.slice(end);
            const newCursor = start;
            (rl as any).line = newLine;
            (rl as any).cursor = newCursor;

            (rl as any)._refreshLine();
            return true;
          }
        } else if (key.name === "delete") {
          const line = rl.line;
          const cursor = rl.cursor;
          const tokenMatch = getPasteTokenAtCursorForDelete(line, cursor);
          if (tokenMatch) {
            const { id, start, end } = tokenMatch;
            pendingPastes = pendingPastes.filter((p) => p.id !== id);
            const newLine = line.slice(0, start) + line.slice(end);
            const newCursor = start;
            (rl as any).line = newLine;
            (rl as any).cursor = newCursor;

            (rl as any)._refreshLine();
            return true;
          }
        }
      }

      // Intercept Escape or Ctrl+C to cancel a running task (when not prompting)
      if (
        key &&
        key.name === "escape" &&
        isTaskRunning &&
        currentRunningAgent
      ) {
        cancelRunningTurn();
        return true;
      }
      if (
        key &&
        key.name === "c" &&
        key.ctrl &&
        isTaskRunning &&
        currentRunningAgent
      ) {
        cancelRunningTurn();
        return true;
      }

      // Shift+Tab (\x1b[Z) → cycle NORMAL (BUILD) → PLAN → ALWAYS-APPROVE (--yes)
      const isShiftTab =
        (key && key.name === "tab" && key.shift) ||
        (key && key.sequence === "\x1b[Z") ||
        args[0] === "\x1b[Z";

      if (isPrompting && isShiftTab) {
        let modeLabel = "";
        if (alwaysApprove) {
          // ALWAYS-APPROVE -> NORMAL (BUILD)
          alwaysApprove = false;
          currentMode = "BUILD";
          modeLabel = "NORMAL (BUILD)";
        } else if (currentMode === "PLAN") {
          // PLAN -> ALWAYS-APPROVE
          alwaysApprove = true;
          currentMode = "BUILD";
          modeLabel = "ALWAYS-APPROVE (--yes)";
        } else {
          // BUILD (or other) -> PLAN
          alwaysApprove = false;
          currentMode = "PLAN";
          modeLabel = "PLAN";
        }

        syncSessionScreen();

        process.stdout.write("\r\x1b[K");
        process.stdout.write(
          `  ${c.cyan}⚡ Mode switched: ${c.bold}${modeLabel}${c.reset}\n`,
        );
        drawLavaStatusBar();
        rl.prompt(true);
        return true; // swallow keypress
      }

      // Tab on empty line → cycle mode (BEFORE suggestion handling, so it always works)
      if (isPrompting && key && key.name === "tab" && rl.line.trim() === "") {
        const modes: Array<"PLAN" | "BUILD" | "EXPLORE" | "SCOUT"> = [
          "BUILD",
          "EXPLORE",
          "SCOUT",
          "PLAN",
        ];
        const nextIndex = (modes.indexOf(currentMode) + 1) % modes.length;
        currentMode = modes[nextIndex];

        // Clear readline state
        (rl as any).line = "";
        (rl as any).cursor = 0;

        // Clear current prompt line:
        process.stdout.write("\r\x1b[K");

        // Re-draw the lava status bar with the new mode. The
        // legacy dirLabel/branchLabel/modelLabel/modeLabel row
        // is gone — the new bar carries all of that information.
        drawLavaStatusBar();
        syncSessionScreen();
        rl.prompt(true);
        return true; // swallow keypress
      }
    }
    return originalEmit.apply(this, [event, ...args]);
  };

  /**
   * Injects `token` into the readline line buffer and redraws the prompt line.
   * Any text already in rl.line is preserved and appended after the token
   * with a space separator.
   *
   * This produces the Claude Code / Antigravity pattern:
   *   > [Paste #1 +45 lines] <any pre-paste text the user was typing>
   */
  function injectTokenIntoPrompt(token: string): void {
    // 1. Capture whatever the user had typed before pasting
    const preTyped = (rl.line ?? "").trimEnd();

    // Replace the display and readline's buffer together.
    const newLine = preTyped.length > 0 ? `${token} ${preTyped}` : token;
    replacePromptLine(newLine);
  }

  // ──── REPL loop ────
  const promptForInput = (): void => {
    if (sessionScreen) return;
    // Restore raw mode and resume streams to recover from any clack/spinner interactions
    if (process.stdin.isTTY) {
      process.stdin.setRawMode(true);
      // Explicitly re-enable Bracketed Paste Mode just in case a spinner disabled it
      process.stdout.write("\x1b[?2004h");
    }
    process.stdin.resume();
    rl.resume();

    // The new lava status bar is the ONLY status surface — it
    // replaces the legacy dirLabel/branchLabel/modelLabel/modeLabel
    // row entirely. Mode + model + branch + context usage are all
    // visible in the bar; the prompt itself is the lava `›` glyph.
    drawLavaStatusBar();

    isPrompting = true;
    const promptPrefix = `\n${C.SNOW4}╭─${C.RESET} 👤 ${C.LAVA}${C.BOLD}User${C.RESET}\n${C.SNOW4}╰─❯${C.RESET} `;
    rl.question(promptPrefix, async (input) => {
      isPrompting = false;
      disableMouseReporting();
      clearSuggestions(true);
      const trimmed = input.trim();

      if (!trimmed) {
        promptForInput();
        return;
      }

      try {
        await handleInput(trimmed);
      } catch (error) {
        const msg = error instanceof Error ? error.message : String(error);
        const isAbort =
          msg.includes("aborted") ||
          msg.includes("cancelled") ||
          msg.includes("cancel");
        if (!isAbort) {
          console.log(`\n${c.red}✗ Error: ${msg}${c.reset}`);
        }

        // Actionable error suggestions
        if (msg.includes("ECONNREFUSED")) {
          console.log(
            `${c.dim}  → Proxy server is down. Restart with: npm run dev${c.reset}`,
          );
        } else if (msg.includes("413")) {
          console.log(
            `${c.dim}  → Reduce context: /unselect to clear pinned files${c.reset}`,
          );
        } else if (msg.includes("429")) {
          console.log(
            `${c.dim}  → Rate limited. Wait a moment or add more API keys.${c.reset}`,
          );
        } else if (
          msg.includes("404") ||
          msg.toLowerCase().includes("model not found")
        ) {
          const fallback = await promptSuspension(() =>
            p.confirm({
              message: `Model '${currentModel}' not found or unavailable. Switch to default 'auto' model and retry?`,
              initialValue: true,
            }),
          );
          if (fallback && !p.isCancel(fallback)) {
            console.log(
              `\n${c.dim}Switching to 'auto' and retrying...${c.reset}`,
            );
            currentModel = "auto";
            try {
              await handleInput(trimmed);
            } catch (retryError) {
              console.log(
                `\n${c.red}✗ Retry failed: ${retryError instanceof Error ? retryError.message : String(retryError)}${c.reset}`,
              );
            }
          }
        }
      }

      promptForInput();
    });
  };

  // ──── Input handler ────
  async function handleInput(rawInput: string, approvedPlanExecution = false): Promise<void> {
    // ── Payload assembly ─────────────────────────────────────────────
    // Strip paste tokens from the user's typed text so the LLM only
    // sees the clean question, not "[Paste #1 +45 lines]" literally.
    const tokenPattern = /\[Paste #\d+ \+\d+ lines\]\s*/g;
    const cleaned = rawInput.replace(tokenPattern, "").trim();
    const request = approvedPlanExecution ? { task: cleaned, planning: false } : resolvePlanRequest(cleaned);
    const cleanRawInput = request.task;
    const planning = request.planning;
    if (planning) {
      currentMode = "PLAN";
      syncSessionScreen();
    }

    // Build final LLM payload: question first, context blocks after.
    let input = cleanRawInput;
    if (pendingPastes.length > 0) {
      const contextBlocks = pendingPastes
        .map(
          (p) =>
            `<pasted_context id="${p.id}">\n${p.content}\n</pasted_context>`,
        )
        .join("\n\n");
      input =
        cleanRawInput.length > 0
          ? `${cleanRawInput}\n\n${contextBlocks}`
          : contextBlocks;
    }

    // ─── Slash commands ───
    if (input.startsWith("/")) {
      const parts = input.split(/\s+/).filter(Boolean);
      const cmd = parts[0];
      const args = parts.slice(1);

      switch (cmd) {
        case "/exit":
        case "/quit":
          // /exit unregisters the process hook below, so it must perform the
          // same restoration now (alternate buffer, paste mode, history, jobs).
          exitCleanup();
          disableMouseReporting();
          console.log(`\n${c.dim}👋 Goodbye!${c.reset}`);
          process.stdin.off("keypress", keypressHandler);
          (process.stdin as any).emit = originalEmit;
          process.off("exit", exitCleanup);
          process.off("SIGINT", sigintHandler);
          process.off("SIGTERM", sigtermHandler);
          process.off("uncaughtException", uncaughtExceptionHandler);
          rl.close();
          process.exit(0);

        case "/help":
          printHelp();
          return;

        case "/view": {
          const id = parseInt(args[0] ?? "", 10);
          if (isNaN(id)) {
            console.log(`\n${c.yellow}⚠ Usage: /view <paste-id>${c.reset}`);
            return;
          }
          const paste = pendingPastes.find((p) => p.id === id);
          if (!paste) {
            console.log(
              `\n${c.yellow}⚠ Paste #${id} not found. Active pastes: ${
                pendingPastes.length > 0
                  ? pendingPastes.map((p) => `#${p.id}`).join(", ")
                  : "none"
              }${c.reset}`,
            );
            return;
          }
          const border = `${c.dim}${"─".repeat(60)}${c.reset}`;
          console.log(`\n${border}`);
          console.log(
            `${c.cyan}Paste #${paste.id} — ${paste.lines} lines${c.reset}`,
          );
          console.log(border);
          console.log(paste.content);
          console.log(border);
          return;
        }

        case "/edit": {
          const id = parseInt(args[0] ?? "", 10);
          if (isNaN(id)) {
            console.log(`\n${c.yellow}⚠ Usage: /edit <paste-id>${c.reset}`);
            return;
          }
          const paste = pendingPastes.find((p) => p.id === id);
          if (!paste) {
            console.log(`\n${c.yellow}⚠ Paste #${id} not found.${c.reset}`);
            return;
          }
          const tmpFile = path.join(
            os.tmpdir(),
            `fixo-paste-${id}-${Date.now()}.txt`,
          );
          try {
            fs.writeFileSync(tmpFile, paste.content, "utf-8");

            // Release the terminal before handing it to the external editor
            sessionScreen?.suspend();
            if (process.stdin.isTTY) process.stdin.setRawMode(false);
            process.stdout.write("\x1b[?2004l"); // disable bracketed paste while editor is open

            const editor =
              process.env.VISUAL ??
              process.env.EDITOR ??
              (os.platform() === "win32" ? "notepad" : "nano");
            const { spawnSync } = await import("child_process");
            spawnSync(editor, [tmpFile], { stdio: "inherit" });

            const edited = fs.readFileSync(tmpFile, "utf-8");
            fs.unlinkSync(tmpFile);

            if (edited.trim().length === 0) {
              console.log(
                `\n${c.yellow}⚠ Editor returned empty content — paste #${id} unchanged.${c.reset}`,
              );
            } else {
              paste.content = edited;
              paste.lines = edited
                .split(/\r?\n/)
                .filter((l) => l.length > 0).length;
              console.log(
                `\n${c.green}✓ Updated Paste #${id} (${paste.lines} lines)${c.reset}`,
              );
            }
          } catch (err: any) {
            console.log(`\n${c.red}✗ /edit failed: ${err.message}${c.reset}`);
            try {
              fs.unlinkSync(tmpFile);
            } catch {
              /* already gone */
            }
          } finally {
            // Reclaim raw mode and bracketed paste before returning to REPL
            sessionScreen?.resume();
            if (process.stdin.isTTY) process.stdin.setRawMode(true);
            process.stdout.write("\x1b[?2004h");
          }
          return;
        }

        case "/pastes": {
          if (pendingPastes.length === 0) {
            console.log(`\n${c.dim}No active paste attachments.${c.reset}`);
          } else {
            console.log(`\n${c.cyan}Active paste attachments:${c.reset}`);
            for (const p of pendingPastes) {
              console.log(
                `  ${c.bold}#${p.id}${c.reset}  ${p.lines} lines  /view ${p.id} · /edit ${p.id}`,
              );
            }
          }
          return;
        }

        default: {
          const handler = commandRegistry[cmd];
          if (handler) {
            const previousSessionId = currentSessionId;
            const ctx: CommandContext = {
              state: {
                currentModel,
                currentMode,
                currentSessionId,
                currentSessionLabel,
                sessionModifiedFiles,
                pendingAttachments,
                selectedFiles,
                stats,
                isTaskRunning,
                currentRunningAgent,
              },
              args,
              config,
              projectConfig,
              cwd,
              verbose,
              conversation,
              agent,
              git,
              guard,
              rl,
              handleInput,
              clearSuggestions,
              refreshModelsForProvider,
              promptSuspension: (fn) => promptSuspension(fn),
              setRunningTask: (task) => {
                currentRunningAgent = task;
                isTaskRunning = task !== null;
                ctx.state.currentRunningAgent = task;
                ctx.state.isTaskRunning = task !== null;
              },
              printStats,
              listRuns,
              showRun,
              buildIndex,
              workspaceFiles,
              findInIndex,
              explainIndexedTarget,
            };
            await handler(ctx);
            if (["/model", "/providers", "/provider", "/model-routing"].includes(cmd)) {
              agent.refreshConfiguration();
            }

            // Sync state back
            currentModel = ctx.state.currentModel;
            currentMode = ctx.state.currentMode as any;
            const followUp = ctx.state.pendingFollowUp;
            const followUpIsExecution = ctx.state.pendingFollowUpIsExecution ?? false;
            ctx.state.pendingFollowUp = undefined;
            currentSessionId = ctx.state.currentSessionId;
            currentSessionLabel = ctx.state.currentSessionLabel;
            sessionModifiedFiles = ctx.state.sessionModifiedFiles;
            pendingAttachments = ctx.state.pendingAttachments;
            selectedFiles = ctx.state.selectedFiles;
            stats = ctx.state.stats;
            isTaskRunning = ctx.state.isTaskRunning;
            currentRunningAgent = ctx.state.currentRunningAgent;
            if (currentSessionId !== previousSessionId) {
              sessionScreen?.setConversationHistory(conversation.exportHistory());
            }
            syncSessionScreen();

            if (ctx.workspaceFiles) {
              workspaceFiles = ctx.workspaceFiles;
            }
            if (followUp && followUp.trim().length > 0) {
              pendingPastes = [];
              await handleInput(followUp, followUpIsExecution);
            }
            return;
          }

          console.log(
            `\n${c.yellow}Unknown command: ${cmd}. Type /help for available commands.${c.reset}`,
          );
          return;
        }
      }
    }

    // ─── Shell commands (! prefix) ───
    if (input.startsWith("!")) {
      const cmd = input.slice(1).trim();
      if (!cmd) return;
      const check = checkPermission(
        "run_command",
        { command: cmd },
        process.cwd(),
        config.preferences.policy ?? "shell-confirm",
      );
      if (check.decision === "deny") {
        console.log(`\n${c.red}✗ ${check.reason}${c.reset}`);
        return;
      }
      if (check.decision === "ask") {
        const confirmed = await promptSuspension(() =>
          p.confirm({
            message: `Allow execution of local shell command: ${c.cyan}${cmd}${c.reset}? (${check.reason})`,
            initialValue: false,
          }),
        );
        if (p.isCancel(confirmed) || !confirmed) {
          console.log(`\n${c.cyan}  ⚠ Execution cancelled.${c.reset}`);
          return;
        }
      }
      console.log(`${c.dim}⚙️ Running: ${cmd}${c.reset}`);
      try {
        const { spawnSync } = await import("child_process");
        const result = spawnSync(cmd, {
          shell: true,
          cwd,
          encoding: "utf-8",
          timeout: 30_000,
          maxBuffer: 1024 * 1024,
          env: redactedEnv(),
        });
        const output = redactSecrets(
          [result.stdout ?? "", result.stderr ?? ""].filter(Boolean).join("\n"),
        );
        if (output.trim()) console.log(output);
      } catch (error: unknown) {
        const err = error as { stdout?: string; stderr?: string };
        if (err.stdout) console.log(err.stdout);
        if (err.stderr) console.error(`${c.red}${err.stderr}${c.reset}`);
      }
      return;
    }

    // ─── Conversation echo (paste expansion) ──────────────────────────
    // When the submitted input contains paste attachments, overwrite the
    // readline-echoed `> [Paste #N +M lines]` line with a proper
    // conversation block so the user can see what they sent.
    // Mirrors the Claude Code / Antigravity transcript pattern.
    if (pendingPastes.length > 0 && !sessionScreen) {
      // Step 1: reconstruct the original input as it would have looked without folding
      let unfoldedInput = rawInput;
      for (const paste of pendingPastes) {
        const token = `[Paste #${paste.id} +${paste.lines} lines]`;
        unfoldedInput = unfoldedInput.replace(token, paste.content);
      }

      // Step 2: move up ONE line and erase it — this erases the readline-
      // echoed token line ("> [Paste #2 +4 lines]") that is already on screen.
      process.stdout.write("\x1b[1A\x1b[2K");

      // Step 3: print the prompt and the unfolded input
      const lines = unfoldedInput.split(/\r\n|\r|\n/);
      if (lines.length > 0) {
        console.log(`> ${lines[0]}`);
        for (let i = 1; i < lines.length; i++) {
          console.log(lines[i]);
        }
      }

      // Blank line before the agent spinner starts
      console.log("");
    }
    // ─────────────────────────────────────────────────────────────────

    // ─── Agent task ───
    // Format any paths in the input for display
    const displayInput = formatInputPaths(input, cwd);
    if (displayInput !== input && !sessionScreen) {
      // Re-display with highlighted paths
      process.stdout.write(`\x1b[1A\x1b[2K`); // Move up and clear line
      console.log(`> ${displayInput}`);
    }

    // Extract any file paths from input for automatic pinning
    const pathsInInput = extractFilePaths(input, cwd);

    const dirtyBefore = git.isGitRepo() ? git.getDirtyFiles() : [];

    const context: AgentContext = {
      task: input,
      model: currentModel,
      cwd,
      verbose,
      selectedFiles: [...selectedFiles, ...pathsInInput],
      systemPromptOverride: [projectConfig?.systemPrompt, planning ? PLAN_RESEARCH_INSTRUCTIONS : ""].filter(Boolean).join("\n\n"),
      checkCommand: projectConfig?.checkCommand,
      policy: projectConfig?.policy ?? config.preferences.policy,
      mode: currentMode,
      planning,
      approvedPlanExecution,
      yes: alwaysApprove,
      pendingAttachments:
        pendingAttachments.length > 0 ? [...pendingAttachments] : undefined,
    };
    // Drain the queue — attachments are one-shot. The agent has its
    // own copy via context above.
    pendingAttachments = [];

    // Phase 2.1 — routing decision + execution lives in
    // task-router.ts so it can be unit-tested independently of the
    // REPL and reused by future non-TUI entry points (--headless,
    // web backend, IDE extension). Console output is byte-identical
    // to the pre-extraction inline path. The rollback inside the
    // complex path uses git.discardChangesIn() (Phase 0.0 — scoped).
    sessionScreen?.beginTask();
    if (sessionScreen) {
      isTaskRunning = true;
      currentRunningAgent = agent;
    }
    const routed = await (async () => {
      const { routeAndExecute } = await import("../agent/task-router.js");
      return routeAndExecute(input, context, {
        agent,
        conversation,
        rl,
        projectConfig,
        verbose,
        onRunningTask: (task) => {
          isTaskRunning = task !== null;
          currentRunningAgent = task;
        },
        onSimplePathStart: (a) => {
          isTaskRunning = true;
          currentRunningAgent = a;
        },
        onSimplePathEnd: () => {
          isTaskRunning = false;
          currentRunningAgent = null;
        },
      });
    })().finally(() => {
      if (sessionScreen) {
        isTaskRunning = false;
        currentRunningAgent = null;
      }
    });
    if (routed.route === "plan-mode-deferred") {
      pendingPastes = [];
      return;
    }
    const result = routed.result;
    if (sessionScreen && routed.route === "complex" && result.response) renderMarkdown(result.response);

    pendingPastes = [];

    // Print result summary
    console.log("");
    const modelPart = result.model ? `${result.model} · ` : "";
    const tokenInfo = `${c.dim}${modelPart}${result.tokensUsed.total_tokens} tokens · ${result.toolCallCount} tool calls · ${(result.durationMs / 1000).toFixed(1)}s${c.reset}`;
    console.log(tokenInfo);

    // Auto-commit if enabled
    if (
      !planning && currentMode === "BUILD" && result.success &&
      config.preferences.autoCommit &&
      projectConfig?.autoCommit !== false &&
      result.modifiedFiles.length > 0
    ) {
      const gitModified = result.modifiedFiles.map((f) => guard.relative(f));
      const preExistingEdits = gitModified.filter((f) =>
        dirtyBefore.includes(f),
      );
      let allowed = true;
      if (preExistingEdits.length > 0) {
        const confirmed = await promptSuspension(() =>
          p.confirm({
            message: `The agent modified files with pre-existing uncommitted edits: ${preExistingEdits.join(", ")}. Allow auto-commit?`,
            initialValue: false,
          }),
        );
        if (p.isCancel(confirmed) || !confirmed) {
          allowed = false;
          console.log(
            `\n${c.yellow}  ⚠ Auto-commit skipped due to pre-existing edits.${c.reset}`,
          );
        }
      }
      if (allowed) {
        git.autoCommit(input, result.modifiedFiles);
      }
    }

    // Update stats
    stats.totalPromptTokens += result.tokensUsed.prompt_tokens;
    stats.totalCompletionTokens += result.tokensUsed.completion_tokens;
    stats.totalToolCalls += result.toolCallCount;
    stats.totalTasks++;
    stats.totalDurationMs += result.durationMs;

    // Token budget warning → replaced with auto-compact
    const currentContextTokens = conversation.getTotalTokens();
    const contextLimit = conversation.getContextLimit();
    const contextPct = Math.round((currentContextTokens / contextLimit) * 100);

    // Auto-compact after each turn if context is getting large
    if (conversation.shouldCompact()) {
      console.log(
        `\n${c.yellow}🔄 Context at ${contextPct}% (${(currentContextTokens / 1000).toFixed(0)}k / ${(contextLimit / 1000).toFixed(0)}k) — auto-compacting...${c.reset}`,
      );
      try {
        const compacted = await conversation.compact(
          agent.getClient(),
          currentModel,
        );
        if (compacted) {
          const info = conversation.getLastCompactionInfo();
          const newTokens = conversation.getTotalTokens();
          console.log(
            `${c.green}✓ Compacted: ${info?.messagesBefore ?? "?"} messages → summary + ${conversation.getMessageCount()} recent. ${(currentContextTokens / 1000).toFixed(0)}k → ${(newTokens / 1000).toFixed(0)}k tokens.${c.reset}`,
          );
        }
      } catch (err) {
        // Don't let compaction errors crash the REPL
        console.log(
          `${c.dim}[Context] Auto-compact failed, continuing with current context.${c.reset}`,
        );
      }
    } else if (contextPct > 50) {
      console.log(
        `\n${c.dim}📊 Context: ${(currentContextTokens / 1000).toFixed(0)}k / ${(contextLimit / 1000).toFixed(0)}k tokens (${contextPct}%)${c.reset}`,
      );
    }

    // Save stateful session persistence
    try {
      // Merge modified files from this run
      for (const file of result.modifiedFiles) {
        if (!sessionModifiedFiles.includes(file)) {
          sessionModifiedFiles.push(file);
        }
      }
      if (!currentSessionLabel) {
        currentSessionLabel = suggestSessionLabel(conversation.exportHistory());
      }
      SessionManager.saveSession(
        conversation,
        currentModel,
        sessionModifiedFiles,
        {
          prompt_tokens: stats.totalPromptTokens,
          completion_tokens: stats.totalCompletionTokens,
          total_tokens: stats.totalPromptTokens + stats.totalCompletionTokens,
        },
        currentSessionId,
        currentSessionLabel,
        cwd,
      );
      const { saveSnapshot } = await import("../runtime/session-snapshots.js");
      saveSnapshot({
        cwd,
        conversation: conversation.exportHistory().map((m, idx) => ({
          role: m.role as any,
          content: m.content || "",
          name: m.name,
          index: idx,
        })),
        tokens: stats.totalPromptTokens + stats.totalCompletionTokens,
        model: currentModel,
        mode: currentMode,
        selectedFiles: [...selectedFiles],
        summary: conversation.getSummary(),
        label: currentSessionLabel,
        id: currentSessionId,
        fixedInstructions: projectConfig?.systemPrompt,
      });
      syncSessionScreen();
    } catch (err) {
      // Ignore session save errors
    }
    if (planning) {
      const previous = /\b(?:revise|update)\b/i.test(cleanRawInput) ? loadPlan(cwd) : null;
      const plan = planFromResult(input, result, previous);
      if (plan) {
        savePlanDocument(cwd, plan);
        replacePlanTodos(cwd, plan.phases ?? [], false);
        sessionScreen?.endTask();
        const followUp = await reviewGeneratedPlan(cwd, plan, (fn) => promptSuspension(fn));
        if (followUp) await handleInput(followUp);
      } else {
        console.log("\nNo new executable plan saved. The answer and investigation remain in this conversation.");
      }
    }
  }

  // Start the loop
  if (sessionScreen) {
    isPrompting = true;
    sessionScreen.setComposer("");
    rl.on("line", (line) => {
      const text = line.trim();
      sessionScreen.setComposer("");
      clearSuggestions(true);
      currentMatches = [];
      if (!text) return;
      screenQueue.push({ text, pastes: [...pendingPastes] });
      sessionScreen.setQueuedCount(screenProcessing ? screenQueue.length : 0);
      pendingPastes = [];
      if (screenProcessing) {
        sessionScreen.setActivity(`${screenQueue.length} follow-up${screenQueue.length === 1 ? "" : "s"} queued`);
        return;
      }
      void drainQueue();
    });
    async function drainQueue(): Promise<void> {
      if (screenProcessing) return;
      screenProcessing = true;
      while (screenQueue.length > 0) {
        const next = screenQueue.shift()!;
        sessionScreen!.setQueuedCount(screenQueue.length);
        sessionScreen!.appendUserMessage(next.text);
        pendingPastes = next.pastes;
        try {
          await handleInput(next.text);
        } catch (error) {
          const message = error instanceof Error ? error.message : String(error);
          console.log(`${C.RED}✗ ${message}${C.RESET}`);
        } finally {
          sessionScreen!.endTask();
          syncSessionScreen();
        }
      }
      screenProcessing = false;
    }
  } else {
    promptForInput();
  }
}

/* ──────────────────────── Helpers ──────────────────────── */

function extractFilePaths(input: string, cwd: string): string[] {
  const paths: string[] = [];
  const guard = new WorkspaceGuard(cwd);
  // Only match paths that look like real file references:
  // - Quoted paths with extensions
  // - Unquoted paths with a directory separator AND a code/doc extension
  const extensions = new Set([
    ".ts",
    ".tsx",
    ".js",
    ".jsx",
    ".mjs",
    ".cjs",
    ".py",
    ".go",
    ".rs",
    ".java",
    ".rb",
    ".php",
    ".css",
    ".scss",
    ".json",
    ".md",
    ".yml",
    ".yaml",
    ".toml",
    ".env",
    ".sh",
    ".bash",
    ".txt",
    ".html",
    ".vue",
    ".svelte",
  ]);
  const extensionPattern = Array.from(extensions)
    .join("|")
    .replace(/\./g, "\\.");
  const patterns = [
    new RegExp(`'([^']+${extensionPattern})'`, "g"),
    new RegExp(`"([^"]+${extensionPattern})"`, "g"),
    new RegExp(`\\b([\\w.-]+\\/${extensionPattern})\\b`, "g"),
  ];

  for (const pattern of patterns) {
    let match: RegExpExecArray | null;
    while ((match = pattern.exec(input)) !== null) {
      let filePath: string;
      try {
        filePath = guard.ensureFile(match[1]);
      } catch {
        continue;
      }
      if (fs.existsSync(filePath) && !paths.includes(filePath)) {
        paths.push(filePath);
      }
    }
  }

  return paths;
}

function printStats(stats: SessionStats): void {
  const totalTokens = stats.totalPromptTokens + stats.totalCompletionTokens;
  const avgDuration =
    stats.totalTasks > 0
      ? (stats.totalDurationMs / stats.totalTasks / 1000).toFixed(1)
      : "0";

  // Rough cost estimation: $3/M input + $15/M output tokens (average across providers)
  const estimatedCost =
    (stats.totalPromptTokens / 1_000_000) * 3 +
    (stats.totalCompletionTokens / 1_000_000) * 15;

  console.log("");
  console.log(`${c.cyan}${c.bold}📊 Session Statistics${c.reset}`);
  console.log(`${c.dim}${"─".repeat(40)}${c.reset}`);
  console.log(`  Tasks completed:     ${c.bold}${stats.totalTasks}${c.reset}`);
  console.log(
    `  Tool calls:          ${c.bold}${stats.totalToolCalls}${c.reset}`,
  );
  console.log(
    `  Input tokens:        ${c.bold}${stats.totalPromptTokens.toLocaleString()}${c.reset}`,
  );
  console.log(
    `  Output tokens:       ${c.bold}${stats.totalCompletionTokens.toLocaleString()}${c.reset}`,
  );
  console.log(
    `  Total tokens:        ${c.bold}${totalTokens.toLocaleString()}${c.reset}`,
  );
  console.log(`  Avg task duration:   ${c.bold}${avgDuration}s${c.reset}`);
  console.log(
    `  Cost savings:        ${c.green}${c.bold}~$${estimatedCost.toFixed(2)} saved${c.reset} ${c.dim}(free models!)${c.reset}`,
  );
  console.log("");
}
