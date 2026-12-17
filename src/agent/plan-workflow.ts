import { isImplementationPlanRequest, type SavedPlan, type PlanPhase } from "../planner.js";
import type { AgentResult } from "../types.js";

/** PLAN restricts capabilities. Only an explicit request changes the deliverable. */
export function resolvePlanRequest(input: string): { task: string; planning: boolean } {
  const command = input.match(/^\/plan\s+([\s\S]+)$/i);
  if (command) return { task: command[1].trim(), planning: true };
  return { task: input, planning: !input.startsWith("/") && isImplementationPlanRequest(input) };
}

export const PLAN_RESEARCH_INSTRUCTIONS = `
The user explicitly requested an implementation plan. Investigate before drafting it.
Use read_file and search_code to inspect the relevant implementation and tests, following
dependencies as needed. A repository map or list of filenames is not an audit.
When asked to find bugs AND plan fixes, find and substantiate the bugs now; do not
substitute a future "audit the codebase" phase for the requested investigation.
Report confirmed findings with file:line evidence, distinguish hypotheses and unknowns,
and explain inspection coverage and unrun checks. Never claim to have inspected every
file, verified a fix, or found a defect solely from a filename. Empty/new repositories
and blocked reads should be described honestly. Ask for clarification if needed.
Use conversation history for revisions and questions about earlier findings.
Present concise findings first, then ## Phase 1 — <title> (and subsequent numbered phases).
Each phase has concrete - [ ] tasks, affected files, dependencies when needed, and a
specific verification check. Do not repeat the objective as a second checklist.
Separate investigation todos from future implementation todos. Leave future work pending;
do not execute it or mark it done. Stop after presenting the plan for user review.
Only the user may approve implementation. Do not call exit_plan_mode or modify source files.
If this turn only needs clarification, ask the question without inventing plan phases.
`;

/** Save the answer actually produced; never manufacture phases after a failed run. */
export function planFromResult(task: string, result: AgentResult, previous?: SavedPlan | null): SavedPlan | null {
  if (!result.success || !result.response.trim()) return null;
  const headings = [...result.response.matchAll(/^#{1,3}\s+Phase\s+\d+\s*(?:[—–:.-]\s*)?(.+)$/gim)];
  if (!headings.length) return null;
  const phases: PlanPhase[] = headings.map((heading, index) => {
    const body = result.response.slice(heading.index! + heading[0].length, headings[index + 1]?.index).trim();
    const steps = [...body.matchAll(/^\s*[-*]\s+\[[ xX]\]\s+(.+)$/gm)].map((match) => match[1]);
    return {
      id: `phase-${index + 1}`, title: heading[1].trim(), objective: "", steps,
      dependencies: [], files: [], verification: "",
    };
  });
  if (phases.some((phase) => !phase.steps.length)) return null;
  return {
    version: 2, status: "draft", revision: previous ? (previous.revision ?? 1) + 1 : 1,
    task, createdAt: new Date().toISOString(), taskType: "investigation",
    expectedFiles: [], verificationCommand: null,
    stages: phases.map((phase) => phase.title), phases,
    content: result.response, inspectedFiles: result.inspectedFiles ?? [],
  };
}

export function approvedPlanTask(plan: SavedPlan): string {
  if (plan.status !== "approved" || !plan.content?.trim()) {
    throw new Error("A reviewed, tool-assisted plan must be approved before implementation.");
  }
  return `Implement the approved work below. Inspect current source before editing, maintain the todo list, and verify changes. This is an execution request, not a request for another plan.\n\n${plan.content}`;
}
