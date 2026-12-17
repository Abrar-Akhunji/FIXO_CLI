/**
 * task-router.ts — Phase 2.1 extraction.
 *
 * Before: the simple-vs-complex routing decision, the
 * `Orchestrator.plan()` invocation, the `.fixo/last-dag.json`
 * persistence, the `AgentPool.execute()` call, and the failure
 * rollback path all lived inline inside `src/ui/prompt.ts`'s REPL
 * handler. That made the routing path:
 *   - impossible to unit-test independently of the TUI,
 *   - impossible to reuse from a future `--headless` flag or web
 *     backend without copy-pasting 100+ lines,
 *   - fragile to safely touch for unrelated UI changes.
 *
 * After: the routing decision lives here. `prompt.ts` calls a single
 * `routeAndExecute()` and only handles rendering the result. The
 * router is UI-agnostic — every console line it prints is a
 * pass-through "what the user already saw" so the REPL experience is
 * byte-identical, but the *control flow* is no longer tangled with
 * the TUI.
 *
 * Phase 2.3 swaps `classifyComplexityHeuristic` for the LLM-backed
 * `classifyComplexityModel` inside this same function — a one-line
 * change that's a no-op for prompt.ts.
 *
 * Phase 0.0 incident: the rollback path here uses
 * `git.discardChangesIn(modifiedFiles)` instead of the (removed)
 * `discardUncommittedChanges()` — scoped rollback only, never a
 * full workspace wipe.
 */
import fs from "node:fs";
import path from "node:path";
import type { Interface as ReadlineInterface } from "node:readline";

import {
  classifyComplexityHeuristic,
  classifyComplexityModel,
} from "../planner.js";
import {
  getAgentPoolConfig,
  getWorkspaceStateDir,
  loadConfig,
} from "../config.js";
import type { SingleAgent } from "./single-agent.js";
import type { ConversationManager } from "./conversation.js";
import type { AgentContext, AgentResult, ProjectConfig } from "../types.js";
import { colors as c } from "../ui/colors.js";
import { MODEL_DAG_VERIFIED } from "./providers-manager.js";
import { confirm, isCancel } from "../ui/prompts.js";
import { reportActivity } from "../ui/activity.js";
import { classifyExecutionRole } from "./tool-executor.js";
import { PLAN_RESEARCH_INSTRUCTIONS, resolvePlanRequest } from "./plan-workflow.js";


export interface RouteDeps {
  onRunningTask?: (task: { abort(): void } | null) => void;
  /**
   * Pre-constructed single-agent instance. The router uses it only
   * on the simple path; the complex path constructs its own
   * Orchestrator + AgentPool internally.
   */
  agent: SingleAgent;
  conversation: ConversationManager;
  rl?: ReadlineInterface | null;
  projectConfig?: ProjectConfig;
  verbose: boolean;
  /**
   * Called immediately before {@link SingleAgent.runStreaming} starts
   * on the simple path. The REPL uses this to set `isTaskRunning` /
   * `currentRunningAgent` for the `/cancel` slash-command and the
   * status bar — UI state that doesn't belong in core routing.
   * Never called on the complex path.
   */
  onSimplePathStart?: (agent: SingleAgent) => void;
  /**
   * Called after the simple path returns (success or error). Pairs
   * with {@link onSimplePathStart}. The router additionally invokes
   * `agent.reset()` itself — that's domain behaviour, not UI state.
   */
  onSimplePathEnd?: (agent: SingleAgent) => void;
}

/**
 * Outcome of a routing decision plus the {@link AgentResult} the
 * caller would have observed inline.
 */
export interface RouteResult {
  result: AgentResult;
  /** Which path actually ran. Lets the caller decide whether to skip
   *  post-run UI affordances (e.g. the planner aborts execution in
   *  PLAN mode and returns early). */
  route: "simple" | "complex" | "plan-mode-deferred";
}

/**
 * Decide simple-vs-complex and execute the task. UI-agnostic.
 */

function writeLastRunSummary(cwd: string, success: boolean, reason: string) {
  const metadataDir = getWorkspaceStateDir(cwd);
  fs.mkdirSync(metadataDir, { recursive: true, mode: 0o700 });
  const summaryFile = path.join(metadataDir, "last-run-summary.json");
  fs.writeFileSync(
    summaryFile,
    JSON.stringify(
      {
        success,
        reason,
        timestamp: Date.now(),
      },
      null,
      2,
    ),
  );
}

export async function routeAndExecute(
  input: string,
  context: AgentContext,
  deps: RouteDeps,
): Promise<RouteResult> {
  // Non-REPL callers get the same intent boundary. An explicit false from
  // the UI is preserved so attached/quoted text cannot reclassify the request.
  if (context.planning === undefined && !context.approvedPlanExecution) {
    const request = resolvePlanRequest(input);
    if (request.planning) {
      context.task = request.task;
      context.planning = true;
      context.mode = "PLAN";
      context.systemPromptOverride = [context.systemPromptOverride, PLAN_RESEARCH_INSTRUCTIONS].filter(Boolean).join("\n\n");
    }
  }
  // Research and conversation must retain history and use the read-only tool loop.
  // Complexity is not authority to turn a question or plan into parallel writes.
  if (context.approvedPlanExecution || context.mode === "PLAN" || context.mode === "EXPLORE" || context.mode === "SCOUT" || classifyExecutionRole(input) === "READ_ONLY") {
    return runSimplePath(context, "Read-only conversation", Date.now(), deps);
  }
  // Phase 2.3 — LLM-backed classifier. Short-circuits to heuristic
  // for trivial / unambiguously-complex inputs, so we don't pay a
  // network call on every keystroke. Network failure → heuristic
  // fallback so routing still works offline.
  let classification;
  try {
    classification = await classifyComplexityModel(
      input,
      context.model,
      deps.agent.getClient(),
    );
  } catch {
    // safe: classifier failure must never abort a real run.
    classification = classifyComplexityHeuristic(input);
  }
  const startTime = Date.now();

  const cleanInput = input.trim().toLowerCase();
  const isContinue =
    cleanInput === "continue" ||
    cleanInput === "go on" ||
    cleanInput === "keep going";
  const msgs = deps.conversation.getMessages();
  const lastMsg = msgs[msgs.length - 1];
  const isFollowingLimit =
    lastMsg?.role === "assistant" &&
    typeof lastMsg.content === "string" &&
    lastMsg.content.includes("(limit reached)");

  if (isContinue && isFollowingLimit) {
    context.systemPromptOverride =
      (context.systemPromptOverride
        ? context.systemPromptOverride + "\n\n"
        : "") +
      "DIRECTIVE: You are resuming exactly from your last known state and Todo item. Do not re-read or scan the workspace.";
    (context as any).isResume = true;
    return await runSimplePath(
      context,
      "Resume from tool-limit pause",
      startTime,
      deps,
    );
  } else if (isContinue) {
    context.systemPromptOverride =
      (context.systemPromptOverride
        ? context.systemPromptOverride + "\n\n"
        : "") +
      "DIRECTIVE: The user has asked you to continue. Review the conversation history and proceed with the next logical step. If there is no clear next step, ask the user what they want to do.";
    (context as any).isResume = true;
    return await runSimplePath(
      context,
      "Generic continuation",
      startTime,
      deps,
    );
  }

  if (classification.complexity === "complex") {
    const config = loadConfig();
    const isVerified =
      context.model &&
      Array.from(MODEL_DAG_VERIFIED).some((m) => context.model!.includes(m));
    const routingConfig = config.preferences?.agent?.routing;

    if (
      routingConfig?.honorVerificationFlag &&
      !routingConfig?.allowUnverifiedDag &&
      !isVerified
    ) {
      console.log(
        `\n${c.yellow}⚠ Model '${context.model}' has not been validated for multi-step execution.${c.reset}`,
      );

      let useComplex = false;
      if (context.yes) {
        useComplex = true;
      } else if (deps.rl && process.env.NODE_ENV !== "test") {
        deps.rl.pause();
        try {
          const choice = await confirm({
            message: `Do you want to run the complex DAG on this unverified model? (This setting will not be saved)`,
            initialValue: false,
          });
          if (!isCancel(choice) && choice === true) {
            useComplex = true;
          }
        } finally {
          deps.rl.resume();
        }
      }

      if (!useComplex) {
        console.log(`${c.dim}Using safe sequential execution for this request.${c.reset}`);
        return await runSimplePath(
          context,
          "Unverified model fallback",
          startTime,
          deps,
        );
      }
    }
    return await runComplexPath(
      input,
      context,
      classification.reason,
      startTime,
      deps,
    );
  }
  return await runSimplePath(context, classification.reason, startTime, deps);
}

/* ──────────────────────── Simple path ──────────────────────── */

async function runSimplePath(
  context: AgentContext,
  reason: string,
  startTime: number,
  deps: RouteDeps,
): Promise<RouteResult> {
  if (!deps.verbose) reportActivity("Preparing a reply…");
  else console.log(
    `\n${c.cyan}[Routing Engine] Simple task detected (${reason}). Routing to SingleAgent...${c.reset}`,
  );
  deps.onSimplePathStart?.(deps.agent);
  try {
    const result = await deps.agent.runStreaming(
      context,
      deps.conversation,
      deps.rl ?? undefined,
    );
    return { result, route: "simple" };
  } finally {
    deps.onSimplePathEnd?.(deps.agent);
    deps.agent.reset();
    void startTime;
  }
}

/* ──────────────────────── Complex path ──────────────────────── */

async function runComplexPath(
  input: string,
  context: AgentContext,
  reason: string,
  startTime: number,
  deps: RouteDeps,
): Promise<RouteResult> {
  const { cwd, mode: currentMode } = context;

  if (!deps.verbose) reportActivity("Planning the task…");
  else console.log(
    `\n${c.cyan}[Routing Engine] Complex task detected (${reason}). Routing to Orchestrator...${c.reset}`,
  );

  try {
    const { Orchestrator } = await import("./orchestrator.js");
    const { AgentPool, computePartialCommitPlan } =
      await import("./agent-pool.js");

    if (deps.verbose) {
      console.log(`\n${c.cyan}[Orchestrator] Generating plan for complex task...${c.reset}`);
    }
    const orchestrator = new Orchestrator(deps.verbose);
    deps.onRunningTask?.(orchestrator);
    const dag = await orchestrator.plan(context);

    if (deps.verbose) {
      console.log(`\n${c.cyan}Execution plan:${c.reset}`);
      for (const [index, sub] of dag.subtasks.entries()) {
        console.log(`  ${index + 1}. ${sub.title}`);
      }
    }

    const metadataDir = getWorkspaceStateDir(cwd);
    fs.mkdirSync(metadataDir, { recursive: true, mode: 0o700 });
    fs.writeFileSync(
      path.join(metadataDir, "last-dag.json"),
      JSON.stringify({ task: input, dag }, null, 2),
      "utf-8",
    );

    if (currentMode === "PLAN") {
      console.log(
        `${c.green}✓ Plan generated and saved successfully.${c.reset}`,
      );
      console.log(
        `${c.dim}  To execute this plan, switch to BUILD mode (type /mode build or hit [TAB]) and run: /run-plan${c.reset}\n`,
      );
      const durationMs = Date.now() - startTime;
      return {
        result: {
          success: true,
          response:
            "Plan generated and saved. Switch to BUILD mode and run /run-plan to execute.",
          modifiedFiles: [],
          tokensUsed: {
            prompt_tokens: orchestrator.tokensUsed.prompt_tokens,
            completion_tokens: orchestrator.tokensUsed.completion_tokens,
            total_tokens: orchestrator.tokensUsed.total_tokens,
          },
          toolCallCount: 0,
          durationMs,
          model: context.model,
        },
        route: "plan-mode-deferred",
      };
    }

    const maxAttempts = deps.projectConfig?.maxAttempts ?? 3;
    // subtaskBudget is hardcoded to 100 in the AgentPool constructor by default, but we should pass it explicitly as second arg if we want.
    // Let's pass the default values for the first two arguments and maxAttempts for the third.
    const poolBudget =
      typeof context.maxTurns === "number" && context.maxTurns > 0
        ? Math.floor(context.maxTurns)
        : 100;
    const pool = new AgentPool(3, poolBudget, maxAttempts);

    if (deps.verbose) {
      console.log(`\n${c.cyan}Executing ${dag.subtasks.length} planned phases…${c.reset}`);
    }
    deps.onRunningTask?.(pool);
    const success = await pool.execute(context, dag);
    const durationMs = Date.now() - startTime;

    const totalPromptTokens =
      orchestrator.tokensUsed.prompt_tokens + pool.tokensUsed.prompt_tokens;
    const totalCompletionTokens =
      orchestrator.tokensUsed.completion_tokens +
      pool.tokensUsed.completion_tokens;

    const modifiedFiles = [...new Set(dag.subtasks.flatMap((task) => task.touchedFiles ?? []))]
      .map((file) => path.resolve(cwd, file));

    // Phase 5.2 — per-subtask attribution via the pure `computePartialCommitPlan`
    // helper. The pool attaches `touchedFiles` to each subtask; the
    // helper partitions them by subtask outcome. See agent-pool.ts.
    const poolConfig = getAgentPoolConfig();
    const plan = computePartialCommitPlan(dag.subtasks, {
      preservePartialOnFailure: poolConfig.preservePartialOnFailure,
    });
    const completedSubtasks = dag.subtasks.filter(
      (s) => s.status === "completed",
    );
    const failedSubtasks = dag.subtasks.filter((s) => s.status === "failed");
    const successFiles = new Set<string>(plan.successFiles);
    const partialCommitPath = plan.partialCommitPath;

    if (!success) {
      console.log(`\n${c.yellow}The task stopped before completion. Workspace changes have been preserved for review; no automatic rollback was performed.${c.reset}`);
    }
    const effectiveModifiedFiles = modifiedFiles;

    let outcomeSummary = "";
    if (success) {
      outcomeSummary =
        `Task completed successfully. Completed phases:\n` +
        dag.subtasks.map((s) => `- ${s.title}`).join("\n");
    } else {
      const parts = [
        partialCommitPath
          ? `Complex task partially completed: ${completedSubtasks.length}/${dag.subtasks.length} subtasks succeeded. Files kept: ${successFiles.size}.`
          : `Complex task failed or partially completed. The orchestrator planned subtasks but execution did not fully succeed.`,
        ``,
        `### Completed Subtasks Output Summary:`,
      ];

      if (completedSubtasks.length > 0) {
        for (const s of completedSubtasks) {
          parts.push(
            `- **${s.title}**:`,
            `  result: ${s.result || "No output recorded."}`,
          );
        }
      } else {
        parts.push(`None.`);
      }

      parts.push(``, `### Failed Subtasks:`);
      if (failedSubtasks.length > 0) {
        for (const s of failedSubtasks) {
          parts.push(
            `- **${s.title}**:`,
            `  error: ${s.result || "No error message recorded."}`,
          );
        }
      } else {
        parts.push(`None.`);
      }

      outcomeSummary = parts.join("\n");
    }
    deps.conversation.addTurn(input, outcomeSummary);
    deps.conversation.addTokenSurcharge(
      totalPromptTokens + totalCompletionTokens,
    );
    const finalResponse = success
      ? "Successfully completed all planned phases."
      : partialCommitPath
        ? `Partial completion: ${completedSubtasks.length}/${dag.subtasks.length} subtasks succeeded, ${failedSubtasks.length} failed. Successful peers' files were preserved.`
        : "Failed to complete all complex subtasks.";
    writeLastRunSummary(cwd, success, finalResponse);
    return {
      result: {
        success,
        response: finalResponse,
        modifiedFiles: effectiveModifiedFiles,
        tokensUsed: {
          prompt_tokens: totalPromptTokens,
          completion_tokens: totalCompletionTokens,
          total_tokens: totalPromptTokens + totalCompletionTokens,
        },
        toolCallCount: pool.toolCallCount,
        durationMs,
        model: context.model,
      },
      route: "complex",
    };
  } catch (err: unknown) {
    const message = err instanceof Error ? err.message : String(err);
    console.error(`\n${c.red}✗ Task failed: ${message}${c.reset}`);
    console.log("Workspace changes were preserved. Review the diff before retrying.");

    const outcomeSummary = `Complex task failed due to an error: ${message}`;
    writeLastRunSummary(cwd, false, `Task failed: ${message}`);
    deps.conversation.addTurn(input, outcomeSummary);

    const durationMs = Date.now() - startTime;
    return {
      result: {
        success: false,
        response: `Task failed: ${message}. Workspace changes were preserved for review.`,
        modifiedFiles: [],
        tokensUsed: { prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 },
        toolCallCount: 0,
        durationMs,
        model: context.model,
      },
      route: "complex",
    };
  } finally {
    deps.onRunningTask?.(null);
  }
}
