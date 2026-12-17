import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { PLAN_RESEARCH_INSTRUCTIONS, approvedPlanTask, planFromResult, resolvePlanRequest } from "../agent/plan-workflow.js";
import { SingleAgent } from "../agent/single-agent.js";
import { ConversationManager } from "../agent/conversation.js";
import { routeAndExecute } from "../agent/task-router.js";
import { deletePlan, loadPlan, renderPlan, savePlanDocument } from "../planner.js";
import { runPlanCommand } from "../ui/commands/task-commands.js";
import type { AgentContext, AgentResult } from "../types.js";
import type { CommandContext } from "../ui/commands/types.js";

const planText = "Confirmed: src.ts:1 always returns false.\n\n## Phase 1 — Correct the predicate\n- [ ] Fix src.ts after approval.\n- [ ] Test both outcomes.\n\nCoverage: src.ts only; tests not run.";
const usage = { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 };
const response = (content: string) => ({ content, tool_calls: [], usage, model: "test-model" });
const read = { ...response("Inspecting the predicate."), tool_calls: [{ id: "read-1", type: "function", function: { name: "read_file", arguments: '{"path":"src.ts"}' } }] };

function sandbox(t: { after: (fn: () => void) => void }) {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), "fixo-plan-workflow-"));
  fs.writeFileSync(path.join(cwd, "src.ts"), "export const valid = () => false;\n");
  t.after(() => fs.rmSync(cwd, { recursive: true, force: true }));
  return cwd;
}

test("screenshot follow-ups are questions, not new implementation plans", () => {
  for (const input of [
    "give me the list of all the mistakes that you have found in the code base audit ?",
    "give me the truth behind this implementation plan; did you read every code file?",
    "Did you actually inspect the codebase? Give me a short answer.",
    "Explain how to create a detailed implementation plan",
    "Do not create a plan. Show the findings.",
    "Implement the approved plan: create a plan viewer",
  ]) assert.equal(resolvePlanRequest(input).planning, false, input);
  for (const input of [
    "ok so i want you to Create a proper detailed implementation plan and find all the bugs issues in this entire project",
    "Create a detailed implementation plan for auth",
    "Please plan this migration phase by phase",
    "/plan inspect src.ts and plan a fix",
  ]) assert.equal(resolvePlanRequest(input).planning, true, input);
});

test("research, saved plan and screenshot follow-ups share one tool-enabled conversation", async (t) => {
  const cwd = sandbox(t);
  const agent = new SingleAgent();
  const conversation = new ConversationManager();
  const calls: any[][] = [];
  const replies = [read, response(planText), response("The only confirmed finding is src.ts:1. Other files have not been audited."), response("No. I read src.ts only, not every file.")];
  (agent as any).client = { chat: async (messages: any[], _model: string, options: any) => {
    calls.push(structuredClone(messages));
    assert.ok(options.tools.some((tool: any) => tool.function.name === "read_file"));
    assert.ok(!options.tools.some((tool: any) => tool.function.name === "delete_file"));
    assert.ok(replies.length, "unexpected classifier/replan request");
    return replies.shift();
  } };
  const context: AgentContext = { task: "Create a detailed implementation plan and audit src.ts", model: "test-model", cwd, verbose: false, selectedFiles: [], mode: "PLAN", planning: true, systemPromptOverride: PLAN_RESEARCH_INSTRUCTIONS };
  const deps = { agent, conversation, verbose: false };
  const initial = await routeAndExecute(context.task, context, deps);
  assert.equal(initial.result.success, true);
  assert.equal(initial.result.toolCallCount, 1);
  assert.equal(initial.result.tokensUsed.total_tokens, 30);
  assert.deepEqual(initial.result.inspectedFiles, ["src.ts"]);
  assert.ok(calls[1].some((message) => message.role === "tool" && message.content.includes("valid")));
  const plan = planFromResult(context.task, initial.result)!;
  assert.ok(plan);
  savePlanDocument(cwd, plan);
  const stored = fs.readFileSync(path.join(cwd, ".fixo/last-plan.json"), "utf8");
  for (const task of ["give me the list of all the mistakes that you have found in the code base audit ?", "Did you read every code file? Give a short answer."]) {
    const request = resolvePlanRequest(task);
    const next = await routeAndExecute(task, { ...context, ...request, systemPromptOverride: undefined }, deps);
    assert.equal(next.route, "simple");
    assert.doesNotMatch(next.result.response, /## Phase/);
    assert.equal(fs.readFileSync(path.join(cwd, ".fixo/last-plan.json"), "utf8"), stored);
  }
  assert.equal(conversation.exportHistory().filter((message) => message.role === "user").length, 3);
  assert.ok(calls[2].some((message) => message.role === "assistant" && message.content.includes("src.ts:1")));
  assert.match(renderPlan(loadPlan(cwd)!), /Inspection record: 1 file/);
  assert.equal(fs.readFileSync(path.join(cwd, "src.ts"), "utf8"), "export const valid = () => false;\n");
});

test("a provider that skips research cannot produce a saved generic plan", async (t) => {
  const cwd = sandbox(t);
  const agent = new SingleAgent();
  let calls = 0;
  (agent as any).client = { chat: async () => { calls++; return response(planText); } };
  const result = await agent.runStreaming({ task: "Create an implementation plan for src.ts", model: "test-model", cwd, verbose: false, selectedFiles: [], mode: "PLAN", planning: true }, new ConversationManager());
  assert.equal(calls, 2, "one bounded nudge, not an infinite retry");
  assert.equal(result.success, false);
  assert.equal(result.tokensUsed.total_tokens, 30);
  assert.equal(planFromResult("task", result), null);
  assert.equal(loadPlan(cwd), null);
});

test("non-REPL plan requests are read-only even when a provider attempts edits or shell execution", async (t) => {
  const cwd = sandbox(t);
  const agent = new SingleAgent();
  const call = (name: string, args: Record<string, string>) => ({ ...response(""), tool_calls: [{ id: name, type: "function", function: { name, arguments: JSON.stringify(args) } }] });
  const replies = [read, call("write_file", { path: "src.ts", content: "unauthorized edit" }), call("run_command", { command: "touch unauthorized.txt" }), response(planText)];
  const messages: any[][] = [];
  (agent as any).client = { chat: async (history: any[]) => { messages.push(structuredClone(history)); assert.ok(replies.length); return replies.shift(); } };
  // No mode/planning flags: the router must infer the same boundary as the REPL.
  const context: AgentContext = { task: "Create a detailed implementation plan to refactor the entire codebase", cwd, model: "test-model", verbose: false, selectedFiles: [], yes: true };
  const routed = await routeAndExecute(context.task, context, { agent, conversation: new ConversationManager(), verbose: false });
  assert.equal(routed.route, "simple");
  assert.equal(context.mode, "PLAN");
  assert.equal(context.planning, true);
  assert.match(context.systemPromptOverride!, /Investigate before drafting/);
  assert.equal(fs.readFileSync(path.join(cwd, "src.ts"), "utf8"), "export const valid = () => false;\n");
  assert.equal(fs.existsSync(path.join(cwd, "unauthorized.txt")), false);
  assert.equal(fs.existsSync(path.join(cwd, ".git")), false);
  assert.ok(messages.at(-1)!.some((message) => message.role === "tool" && /blocked in PLAN/.test(message.content)));
  assert.ok(messages.at(-1)!.some((message) => message.role === "tool" && /unavailable in PLAN/.test(message.content)));
});

test("approved plans queue normal BUILD execution; legacy/corrupt plans cannot run stale DAGs", async (t) => {
  const cwd = sandbox(t);
  const result: AgentResult = { success: true, response: planText, inspectedFiles: ["src.ts"], modifiedFiles: [], toolCallCount: 1, tokensUsed: usage, durationMs: 1 };
  const plan = planFromResult("Audit src.ts", result)!;
  assert.throws(() => approvedPlanTask(plan), /approved/);
  plan.status = "approved";
  savePlanDocument(cwd, plan);
  const ctx = { cwd, state: { currentMode: "PLAN" }, handleInput: () => { throw new Error("must synchronize mode before execution"); } } as unknown as CommandContext;
  await runPlanCommand(ctx);
  assert.equal(ctx.state.currentMode, "BUILD");
  assert.equal(ctx.state.pendingFollowUpIsExecution, true);
  assert.match(ctx.state.pendingFollowUp!, /src.ts:1/);
  fs.writeFileSync(path.join(cwd, ".fixo/last-plan.json"), "broken json");
  assert.equal(loadPlan(cwd), null);
  const next = { ...ctx, state: { currentMode: "PLAN" } } as CommandContext;
  await runPlanCommand(next);
  assert.equal(next.state.pendingFollowUp, undefined);
  assert.equal(next.state.currentMode, "PLAN");
  fs.writeFileSync(path.join(cwd, ".fixo/plan.md"), "user-owned notes");
  deletePlan(cwd);
  assert.equal(fs.readFileSync(path.join(cwd, ".fixo/plan.md"), "utf8"), "user-owned notes");
});
