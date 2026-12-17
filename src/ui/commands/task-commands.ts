import * as fs from "fs";
import * as path from "path";
import type { AgentContext } from "../../types.js";
import { reviewWorkspace } from "../../review.js";
import { runProjectTests } from "../../test-runner.js";
import {
  deletePlan,
  loadPlan,
  renderPlan,
  savePlanDocument,
  type SavedPlan,
} from "../../planner.js";
import { approvedPlanTask } from "../../agent/plan-workflow.js";
import {
  clearPlanTodos,
  replacePlanTodos,
} from "../../context/todo.js";
import { renderMarkdown } from "../markdown-stream.js";

import { colors } from "../colors.js";
import * as p from "../prompts.js";

import { type CommandHandler } from "./types.js";

export const reviewCommand: CommandHandler = async (ctx) => {
  console.log(`\n${reviewWorkspace(ctx.cwd)}`);
  return;
};

export const testCommand: CommandHandler = async (ctx) => {
  console.log(`\n${runProjectTests(ctx.cwd)}`);
  return;
};

export const fixTestsCommand: CommandHandler = async (ctx) => {
  let testResult = runProjectTests(ctx.cwd);
  if (testResult.includes("Status: 0")) {
    console.log(`\n${colors.green}✓ All tests are passing!${colors.reset}`);
    return;
  }

  let attempt = 1;
  const maxAttempts = 3;
  const modifiedFiles: string[] = [];

  while (attempt <= maxAttempts) {
    console.log(
      `\n${colors.cyan}🔨 [Auto-Fix] Test failure detected (Attempt ${attempt}/${maxAttempts}). Invoking SingleAgent to repair...${colors.reset}`,
    );
    console.log(`${colors.dim}${testResult}${colors.reset}\n`);

    const repairTask = `The project tests are failing. Here is the test runner output:\n\n${testResult}\n\nPlease identify the files causing the failure, modify them to fix the issues, verify using the test commands, and ensure they pass.`;
    const context: AgentContext = {
      task: repairTask,
      model: ctx.state.currentModel,
      cwd: ctx.cwd,
      verbose: ctx.verbose,
      selectedFiles: [...ctx.state.selectedFiles],
      systemPromptOverride: ctx.projectConfig?.systemPrompt,
      checkCommand: ctx.projectConfig?.checkCommand,
      policy: ctx.projectConfig?.policy ?? ctx.config.preferences.policy,
      mode: "BUILD",
      yes: true,
    };

    try {
      ctx.state.isTaskRunning = true;
      ctx.state.currentRunningAgent = ctx.agent;
      ctx.setRunningTask?.(ctx.agent);
      const result = await ctx.agent.runStreaming(
        context,
        ctx.conversation,
        ctx.rl,
      );
      for (const file of result.modifiedFiles) {
        if (!modifiedFiles.includes(file)) {
          modifiedFiles.push(file);
        }
      }
    } catch (err: any) {
      console.log(
        `\n${colors.red}✗ Repair ctx.agent failed on attempt ${attempt}: ${err.message || err}${colors.reset}`,
      );
    } finally {
      ctx.state.isTaskRunning = false;
      ctx.state.currentRunningAgent = null;
      ctx.setRunningTask?.(null);
      ctx.agent.reset();
    }

    testResult = runProjectTests(ctx.cwd);
    if (testResult.includes("Status: 0")) {
      console.log(
        `\n${colors.green}✓ All tests passed after repair attempt ${attempt}!${colors.reset}`,
      );
      break;
    } else {
      attempt++;
    }
  }

  if (!testResult.includes("Status: 0")) {
    console.log(
      `\n${colors.red}✗ Auto-fix failed after ${maxAttempts} attempts. Remaining failures:${colors.reset}`,
    );
    console.log(`${colors.dim}${testResult}${colors.reset}`);
  } else {
    // Auto-commit if enabled and changes were made
    if (
      ctx.config.preferences.autoCommit &&
      ctx.projectConfig?.autoCommit !== false &&
      modifiedFiles.length > 0
    ) {
      console.log(
        `\n${colors.green}✓ Auto-committing repaired test files...${colors.reset}`,
      );
      ctx.git.autoCommit("fix-tests: repair test failures", modifiedFiles);
    }
  }
  return;
};

export const fixCiCommand: CommandHandler = async () => {
  console.log(
    `\n${colors.yellow}/fix-ci local mode: paste CI logs into a task or save them to a workspace file, then ask FixO to inspect that file.${colors.reset}`,
  );
  return;
};

export const planCommand: CommandHandler = async (ctx) => {
  const task = ctx.args.join(" ").trim();
  if (!task) {
    console.log(`\n${colors.yellow}Usage: /plan <task>${colors.reset}`);
    return;
  }
  // The REPL resolves /plan into an ordinary tool-enabled, persisted turn.
  ctx.state.currentMode = "PLAN";
  ctx.state.pendingFollowUp = `/plan ${task}`;
};

export async function reviewGeneratedPlan(
  cwd: string,
  plan: SavedPlan,
  suspend?: <T>(fn: () => Promise<T>) => Promise<T>,
): Promise<string | undefined> {
  const ask = <T>(fn: () => Promise<T>) => suspend ? suspend(fn) : fn();
  if (process.stdin.isTTY !== true) {
    plan.status = "saved";
    savePlanDocument(cwd, plan);
    console.log("\nPlan saved for review. Use /view-plan or /run-plan.");
    return;
  }
  for (;;) {
    const decision = await ask(() => p.select({
      message: "What would you like to do with this plan?",
      initialValue: "save" as const,
      options: [
        { value: "approve" as const, label: "Approve and build" },
        { value: "revise" as const, label: "Request changes" },
        { value: "save" as const, label: "Save for later" },
        { value: "discard" as const, label: "Discard draft" },
      ],
    }));
    if (p.isCancel(decision) || decision === "save") {
      plan.status = "saved";
      savePlanDocument(cwd, plan);
      console.log("\nPlan saved. Source files were not changed by planning.");
      return;
    }
    if (decision === "discard") {
      deletePlan(cwd);
      clearPlanTodos(cwd);
      console.log("\nDraft discarded; conversation and user-authored plan files were preserved.");
      return;
    }
    if (decision === "revise") {
      const feedback = await ask(() => p.text({
        message: "What should change?",
        validate: (value) => value.trim() ? undefined : "Describe the requested change.",
      }));
      if (p.isCancel(feedback)) continue;
      return `/plan Revise the previous plan using this feedback: ${feedback.trim()}\n\nPrevious plan:\n${plan.content}`;
    }
    plan.status = "approved";
    savePlanDocument(cwd, plan);
    return "/run-plan";
  }
}

export const runPlanCommand: CommandHandler = async (ctx) => {
  const plan = loadPlan(ctx.cwd);
  if (!plan?.content?.trim()) {
    console.log("\nNo tool-assisted plan is available. Use /plan <task> to investigate and draft one. Legacy DAG drafts must be regenerated before execution.");
    return;
  }
  if (plan.status !== "approved") {
    if (process.stdin.isTTY !== true) {
      console.log("\nReview and approve this plan in an interactive session before running it.");
      return;
    }
    // Show exactly what will be authorized, including when resuming another session.
    renderMarkdown(renderPlan(plan));
    const ask = () => p.select({
      message: "Approve this saved plan and start implementation?",
      initialValue: "back" as const,
      options: [
        { value: "approve" as const, label: "Approve and build" },
        { value: "back" as const, label: "Go back" },
      ],
    });
    const decision = ctx.promptSuspension ? await ctx.promptSuspension(ask) : await ask();
    if (p.isCancel(decision) || decision !== "approve") return;
    plan.status = "approved";
    savePlanDocument(ctx.cwd, plan);
  }
  replacePlanTodos(ctx.cwd, plan.phases ?? [], true);
  ctx.state.currentMode = "BUILD";
  ctx.state.pendingFollowUp = approvedPlanTask(plan);
  ctx.state.pendingFollowUpIsExecution = true;
  // Normal execution owns cancellation, usage, verification, history and persistence.
  // Never run an unrelated last-dag.json or discard pre-existing workspace changes.
};

export const viewPlanCommand: CommandHandler = async (ctx) => {
  const saved = loadPlan(ctx.cwd);
  if (saved?.content) {
    renderMarkdown(renderPlan(saved));
    return;
  }
  const fixoPlanMd = path.join(ctx.cwd, ".fixo", "plan.md");
  const rootPlanMd = path.join(ctx.cwd, "plan.md");
  if (fs.existsSync(fixoPlanMd)) {
    console.log(`\n${colors.cyan}[Plan: .fixo/plan.md]${colors.reset}\n`);
    console.log(fs.readFileSync(fixoPlanMd, "utf-8"));
    return;
  }
  if (fs.existsSync(rootPlanMd)) {
    console.log(`\n${colors.cyan}[Plan: plan.md]${colors.reset}\n`);
    console.log(fs.readFileSync(rootPlanMd, "utf-8"));
    return;
  }
  const plan = loadPlan(ctx.cwd);
  if (plan) {
    console.log(`\n${colors.cyan}[Plan: .fixo/last-plan.json]${colors.reset}\n`);
    console.log(renderPlan(plan));
    return;
  }
  console.log(
    `\n${colors.yellow}No plan found (.fixo/plan.md, plan.md, or .fixo/last-plan.json).${colors.reset}`,
  );
};
