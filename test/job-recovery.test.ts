import { runInDurableObject } from 'cloudflare:test';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { OPEN_JOB_PREFIX, orphanedJobAssignments } from '../src/relay-job-recovery';
import type { AgentInfo, Job } from '../src/types';
import {
  capabilitiesWithModels,
  closeWebSocket,
  connectAgent,
  readJson,
  relayAssetUrl,
  submitJob,
  waitForWebSocketJson,
} from './helpers';

type JsonRecord = Record<string, unknown>;
interface ColdRelay { jobs: Map<string, Job>; hydratedJobs: boolean; alarm(): Promise<void> }

function newUserId(label: string): string {
  return `job-recovery-${label}-${crypto.randomUUID()}`;
}

/** Drop in-memory jobs the way a deploy or hibernation does; storage stays. */
function goCold(instance: unknown): void {
  const relay = instance as ColdRelay;
  relay.jobs.clear();
  relay.hydratedJobs = false;
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe('generation job recovery', () => {
  it('restores a queued job after a cold start and runs it when the node frees up', async () => {
    const userId = newUserId('cold-queued');
    const agent = await connectAgent(userId, capabilitiesWithModels(['image-test']));
    try {
      const first = String((await readJson<JsonRecord>(await submitJob(agent.relay, userId, { prompt: 'first', model: 'image-test' }))).job_id);
      await waitForWebSocketJson(agent.ws);
      const waiting = await readJson<JsonRecord>(await submitJob(agent.relay, userId, { prompt: 'waiting', model: 'image-test' }));
      const waitingId = String(waiting.job_id);
      expect(waiting.status).toBe('queued');

      const indexed = await runInDurableObject(agent.relay, async (instance, state) => {
        goCold(instance);
        return state.storage.get(`${OPEN_JOB_PREFIX}${waitingId}`);
      });
      expect(indexed).toBe(true);

      agent.ws.send(JSON.stringify({
        type: 'result', job_id: first, success: true,
        image_url: relayAssetUrl(userId, 'first.png'), seed: 1, generation_time_ms: 5,
      }));
      const message = await waitForWebSocketJson<JsonRecord>(agent.ws);
      expect(message).toMatchObject({ type: 'job', job_id: waitingId });
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('fails a job its node is no longer running and tells the client', async () => {
    const userId = newUserId('orphaned');
    const agent = await connectAgent(userId, capabilitiesWithModels(['image-test']));
    const outbound: { url: string; event: string | null }[] = [];
    vi.spyOn(globalThis, 'fetch').mockImplementation((input: RequestInfo | URL, init?: RequestInit) => {
      outbound.push({
        url: typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url,
        event: new Headers(init?.headers).get('X-MereRunRelay-Event'),
      });
      return Promise.resolve(new Response('ok', { status: 200 }));
    });
    try {
      const submitted = await readJson<JsonRecord>(await submitJob(agent.relay, userId, {
        prompt: 'orphaned', model: 'image-test', webhook_url: 'https://hooks.example/orphaned',
      }));
      const jobId = String(submitted.job_id);
      await waitForWebSocketJson(agent.ws);

      const stored = await runInDurableObject(agent.relay, async (instance, state) => {
        // The node restarted and came back idle: it no longer holds the job.
        for (const ws of state.getWebSockets()) {
          const attachment = ws.deserializeAttachment() as { info?: AgentInfo } | null;
          if (attachment?.info) ws.serializeAttachment({ ...attachment, info: { ...attachment.info, status: 'online', current_job_id: null } });
        }
        goCold(instance);
        await (instance as unknown as ColdRelay).alarm();
        return {
          job: await state.storage.get<Job>(`job:${jobId}`),
          open: await state.storage.get(`${OPEN_JOB_PREFIX}${jobId}`),
        };
      });

      expect(stored.open).toBeUndefined();
      expect(stored.job).toMatchObject({ status: 'failed', error: 'Agent is no longer running this job' });
      await vi.waitFor(() => {
        expect(outbound).toContainEqual({ url: 'https://hooks.example/orphaned', event: 'job.failed' });
      });
    } finally {
      closeWebSocket(agent.ws);
    }
  });
});

describe('orphanedJobAssignments', () => {
  const job = (id: string, status: Job['status'], agentId: string | null) => ({ job_id: id, status, agent_id: agentId }) as Job;
  const agents = new Map([
    ['busy-node', { info: { current_job_id: 'held' } as AgentInfo }],
    ['idle-node', { info: { current_job_id: null } as AgentInfo }],
  ]);

  it('flags jobs whose node is gone or is running something else', () => {
    const orphaned = orphanedJobAssignments([
      job('held', 'generating', 'busy-node'),
      job('dropped', 'assigned', 'idle-node'),
      job('gone', 'assigned', 'missing-node'),
      job('waiting', 'queued', null),
      job('done', 'complete', 'missing-node'),
    ], agents);
    expect(orphaned.map((item) => item.jobId)).toEqual(['dropped', 'gone']);
  });
});
