import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { AgentPool } from "../agent/agent-pool.js";
import { Orchestrator } from "../agent/orchestrator.js";
import { ConversationManager } from "../agent/conversation.js";
import { routeAndExecute } from "../agent/task-router.js";
import type { SingleAgent } from "../agent/single-agent.js";
import type { AgentContext, Subtask } from "../types.js";

const task = (id: string, dependencies: string[] = [], persona: Subtask["persona"] = "code"): Subtask => ({ id, title: id, description: id, persona, dependencies, files: ["src.ts"], status: "pending" });
function workspace(t: { after: (fn: () => void) => void }): AgentContext {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), "fixo-execution-safety-"));
  t.after(() => fs.rmSync(cwd, { recursive: true, force: true }));
  return { cwd, task: "refactor the entire auth system across the codebase", model: "auto", verbose: false, selectedFiles: [], mode: "BUILD", yes: true };
}

test("cancelling a pool prevents dependent work from starting even if an active worker returns success", async (t) => {
  const context = workspace(t);
  const pool = new AgentPool(1, 5);
  const started: string[] = [];
  let aborted = 0;
  pool.worker = { abort: () => { aborted++; }, run: async (_context: AgentContext, current: Subtask) => {
    started.push(current.id);
    pool.abort();
    return { success: true, output: "late response after cancellation" };
  } } as any;
  const subtasks = [task("first"), task("second", ["first"])];
  assert.equal(await pool.execute(context, { subtasks }), false);
  assert.deepEqual(started, ["first"]);
  assert.equal(aborted, 1);
  assert.equal(subtasks[1].status, "pending");
});

test("exhausted review attempts are failure, not successful completion", async (t) => {
  const pool = new AgentPool(1, 5, 1);
  pool.worker = { run: async () => ({ success: true, output: "NOT APPROVED: regression remains" }) } as any;
  const review = task("review", [], "reviewer");
  assert.equal(await pool.execute(workspace(t), { subtasks: [review] }), false);
  assert.equal(review.status, "failed");
  assert.match(review.result!, /Review not approved/);
});

test("a failing complex run preserves dirty files and its partial edits", async (t) => {
  const context = workspace(t);
  const git = (...args: string[]) => execFileSync("git", args, { cwd: context.cwd, stdio: "ignore" });
  git("init");
  fs.writeFileSync(path.join(context.cwd, "src.ts"), "original\n");
  fs.writeFileSync(path.join(context.cwd, "unrelated.ts"), "original\n");
  git("add", ".");
  git("-c", "user.email=test@example.com", "-c", "user.name=Test", "commit", "-m", "fixture");
  fs.writeFileSync(path.join(context.cwd, "src.ts"), "user edit\n");
  fs.writeFileSync(path.join(context.cwd, "unrelated.ts"), "unrelated user edit\n");
  t.mock.method(Orchestrator.prototype, "plan", async () => ({ subtasks: [task("change")] }));
  t.mock.method(AgentPool.prototype, "execute", async (_ctx, dag) => {
    fs.appendFileSync(path.join(context.cwd, "src.ts"), "partial agent edit\n");
    dag.subtasks[0].status = "failed";
    dag.subtasks[0].result = "Test failure";
    dag.subtasks[0].touchedFiles = [path.join(context.cwd, "src.ts")];
    return false;
  });
  const running: unknown[] = [];
  const agent = { getClient: () => { throw new Error("use heuristic"); } } as unknown as SingleAgent;
  const result = await routeAndExecute(context.task, context, { agent, conversation: new ConversationManager(), verbose: false, onRunningTask: (task) => running.push(task) });
  assert.equal(result.result.success, false);
  assert.equal(fs.readFileSync(path.join(context.cwd, "src.ts"), "utf8"), "user edit\npartial agent edit\n");
  assert.equal(fs.readFileSync(path.join(context.cwd, "unrelated.ts"), "utf8"), "unrelated user edit\n");
  assert.deepEqual(result.result.modifiedFiles, [path.join(context.cwd, "src.ts")]);
  assert.ok(running[0] instanceof Orchestrator);
  assert.ok(running[1] instanceof AgentPool);
  assert.equal(running.at(-1), null);
});

test("orchestrator cancellation cannot fall through into fallback execution", async (t) => {
  const orchestrator = new Orchestrator();
  orchestrator.abort();
  await assert.rejects(orchestrator.plan(workspace(t)), /abort/i);
});
