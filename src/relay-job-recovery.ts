import type { AgentInfo, Job } from './types';

/**
 * Generation jobs live in memory while the Relay object is warm. After a
 * deploy or hibernation the object starts empty, so queued and assigned jobs
 * would otherwise sit in storage with nothing to dispatch or settle them.
 * A small index of open job ids lets a cold object find them without
 * listing every job it ever stored.
 */
export const OPEN_JOB_PREFIX = 'open-job:';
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

async function* openJobIds(storage: DurableObjectStorage): AsyncGenerator<string> {
  let startAfter: string | undefined;
  for (;;) {
    const page = await storage.list<boolean>({ prefix: OPEN_JOB_PREFIX, limit: PAGE_SIZE, startAfter });
    for (const key of page.keys()) {
      startAfter = key;
      yield key.slice(OPEN_JOB_PREFIX.length);
    }
    if (page.size < PAGE_SIZE) return;
  }
}

/** Load every still-open job into memory; drop index entries for jobs that settled. */
export async function hydrateOpenJobs(storage: DurableObjectStorage, jobs: Map<string, Job>): Promise<number> {
  let restored = 0;
  for await (const jobId of openJobIds(storage)) {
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

/**
 * Jobs held by a node that is gone, or by a connected node that is no longer
 * working on them (it restarted or reconnected and reported other work).
 */
export function orphanedJobAssignments(
  jobs: Iterable<Job>,
  agents: Map<string, { info: AgentInfo }>
): { jobId: string; agentId: string; reason: string }[] {
  const orphaned: { jobId: string; agentId: string; reason: string }[] = [];
  for (const job of jobs) {
    if ((job.status !== 'assigned' && job.status !== 'generating') || !job.agent_id) continue;
    const agent = agents.get(job.agent_id);
    if (!agent) {
      orphaned.push({ jobId: job.job_id, agentId: job.agent_id, reason: 'Agent disconnected' });
    } else if (agent.info.current_job_id !== job.job_id) {
      orphaned.push({ jobId: job.job_id, agentId: job.agent_id, reason: 'Agent is no longer running this job' });
    }
  }
  return orphaned;
}
