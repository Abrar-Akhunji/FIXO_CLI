import fs from "fs";
import path from "path";
import type { TaskDAG } from "./types.js";

export type PlanStatus = "draft" | "approved" | "saved";

export interface PlanPhase {
  id: string;
  title: string;
  objective: string;
  steps: string[];
  dependencies: string[];
  files: string[];
  verification: string;
}

// Phase 4.3 — the previous re-export façade for LoopTrapDetector
// and friends has been removed. It had zero live consumers (the
// loop-trap test always imported directly from runtime/loop-trap,
// and SingleAgent never used this path). Callers that need the
// detector should import from '../runtime/loop-trap.js' directly.

export interface SavedPlan {
  /** Authoritative tool-assisted response; never reconstructed from a DAG. */
  content?: string;
  inspectedFiles?: string[];
  version?: 2;
  status?: PlanStatus;
  revision?: number;
  task: string;
  createdAt: string;
  taskType:
    "chat" | "review" | "mutation" | "test-fix" | "refactor" | "investigation";
  expectedFiles: string[];
  verificationCommand: string | null;
  stages: string[];
  phases?: PlanPhase[];
  assumptions?: string[];
  risks?: string[];
}

const DEFAULT_STAGES = [
  "Understand: inspect indexed context and relevant files before editing.",
  "Plan: choose patch-based edits and expected verification command.",
  "Act: apply minimal workspace-scoped changes through guarded tools.",
  "Verify: run detected checks or configured checkCommand.",
  "Summarize: report changed files, checks, and residual risk.",
];

export function createStructuredPlan(task: string): SavedPlan {
  const lower = task.toLowerCase();
  const taskType: SavedPlan["taskType"] = lower.includes("review")
    ? "review"
    : lower.includes("test") || lower.includes("failing")
      ? "test-fix"
      : lower.includes("refactor")
        ? "refactor"
        : /explain|what|why|how|list|show/.test(lower)
          ? "investigation"
          : /^(hi|hello|hey|thanks|thank you|ok|bye)\b/.test(lower)
            ? "chat"
            : "mutation";
  const extensions =
    "(ts|tsx|js|jsx|mjs|cjs|py|go|rs|java|rb|php|css|scss|json|md|yml|yaml|toml|sh|bash|txt|html|vue|svelte)";
  const expectedFiles = Array.from(
    task.matchAll(new RegExp(`\\b([\\w./-]+\\.${extensions})\\b`, "gi")),
  ).map((match) => match[1]);
  const verificationCommand =
    taskType === "chat" || taskType === "investigation" || taskType === "review"
      ? null
      : "auto-detect";
  return {
    version: 2,
    status: "draft",
    revision: 1,
    task,
    taskType,
    expectedFiles,
    verificationCommand,
    createdAt: new Date().toISOString(),
    stages: DEFAULT_STAGES,
    phases: DEFAULT_STAGES.map((stage, index) => {
      const [title, ...rest] = stage.split(":");
      const objective = rest.join(":").trim() || stage;
      return {
        id: `phase-${index + 1}`,
        title,
        objective,
        steps: [objective],
        dependencies: index === 0 ? [] : [`phase-${index}`],
        files: expectedFiles,
        verification:
          title === "Verify"
            ? verificationCommand ?? "Review the resulting answer for completeness."
            : "Confirm the phase output before continuing.",
      };
    }),
    assumptions: [],
    risks: [],
  };
}

/** Build the user-facing implementation plan from the orchestrator's DAG. */
export function createPlanFromDAG(
  task: string,
  dag: TaskDAG,
  revision = 1,
): SavedPlan {
  const fallback = createStructuredPlan(task);
  const phases: PlanPhase[] = dag.subtasks.map((subtask, index) => {
    const sentences = subtask.description
      .split(/(?:\r?\n|(?<=[.!?])\s+)/)
      .map((line) => line.replace(/^[-*\d.)\s]+/, "").trim())
      .filter(Boolean);
    return {
      id: subtask.id || `phase-${index + 1}`,
      title: subtask.title || `Phase ${index + 1}`,
      objective: subtask.description || subtask.title,
      steps: sentences.length > 0 ? sentences : [subtask.title],
      dependencies: [...(subtask.dependencies ?? [])],
      files: [...(subtask.files ?? [])],
      verification:
        subtask.persona === "test"
          ? "Run the relevant automated tests and record the result."
          : subtask.persona === "reviewer"
            ? "Review the completed changes against the request and report any gaps."
            : "Verify the phase output before marking it complete.",
    };
  });
  const expectedFiles = Array.from(new Set(phases.flatMap((phase) => phase.files)));
  return {
    ...fallback,
    version: 2,
    status: "draft",
    revision,
    expectedFiles,
    phases: phases.length > 0 ? phases : fallback.phases,
    stages: (phases.length > 0 ? phases : fallback.phases ?? []).map(
      (phase) => `${phase.title}: ${phase.objective}`,
    ),
    assumptions: [
      "The plan will not modify project files until it is explicitly approved.",
      "Each phase is verified before dependent work begins.",
    ],
    risks: [
      "File scope may change after deeper code inspection.",
      "Provider or test failures must be surfaced instead of retried indefinitely.",
    ],
  };
}

export function isImplementationPlanRequest(input: string): boolean {
  const normalized = input.trim().toLowerCase();
  if (!normalized || /\b(?:do not|don't|stop|without)\s+(?:creat\w*|writ\w*|mak\w*|plann\w*)/.test(normalized)) {
    return false;
  }
  if (/^(?:please\s+)?(?:(?:can|could|would) you\s+)?(?:explain|describe|why|what|how)\b/.test(normalized) ||
      /^(?:please\s+)?(?:implement|execute|run|follow)\s+(?:(?:the|this|my|approved|saved)\s+)*plan\b/.test(normalized)) return false;
  // Match a requested deliverable, not an arbitrary mention of an earlier plan.
  // In particular, "give me the truth behind this implementation plan" is a question.
  return (
    /\b(?:create|draft|prepare|write|make|produce|develop|outline|give me|revise|update)\s+(?:(?:a|an|the|this|my|our|proper|detailed|comprehensive|implementation|step-by-step|phased|new|updated)\s+)*plan\b/.test(normalized) ||
    /^(?:please\s+)?plan\s+(?:this|the|my|how\b)/.test(normalized)
  );
}

export function validatePlan(plan: unknown): plan is SavedPlan {
  if (!plan || typeof plan !== "object") return false;
  const p = plan as SavedPlan;
  return (
    typeof p.task === "string" &&
    typeof p.createdAt === "string" &&
    [
      "chat",
      "review",
      "mutation",
      "test-fix",
      "refactor",
      "investigation",
    ].includes(p.taskType) &&
    Array.isArray(p.expectedFiles) &&
    (typeof p.verificationCommand === "string" ||
      p.verificationCommand === null) &&
    Array.isArray(p.stages) &&
    p.stages.every((stage) => typeof stage === "string") &&
    (p.content === undefined || typeof p.content === "string")
  );
}

export function savePlan(cwd: string, task: string): SavedPlan {
  const plan = createStructuredPlan(task);
  return savePlanDocument(cwd, plan);
}

export function savePlanDocument(cwd: string, plan: SavedPlan): SavedPlan {
  const dir = path.join(cwd, ".fixo");
  fs.mkdirSync(dir, { recursive: true });
  const file = path.join(dir, "last-plan.json");
  const temporary = `${file}.${process.pid}.tmp`;
  fs.writeFileSync(
    temporary,
    JSON.stringify(plan, null, 2) + "\n",
    "utf-8",
  );
  fs.renameSync(temporary, file);
  return plan;
}

export function deletePlan(cwd: string): void {
  // Only remove metadata owned by this workflow, never a user-authored plan.md.
  for (const filename of ["last-plan.json"]) {
    try { fs.rmSync(path.join(cwd, ".fixo", filename), { force: true }); } catch { /* best effort */ }
  }
}

export function loadPlan(cwd: string): SavedPlan | null {
  const file = path.join(cwd, ".fixo", "last-plan.json");
  if (!fs.existsSync(file)) return null;
  try {
    const parsed = JSON.parse(fs.readFileSync(file, "utf-8")) as unknown;
    return validatePlan(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

export function renderPlan(plan: SavedPlan): string {
  if (plan.content) return plan.content;
  const phases = plan.phases ?? plan.stages.map((stage, index) => ({
    id: `phase-${index + 1}`,
    title: `Phase ${index + 1}`,
    objective: stage,
    steps: [stage],
    dependencies: index === 0 ? [] : [`phase-${index}`],
    files: plan.expectedFiles,
    verification: "Confirm the phase output before continuing.",
  }));
  return [
    `# Implementation plan`,
    ``,
    `**Objective:** ${plan.task}`,
    `**Status:** ${plan.status ?? "draft"} · revision ${plan.revision ?? 1}`,
    ``,
    ...phases.flatMap((phase, index) => [
      `## Phase ${index + 1} — ${phase.title}`,
      phase.objective,
      ...(phase.dependencies.length > 0 ? [`Depends on: ${phase.dependencies.join(", ")}`] : []),
      ...(phase.files.length > 0 ? [`Files: ${phase.files.join(", ")}`] : []),
      ...phase.steps.map((step) => `- [ ] ${step}`),
      `- Verify: ${phase.verification}`,
      ``,
    ]),
    ...(plan.assumptions?.length ? ["## Assumptions", ...plan.assumptions.map((item) => `- ${item}`), ""] : []),
    ...(plan.risks?.length ? ["## Risks and safeguards", ...plan.risks.map((item) => `- ${item}`)] : []),
  ].join("\n");
}

/* ──────────────────────── Trivial Query Detection ──────────────────────── */

export const TRIVIAL_PATTERNS = [
  /^(hi|hey|hello|howdy|yo|sup|greetings|hola|namaste)/i,
  /^(thanks|thank you|thx|ty|cheers)/i,
  /^(what can you do|who are you|help me|how does this work)/i,
  /^(good morning|good evening|good night|gm|gn)/i,
  /^(ok|okay|sure|great|nice|cool|awesome|perfect|got it)/i,
  /^(bye|goodbye|see you|later|exit|quit)/i,
];

export function isTrivialQuery(input: string): boolean {
  const trimmed = input.trim();
  if (trimmed.length < 3) return true;
  if (trimmed.length > 100) return false; // Long inputs are usually tasks

  for (const pattern of TRIVIAL_PATTERNS) {
    if (pattern.test(trimmed)) return true;
  }

  return false;
}

/* ──────────────────────── Complexity Classification ──────────────────────── */

export interface ComplexityClassification {
  complexity: "simple" | "complex";
  reason: string;
}

export function classifyComplexityHeuristic(
  task: string,
): ComplexityClassification {
  const trimmed = task.trim();
  if (isTrivialQuery(trimmed)) {
    return { complexity: "simple", reason: "Trivial chat query" };
  }

  const plan = createStructuredPlan(trimmed);
  if (
    plan.taskType === "chat" ||
    plan.taskType === "investigation" ||
    plan.taskType === "review"
  ) {
    return { complexity: "simple", reason: `Task type is ${plan.taskType}` };
  }

  // Check expected files.
  if (plan.expectedFiles.length > 1) {
    return {
      complexity: "complex",
      reason: `Affects multiple files: ${plan.expectedFiles.join(", ")}`,
    };
  }

  // Keywords that hint at complex operations
  const complexKeywords = [
    "system-wide",
    "across the codebase",
    "all files",
    "every file",
    "refactor the entire",
    "multiple modules",
    "architecture",
    "orchestration",
    "parallel",
    "concurrent",
  ];
  const lower = trimmed.toLowerCase();
  for (const kw of complexKeywords) {
    if (lower.includes(kw)) {
      return {
        complexity: "complex",
        reason: `Contains complexity keyword: "${kw}"`,
      };
    }
  }

  // Simple edits / single file modifications are default simple
  return {
    complexity: "simple",
    reason: "Single-file or narrow mutation scope",
  };
}

import type { AgentClient } from "./agent/agent-client.js";

export async function classifyComplexityModel(
  task: string,
  model: string,
  client: AgentClient,
): Promise<ComplexityClassification> {
  const heuristic = classifyComplexityHeuristic(task);
  // If heuristic is already complex, or if it is trivially simple, return it to save latency/tokens.
  if (
    heuristic.complexity === "complex" ||
    heuristic.reason.startsWith("Trivial")
  ) {
    return heuristic;
  }

  const systemPrompt = `You are the FixO Complexity Classifier. Your job is to classify if a software engineering task is SIMPLE or COMPLEX.

CRITERIA:
- SIMPLE: Questions, explanations, conceptual reviews, single-file mutations (e.g. adding a field, fixing a minor bug, writing a test for a single file), or basic script creation.
- COMPLEX: Multi-file changes, large refactoring, integration changes across layers (e.g. modifying both frontend and backend, changing API contracts between multiple files), or anything requiring parallel execution of subtasks.

Output ONLY a JSON object:
{
  "complexity": "simple" | "complex",
  "reason": "short explanation of the decision"
}
NO markdown formatting, NO backticks, and NO conversational text.`;

  try {
    const response = await client.chat(
      [
        { role: "system", content: systemPrompt },
        { role: "user", content: task },
      ],
      model,
      { agent_task_type: "investigation", required_capabilities: ["fast"] },
    );
    const content = response.content?.trim() || "";
    // Clean JSON from potential markdown blocks
    const jsonMatch = content.match(/\{[\s\S]*\}/);
    const parsed = JSON.parse(jsonMatch ? jsonMatch[0] : content);
    if (
      parsed &&
      (parsed.complexity === "simple" || parsed.complexity === "complex")
    ) {
      return {
        complexity: parsed.complexity,
        reason: parsed.reason || "Model classification",
      };
    }
  } catch (err) {
    // Fallback to heuristic
  }

  return heuristic;
}
