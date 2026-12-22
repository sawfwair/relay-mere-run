import type { AgentInfo, Job, Tool } from './types';

/**
 * Generation jobs live in memory while the Relay object is warm. After a
 * deploy or hibernation the object starts empty, so queued and assigned jobs
 * would otherwise sit in storage with nothing to dispatch or settle them.
 * A small index of open job ids lets a cold object find them without
 * listing every job it ever stored.
 */
export const OPEN_JOB_PREFIX = 'open-job:';
/** The same index for tool work, which can wait behind generation jobs. */
export const OPEN_TOOL_PREFIX = 'open-tool:';
const PAGE_SIZE = 64;

export function isOpenJob(job: Pick<Job, 'status'>): boolean {
  return job.status === 'queued' || job.status === 'assigned' || job.status === 'generating';
}

export async function syncOpenJobIndex(storage: DurableObjectStorage, job: Job): Promise<void> {
  const key = `${OPEN_JOB_PREFIX}${job.job_id}`;
  if (isOpenJob(job)) {
    await storage.put(key, true);
  } else {
    await storage.delete(key);
  }
}

export function isOpenTool(tool: Pick<Tool, 'status'>): boolean {
  return tool.status === 'queued' || tool.status === 'processing';
}

export async function syncOpenToolIndex(storage: DurableObjectStorage, tool: Tool): Promise<void> {
  const key = `${OPEN_TOOL_PREFIX}${tool.tool_id}`;
  if (isOpenTool(tool)) {
    await storage.put(key, true);
  } else {
    await storage.delete(key);
  }
}

async function* openIds(storage: DurableObjectStorage, prefix: string): AsyncGenerator<string> {
  let startAfter: string | undefined;
  for (;;) {
    const page = await storage.list<boolean>({ prefix, limit: PAGE_SIZE, startAfter });
    for (const key of page.keys()) {
      startAfter = key;
      yield key.slice(prefix.length);
    }
    if (page.size < PAGE_SIZE) return;
  }
}

/** Load every still-open job into memory; drop index entries for jobs that settled. */
export async function hydrateOpenJobs(storage: DurableObjectStorage, jobs: Map<string, Job>): Promise<number> {
  let restored = 0;
  for await (const jobId of openIds(storage, OPEN_JOB_PREFIX)) {
    if (jobs.has(jobId)) continue;
    const job = await storage.get<Job>(`job:${jobId}`);
    if (job && isOpenJob(job)) {
      jobs.set(jobId, job);
      restored += 1;
    } else {
      await storage.delete(`${OPEN_JOB_PREFIX}${jobId}`);
    }
  }
  return restored;
}

/** The same for tool work. */
export async function hydrateOpenTools(storage: DurableObjectStorage, tools: Map<string, Tool>): Promise<number> {
  let restored = 0;
  for await (const toolId of openIds(storage, OPEN_TOOL_PREFIX)) {
    if (tools.has(toolId)) continue;
    const tool = await storage.get<Tool>(`tool:${toolId}`);
    if (tool && isOpenTool(tool)) {
      tools.set(toolId, tool);
      restored += 1;
    } else {
      await storage.delete(`${OPEN_TOOL_PREFIX}${toolId}`);
    }
  }
  return restored;
}

/**
 * Jobs held by a node that is gone, or by a connected node that is no longer
 * working on them (it restarted or reconnected and reported other work).
 */
export function orphanedJobAssignments(
  jobs: Iterable<Job>,
  agents: Map<string, { info: AgentInfo }>
): OrphanedWork[] {
  const held: HeldWork[] = [];
  for (const job of jobs) {
    if ((job.status === 'assigned' || job.status === 'generating') && job.agent_id) {
      held.push({ workId: job.job_id, agentId: job.agent_id });
    }
  }
  return orphanedWork(held, agents);
}

/** The same check for tool work. */
export function orphanedToolAssignments(
  tools: Iterable<Tool>,
  agents: Map<string, { info: AgentInfo }>
): OrphanedWork[] {
  const held: HeldWork[] = [];
  for (const tool of tools) {
    if (tool.status === 'processing' && tool.agent_id) held.push({ workId: tool.tool_id, agentId: tool.agent_id });
  }
  return orphanedWork(held, agents);
}

interface HeldWork { workId: string; agentId: string }
export interface OrphanedWork { jobId: string; agentId: string; reason: string }

function orphanedWork(held: HeldWork[], agents: Map<string, { info: AgentInfo }>): OrphanedWork[] {
  const orphaned: OrphanedWork[] = [];
  for (const { workId, agentId } of held) {
    const agent = agents.get(agentId);
    if (!agent) {
      orphaned.push({ jobId: workId, agentId, reason: 'Agent disconnected' });
    } else if (agent.info.current_job_id !== workId) {
      orphaned.push({ jobId: workId, agentId, reason: 'Agent is no longer running this job' });
    }
  }
  return orphaned;
}
