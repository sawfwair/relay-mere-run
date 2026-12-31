import { runInDurableObject } from 'cloudflare:test';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { PICTURE_NOT_MADE_ERROR } from '../src/relay-job-dependencies';
import { TOOL_RESULT_TOO_LARGE_ERROR } from '../src/relay-agent-tool';
import { TOOL_REQUEST_TOO_LARGE_ERROR } from '../src/relay-api-tools';
import { OPEN_TOOL_PREFIX } from '../src/relay-job-recovery';
import type { AgentInfo, Job, Tool } from '../src/types';
import {
  capabilitiesWithModels,
  capabilitiesWithPlugin,
  closeWebSocket,
  connectAgent,
  getRelay,
  readJson,
  relayAssetUrl,
  submitJob,
  submitTool,
  waitForWebSocketJson,
} from './helpers';

type JsonRecord = Record<string, unknown>;
interface ColdRelay { jobs: Map<string, Job>; tools: Map<string, Tool>; hydratedJobs: boolean; alarm(): Promise<void> }

// Local storage refuses a value over 8 MiB. Production, which is key-value backed, refuses one over 128 KiB.
const OVER_STORAGE_LIMIT = 9_000_000;
const FILM_MODELS = capabilitiesWithModels(['image-test', 'video-test']);
const PICTURE = { prompt: 'a picture', model: 'image-test', background: true } as const;
const TAKE = { prompt: 'a take', model: 'video-test', kind: 'video', background: true } as const;

function newUserId(label: string): string {
  return `film-jobs-${label}-${crypto.randomUUID()}`;
}

/** Drop in-memory work the way a deploy or hibernation does; storage stays. */
function goCold(instance: unknown): void {
  const relay = instance as ColdRelay;
  relay.jobs.clear();
  relay.tools.clear();
  relay.hydratedJobs = false;
}

async function submittedId(response: Response): Promise<string> {
  const body = await readJson<JsonRecord>(response);
  expect(response.status, JSON.stringify(body)).toBe(200);
  return String(body.job_id ?? body.tool_id);
}

function captureWebhooks(): { url: string; event: string | null }[] {
  const outbound: { url: string; event: string | null }[] = [];
  vi.spyOn(globalThis, 'fetch').mockImplementation((input: RequestInfo | URL, init?: RequestInit) => {
    outbound.push({
      url: typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url,
      event: new Headers(init?.headers).get('X-MereRunRelay-Event'),
    });
    return Promise.resolve(new Response('ok', { status: 200 }));
  });
  return outbound;
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe('a take that starts from a picture still being made', () => {
  it('waits for the picture, then runs with it as its first frame', async () => {
    const userId = newUserId('waits');
    const agent = await connectAgent(userId, FILM_MODELS);
    try {
      const pictureId = await submittedId(await submitJob(agent.relay, userId, PICTURE));
      expect(await waitForWebSocketJson<JsonRecord>(agent.ws)).toMatchObject({ job_id: pictureId });
      const takeId = await submittedId(await submitJob(agent.relay, userId, { ...TAKE, input_image_job_id: pictureId }));

      const url = relayAssetUrl(userId, `${pictureId}.png`);
      agent.ws.send(JSON.stringify({ type: 'result', job_id: pictureId, success: true, image_url: url, seed: 1, generation_time_ms: 5 }));
      const message = await waitForWebSocketJson<{ job_id: string; request: JsonRecord }>(agent.ws);
      expect(message.job_id).toBe(takeId);
      expect(message.request).toMatchObject({ kind: 'video', input_image_url: url });
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('is never sent to an idle node before its picture exists', async () => {
    const userId = newUserId('not-early');
    const painter = await connectAgent(userId, capabilitiesWithModels(['image-test']), { deviceId: 'painter' });
    const filmer = await connectAgent(userId, capabilitiesWithModels(['video-test']), { deviceId: 'filmer' });
    try {
      const pictureId = await submittedId(await submitJob(painter.relay, userId, PICTURE));
      await waitForWebSocketJson(painter.ws);
      const take = await readJson<JsonRecord>(await submitJob(painter.relay, userId, { ...TAKE, input_image_job_id: pictureId }));
      expect(take.status).toBe('queued');
      await expect(waitForWebSocketJson(filmer.ws)).rejects.toThrow();
    } finally {
      closeWebSocket(painter.ws);
      closeWebSocket(filmer.ws);
    }
  });

  it('fails with the reason when its picture fails, and tells the client', async () => {
    const userId = newUserId('picture-fails');
    const agent = await connectAgent(userId, FILM_MODELS);
    const outbound = captureWebhooks();
    try {
      const pictureId = await submittedId(await submitJob(agent.relay, userId, PICTURE));
      await waitForWebSocketJson(agent.ws);
      const takeId = await submittedId(await submitJob(agent.relay, userId, {
        ...TAKE, input_image_job_id: pictureId, webhook_url: 'https://hooks.example/take',
      }));
      agent.ws.send(JSON.stringify({ type: 'result', job_id: pictureId, success: false, error: 'out of disk' }));
      await vi.waitFor(async () => {
        const stored = await runInDurableObject(agent.relay, (_instance, state) => state.storage.get<Job>(`job:${takeId}`));
        expect(stored).toMatchObject({ status: 'failed', error: PICTURE_NOT_MADE_ERROR });
      });
      await vi.waitFor(() => {
        expect(outbound).toContainEqual({ url: 'https://hooks.example/take', event: 'job.failed' });
      });
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('starts at once when its picture is already made', async () => {
    const userId = newUserId('picture-made');
    const agent = await connectAgent(userId, FILM_MODELS);
    try {
      const pictureId = await submittedId(await submitJob(agent.relay, userId, PICTURE));
      await waitForWebSocketJson(agent.ws);
      const url = relayAssetUrl(userId, 'made.png');
      agent.ws.send(JSON.stringify({ type: 'result', job_id: pictureId, success: true, image_url: url }));
      await vi.waitFor(async () => {
        const stored = await runInDurableObject(agent.relay, (_instance, state) => state.storage.get<Job>(`job:${pictureId}`));
        expect(stored?.status).toBe('complete');
      });
      const response = await readJson<JsonRecord>(await submitJob(agent.relay, userId, { ...TAKE, input_image_job_id: pictureId }));
      expect(response.status).toBe('assigned');
      expect(await waitForWebSocketJson<JsonRecord>(agent.ws)).toMatchObject({ type: 'job', job_id: response.job_id, request: { input_image_url: url } });
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('does not hold up other work while a slow client is told', async () => {
    const userId = newUserId('slow-client');
    const agent = await connectAgent(userId, FILM_MODELS);
    vi.spyOn(globalThis, 'fetch').mockImplementation(() => new Promise<Response>(() => undefined));
    try {
      const pictureId = await submittedId(await submitJob(agent.relay, userId, PICTURE));
      await waitForWebSocketJson(agent.ws);
      for (let take = 0; take < 3; take += 1) {
        await submittedId(await submitJob(agent.relay, userId, { ...TAKE, input_image_job_id: pictureId, webhook_url: 'https://hooks.example/slow' }));
      }
      const next = await submittedId(await submitJob(agent.relay, userId, PICTURE));
      agent.ws.send(JSON.stringify({ type: 'result', job_id: pictureId, success: false, error: 'out of disk' }));
      expect(await waitForWebSocketJson<JsonRecord>(agent.ws)).toMatchObject({ type: 'job', job_id: next });
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('waits when the picture it was given is blank', async () => {
    const userId = newUserId('blank');
    const agent = await connectAgent(userId, FILM_MODELS);
    try {
      const pictureId = await submittedId(await submitJob(agent.relay, userId, PICTURE));
      await waitForWebSocketJson(agent.ws);
      const takeId = await submittedId(await submitJob(agent.relay, userId, { ...TAKE, input_image_job_id: pictureId, input_image_url: ' ', input_image_data: ' ' }));
      const url = relayAssetUrl(userId, `${pictureId}.png`);
      agent.ws.send(JSON.stringify({ type: 'result', job_id: pictureId, success: true, image_url: url, seed: 1, generation_time_ms: 5 }));
      expect(await waitForWebSocketJson<JsonRecord>(agent.ws)).toMatchObject({ job_id: takeId, request: { input_image_url: url } });
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('fails with everything else that waits down the line, in whatever order they are looked at', async () => {
    const userId = newUserId('chain');
    const agent = await connectAgent(userId, FILM_MODELS);
    try {
      const pictureId = await submittedId(await submitJob(agent.relay, userId, PICTURE));
      await waitForWebSocketJson(agent.ws);
      const second = await submittedId(await submitJob(agent.relay, userId, { ...PICTURE, input_image_job_id: pictureId }));
      const take = await submittedId(await submitJob(agent.relay, userId, { ...TAKE, input_image_job_id: second }));
      const [middle, last] = await runInDurableObject(agent.relay, async (instance, state) => {
        const relay = instance as unknown as ColdRelay;
        const waiting = relay.jobs.get(take) as Job;
        // The take is looked at before the picture it waits for.
        relay.jobs.delete(take);
        const others = [...relay.jobs];
        relay.jobs.clear();
        for (const [id, job] of [[take, waiting] as const, ...others]) relay.jobs.set(id, job);
        const picture = relay.jobs.get(pictureId) as Job;
        await state.storage.put(`job:${pictureId}`, { ...picture, status: 'cancelled' });
        relay.jobs.delete(pictureId);
        await relay.alarm();
        return [await state.storage.get<Job>(`job:${second}`), await state.storage.get<Job>(`job:${take}`)];
      });
      expect([middle?.status, last?.status]).toEqual(['failed', 'failed']);
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('still finds its picture after a cold start', async () => {
    const userId = newUserId('cold');
    const agent = await connectAgent(userId, FILM_MODELS);
    try {
      const pictureId = await submittedId(await submitJob(agent.relay, userId, PICTURE));
      await waitForWebSocketJson(agent.ws);
      const takeId = await submittedId(await submitJob(agent.relay, userId, { ...TAKE, input_image_job_id: pictureId }));
      await runInDurableObject(agent.relay, (instance) => { goCold(instance); });
      const url = relayAssetUrl(userId, `${pictureId}.png`);
      agent.ws.send(JSON.stringify({ type: 'result', job_id: pictureId, success: true, image_url: url, seed: 1, generation_time_ms: 5 }));
      const message = await waitForWebSocketJson<{ job_id: string; request: JsonRecord }>(agent.ws);
      expect(message).toMatchObject({ job_id: takeId, request: { input_image_url: url } });
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('refuses a picture that is not this account’s, not a picture, or already failed', async () => {
    const userId = newUserId('refuses');
    const agent = await connectAgent(userId, FILM_MODELS);
    try {
      const unknown = await submitJob(agent.relay, userId, { ...TAKE, input_image_job_id: 'job_00000000-000' });
      expect(unknown.status).toBe(409);
      expect(await readJson<JsonRecord>(unknown)).toMatchObject({ code: 'PICTURE_JOB_NOT_FOUND' });

      const movieId = await submittedId(await submitJob(agent.relay, userId, TAKE));
      await waitForWebSocketJson(agent.ws);
      const fromMovie = await submitJob(agent.relay, userId, { ...TAKE, input_image_job_id: movieId });
      expect(await readJson<JsonRecord>(fromMovie)).toMatchObject({ code: 'PICTURE_JOB_NOT_FOUND' });

      const directId = await submittedId(await submitJob(agent.relay, userId, { ...PICTURE, direct_image: true }));
      const fromDirect = await submitJob(agent.relay, userId, { ...TAKE, input_image_job_id: directId });
      expect(await readJson<JsonRecord>(fromDirect)).toMatchObject({ code: 'PICTURE_JOB_NOT_FOUND' });
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('refuses two start pictures at once', async () => {
    const userId = newUserId('two-starts');
    const agent = await connectAgent(userId, FILM_MODELS);
    try {
      const response = await submitJob(agent.relay, userId, {
        ...TAKE, input_image_job_id: 'job_00000000-000', input_image_url: 'https://example.com/a.png',
      });
      expect(response.status).toBe(400);
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('says so in the status, so a client never relies on an older relay', async () => {
    const userId = newUserId('status');
    const status = await getRelay(userId).fetch(new Request('https://relay/internal/status', { headers: { 'X-User-Id': userId } }));
    expect(await readJson<JsonRecord>(status)).toMatchObject({ job_dependencies: 1 });
  });
});

describe('a long background run', () => {
  it('lets a single request go next instead of making it wait for the whole run', async () => {
    const userId = newUserId('turns');
    const agent = await connectAgent(userId, FILM_MODELS);
    try {
      const running = await submittedId(await submitJob(agent.relay, userId, PICTURE));
      await waitForWebSocketJson(agent.ws);
      for (let index = 0; index < 4; index += 1) await submitJob(agent.relay, userId, { ...PICTURE, prompt: `later ${String(index)}` });
      const asked = await submittedId(await submitJob(agent.relay, userId, { prompt: 'just this one', model: 'image-test' }));

      const order: string[] = [];
      let current = running;
      for (let index = 0; index < 2; index += 1) {
        agent.ws.send(JSON.stringify({
          type: 'result', job_id: current, success: true, image_url: relayAssetUrl(userId, `${current}.png`), seed: 1, generation_time_ms: 5,
        }));
        current = (await waitForWebSocketJson<{ job_id: string }>(agent.ws)).job_id;
        order.push(current);
      }
      // It goes within the next two turns, ahead of at least three older pictures.
      expect(order).toContain(asked);
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('is also passed by a single request behind one that waits for a busy node', async () => {
    const userId = newUserId('blocked-turn');
    const painter = await connectAgent(userId, capabilitiesWithModels(['image-test']), { deviceId: 'painter' });
    const filmer = await connectAgent(userId, capabilitiesWithModels(['video-test']), { deviceId: 'filmer' });
    try {
      const film = { prompt: 'a take', model: 'video-test', kind: 'video' } as const;
      await submitJob(painter.relay, userId, film);
      await waitForWebSocketJson(filmer.ws);
      let current = await submittedId(await submitJob(painter.relay, userId, PICTURE));
      await waitForWebSocketJson(painter.ws);
      await submitJob(painter.relay, userId, film);
      for (let index = 0; index < 4; index += 1) await submitJob(painter.relay, userId, { ...PICTURE, prompt: `later ${String(index)}` });
      const asked = await submittedId(await submitJob(painter.relay, userId, { prompt: 'just this one', model: 'image-test' }));
      const order: string[] = [];
      for (let index = 0; index < 2; index += 1) {
        painter.ws.send(JSON.stringify({
          type: 'result', job_id: current, success: true, image_url: relayAssetUrl(userId, `${current}.png`), seed: 1, generation_time_ms: 5,
        }));
        current = (await waitForWebSocketJson<{ job_id: string }>(painter.ws)).job_id;
        order.push(current);
      }
      expect(order).toContain(asked);
    } finally {
      closeWebSocket(painter.ws);
      closeWebSocket(filmer.ws);
    }
  });
});

describe('tool work', () => {
  const FILM_TOOL = capabilitiesWithPlugin({ name: 'mere-run-film', commands: ['retake_moment'] });
  const REQUEST = { plugin: 'mere-run-film', command: 'retake_moment', inputs: {} };

  it('is still dispatched after a cold start', async () => {
    const userId = newUserId('tool-cold');
    const agent = await connectAgent(userId, FILM_TOOL);
    try {
      const first = await submittedId(await submitTool(agent.relay, userId, REQUEST));
      await waitForWebSocketJson(agent.ws);
      const waiting = await submittedId(await submitTool(agent.relay, userId, REQUEST));
      const indexed = await runInDurableObject(agent.relay, async (instance, state) => {
        goCold(instance);
        return state.storage.get(`${OPEN_TOOL_PREFIX}${waiting}`);
      });
      expect(indexed).toBe(true);
      agent.ws.send(JSON.stringify({ type: 'tool_result', tool_id: first, artifacts: [] }));
      expect(await waitForWebSocketJson<JsonRecord>(agent.ws)).toMatchObject({ type: 'tool_request', tool_id: waiting });
      const open = await runInDurableObject(agent.relay, (_instance, state) => state.storage.get(`${OPEN_TOOL_PREFIX}${first}`));
      expect(open).toBeUndefined();
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('ignores a late report, and leaves the node with the work it has now', async () => {
    const userId = newUserId('tool-late');
    const agent = await connectAgent(userId, FILM_TOOL);
    const outbound = captureWebhooks();
    try {
      const first = await submittedId(await submitTool(agent.relay, userId, { ...REQUEST, webhook_url: 'https://hooks.example/first' }));
      await waitForWebSocketJson(agent.ws);
      const second = await submittedId(await submitTool(agent.relay, userId, { ...REQUEST, webhook_url: 'https://hooks.example/second' }));
      await agent.relay.fetch(`https://relay/internal/tool/${first}`, { method: 'DELETE', headers: { 'X-User-Id': userId } });
      expect(await waitForWebSocketJson<JsonRecord>(agent.ws)).toMatchObject({ type: 'tool_cancel', tool_id: first });
      expect(await waitForWebSocketJson<JsonRecord>(agent.ws)).toMatchObject({ type: 'tool_request', tool_id: second });
      // The first tool had already finished when it was cancelled.
      agent.ws.send(JSON.stringify({ type: 'tool_result', tool_id: first, artifacts: [] }));
      agent.ws.send(JSON.stringify({ type: 'tool_progress', tool_id: second, step: 1, total_steps: 2 }));
      await vi.waitFor(async () => {
        const stored = await runInDurableObject(agent.relay, (_instance, state) => state.storage.get<Tool>(`tool:${second}`));
        expect(stored?.progress?.step).toBe(1);
      });
      const [one, two] = await runInDurableObject(agent.relay, async (instance, state) => {
        await (instance as unknown as ColdRelay).alarm();
        return [await state.storage.get<Tool>(`tool:${first}`), await state.storage.get<Tool>(`tool:${second}`)];
      });
      expect([one?.status, two?.status]).toEqual(['cancelled', 'processing']);
      // Another test's webhook can still be on its way, so only this test's own count.
      const own = outbound.filter((hook) => /\/(first|second)$/.test(hook.url));
      expect(own).toEqual([{ url: 'https://hooks.example/first', event: 'tool.cancelled' }]);
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('fails and says so when its result is too large to keep', async () => {
    const userId = newUserId('tool-large');
    const agent = await connectAgent(userId, FILM_TOOL);
    const outbound = captureWebhooks();
    try {
      const toolId = await submittedId(await submitTool(agent.relay, userId, { ...REQUEST, webhook_url: 'https://hooks.example/large' }));
      await waitForWebSocketJson(agent.ws);
      agent.ws.send(JSON.stringify({ type: 'tool_result', tool_id: toolId, artifacts: [], summary: { words: 'x'.repeat(OVER_STORAGE_LIMIT) } }));
      await vi.waitFor(() => {
        expect(outbound).toContainEqual({ url: 'https://hooks.example/large', event: 'tool.failed' });
      }, 5000);
      const stored = await runInDurableObject(agent.relay, (_instance, state) => state.storage.get<Tool>(`tool:${toolId}`));
      expect(stored).toMatchObject({ status: 'failed', error: TOOL_RESULT_TOO_LARGE_ERROR, result: null });
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('keeps the result of a node that had gone quiet when nobody was told it failed', async () => {
    const userId = newUserId('tool-quiet');
    const agent = await connectAgent(userId, FILM_TOOL);
    try {
      const statusOf = (toolId: string): Promise<string | undefined> =>
        runInDurableObject(agent.relay, async (_instance, state) => (await state.storage.get<Tool>(`tool:${toolId}`))?.status);
      const giveUp = (toolId: string): Promise<void> => runInDurableObject(agent.relay, async (_instance, state) => {
        const tool = await state.storage.get<Tool>(`tool:${toolId}`);
        await state.storage.put(`tool:${toolId}`, { ...tool, status: 'failed', error: 'Agent became unresponsive' });
        (_instance as unknown as ColdRelay).tools.delete(toolId);
      });
      const finish = async (toolId: string): Promise<string | undefined> => {
        agent.ws.send(JSON.stringify({ type: 'tool_result', tool_id: toolId, artifacts: [] }));
        // The node is given its next work once the report was dealt with.
        const next = await submittedId(await submitTool(agent.relay, userId, REQUEST));
        expect(await waitForWebSocketJson<JsonRecord>(agent.ws)).toMatchObject({ type: 'tool_request', tool_id: next });
        agent.ws.send(JSON.stringify({ type: 'tool_result', tool_id: next, artifacts: [] }));
        await vi.waitFor(async () => { expect(await statusOf(next)).toBe('complete'); });
        return statusOf(toolId);
      };
      const asks = await submittedId(await submitTool(agent.relay, userId, REQUEST));
      await waitForWebSocketJson(agent.ws);
      await giveUp(asks);
      expect(await finish(asks)).toBe('complete');
      captureWebhooks();
      const told = await submittedId(await submitTool(agent.relay, userId, { ...REQUEST, webhook_url: 'https://hooks.example/told' }));
      await waitForWebSocketJson(agent.ws);
      await giveUp(told);
      expect(await finish(told)).toBe('failed');
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('refuses a request too large to keep, and leaves nothing of it behind', async () => {
    const userId = newUserId('tool-huge');
    const agent = await connectAgent(userId, FILM_TOOL);
    try {
      const refused = await submitTool(agent.relay, userId, { ...REQUEST, inputs: { words: 'x'.repeat(OVER_STORAGE_LIMIT) } });
      expect(refused.status).toBe(413);
      expect(await readJson<JsonRecord>(refused)).toMatchObject({ error: TOOL_REQUEST_TOO_LARGE_ERROR });
      const held = await runInDurableObject(agent.relay, (instance) => (instance as unknown as ColdRelay).tools.size);
      expect(held).toBe(0);
      const next = await submittedId(await submitTool(agent.relay, userId, REQUEST));
      expect(await waitForWebSocketJson<JsonRecord>(agent.ws)).toMatchObject({ type: 'tool_request', tool_id: next });
    } finally {
      closeWebSocket(agent.ws);
    }
  });

  it('keeps the tries a webhook has left for when they are due', async () => {
    const userId = newUserId('tool-tries');
    const agent = await connectAgent(userId, FILM_TOOL, { deviceId: 'same' });
    const tries: string[] = [];
    let away = true;
    vi.spyOn(globalThis, 'fetch').mockImplementation((input) => {
      tries.push(input instanceof Request ? input.url : String(input));
      return Promise.resolve(new Response(null, { status: away ? 503 : 200 }));
    });
    const toolId = await submittedId(await submitTool(agent.relay, userId, { ...REQUEST, webhook_url: 'https://hooks.example/away' }));
    await waitForWebSocketJson(agent.ws);
    const again = await connectAgent(userId, FILM_TOOL, { deviceId: 'same' });
    try {
      const key = `webhook:tool:${toolId}`;
      const seen = await runInDurableObject(again.relay, async (instance, state) => {
        type Waiting = { attempts: number; next_attempt_at: number };
        const relay = instance as unknown as ColdRelay;
        const waiting = (await state.storage.get<Waiting>(key))!;
        const triesDuring = async (due: number, alarms: number): Promise<number> => {
          await state.storage.put(key, { ...waiting, attempts: 1, next_attempt_at: due });
          const before = tries.length;
          for (let alarm = 0; alarm < alarms; alarm += 1) await relay.alarm();
          return tries.length - before;
        };
        // Alarms that ring for other webhooks do not use up this one's tries.
        const early = await triesDuring(Date.now() + 60_000, 6);
        away = false;
        const due = await triesDuring(Date.now() - 1, 1);
        return { early, due, left: await state.storage.get(key) ?? null };
      });
      expect(seen).toEqual({ early: 0, due: 1, left: null });
    } finally {
      closeWebSocket(again.ws);
    }
  });

  it('does not hold up a node that signs in again while a slow client is told', async () => {
    const userId = newUserId('tool-slow-client');
    const agent = await connectAgent(userId, FILM_TOOL, { deviceId: 'same' });
    vi.spyOn(globalThis, 'fetch').mockImplementation(() => new Promise<Response>(() => undefined));
    const toolId = await submittedId(await submitTool(agent.relay, userId, { ...REQUEST, webhook_url: 'https://hooks.example/slow' }));
    await waitForWebSocketJson(agent.ws);
    const again = await connectAgent(userId, FILM_TOOL, { deviceId: 'same' });
    try {
      const next = await submittedId(await submitTool(again.relay, userId, REQUEST));
      expect(await waitForWebSocketJson<JsonRecord>(again.ws)).toMatchObject({ type: 'tool_request', tool_id: next });
      const stored = await runInDurableObject(again.relay, (_instance, state) => state.storage.get<Tool>(`tool:${toolId}`));
      expect(stored?.status).toBe('failed');
    } finally {
      closeWebSocket(again.ws);
    }
  });

  it('fails and tells the client when its node is no longer running it', async () => {
    const userId = newUserId('tool-orphan');
    const agent = await connectAgent(userId, FILM_TOOL);
    const outbound = captureWebhooks();
    try {
      const toolId = await submittedId(await submitTool(agent.relay, userId, { ...REQUEST, webhook_url: 'https://hooks.example/tool' }));
      await waitForWebSocketJson(agent.ws);
      const stored = await runInDurableObject(agent.relay, async (instance, state) => {
        for (const ws of state.getWebSockets()) {
          const attachment = ws.deserializeAttachment() as { info?: AgentInfo } | null;
          if (attachment?.info) ws.serializeAttachment({ ...attachment, info: { ...attachment.info, status: 'online', current_job_id: null } });
        }
        goCold(instance);
        await (instance as unknown as ColdRelay).alarm();
        return state.storage.get<Tool>(`tool:${toolId}`);
      });
      expect(stored).toMatchObject({ status: 'failed', error: 'Agent is no longer running this job' });
      await vi.waitFor(() => {
        expect(outbound).toContainEqual({ url: 'https://hooks.example/tool', event: 'tool.failed' });
      });
    } finally {
      closeWebSocket(agent.ws);
    }
  });
});
