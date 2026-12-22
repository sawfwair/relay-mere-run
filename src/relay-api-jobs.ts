import {
  generateUploadUrl,
  storeJobOutput,
  deleteImage,
} from './r2';
import type { RelayContext } from './relay-context';
import type {
  Job,
  JobRequest,
  SubmitJobRequest,
  SubmitJobResponse,
  JobStatusResponse,
} from './types';
import { cancelWork } from './relay-lifecycle';
import {
  assignJobToAgent,
  hasCapableAgentForJob,
  getQueuePosition,
} from './relay-queue';
import { buildCancelResponse, finishSubmission } from './relay-api-common';
import { getFleetSettings } from './relay-fleet';
import { pictureJobError, takeFinishedPicture } from './relay-job-dependencies';

function inferJobKind(request: SubmitJobRequest): 'image' | 'music' | 'video' | 'speech' {
  if (request.kind) return request.kind;
  const model = request.model?.trim().toLowerCase() ?? '';
  if (model === 'ltxvideo' || model.startsWith('video-')) return 'video';
  if (model.startsWith('music-')) return 'music';
  if (model.startsWith('speech-tts-')) return 'speech';
  return 'image';
}

/** Music and speech models plan their own steps (YuE2 runs 32); 0 asks the node for the model default. */
function defaultSteps(kind: ReturnType<typeof inferJobKind>): number {
  return kind === 'music' || kind === 'speech' ? 0 : 4;
}

function canUseRequiredDevice(ctx: RelayContext, deviceId: string | undefined, userId: string): boolean {
  if (!deviceId) return true;
  if (!userId || userId !== ctx.userId) return false;
  return Array.from(ctx.getConnectedAgents().values()).some((agent) => agent.info.device_id === deviceId);
}

function hasExplicitVideoControls(request: SubmitJobRequest): boolean {
  return inferJobKind(request) === 'video' && (request.steps !== undefined || request.preflight_required !== undefined || request.max_oom_retries !== undefined);
}

/** Why a job cannot be accepted, or null when it can. */
async function submissionRefusal(ctx: RelayContext, request: SubmitJobRequest, userId: string): Promise<Response | null> {
  if (!canUseRequiredDevice(ctx, request.required_device_id, userId)) {
    return Response.json({ error: 'Selected node is not connected to your fleet', code: 'TARGET_NODE_UNAVAILABLE' }, { status: 403 });
  }
  if (request.end_image_url && inferJobKind(request) !== 'video') {
    return Response.json({ error: 'end_image_url is only supported for video jobs' }, { status: 400 });
  }
  const pictureError = await pictureJobError(ctx, request.input_image_job_id, userId);
  return pictureError ? Response.json(pictureError, { status: 409 }) : null;
}

export async function handleSubmitJob(
  ctx: RelayContext,
  request: SubmitJobRequest & { client_id: string; relay_origin?: string },
  userId: string
): Promise<Response> {
  const refusal = await submissionRefusal(ctx, request, userId);
  if (refusal) return refusal;
  const jobId = `job_${crypto.randomUUID().slice(0, 12)}`;
  const origin = request.relay_origin || 'https://relay.mere.run';
  const uploadUrl = generateUploadUrl(origin, userId, jobId);
  const kind = inferJobKind(request);
  const fleetSettings = await getFleetSettings(ctx);

  const jobRequest: JobRequest = {
    video_controls_version: hasExplicitVideoControls(request) ? 1 : undefined,
    preflight_required: request.preflight_required,
    max_oom_retries: request.max_oom_retries,
    kind,
    prompt: request.prompt,
    negative_prompt: request.negative_prompt ?? null,
    width: request.width ?? (kind === 'video' ? 768 : 1024),
    height: request.height ?? (kind === 'video' ? 512 : 1024),
    steps: request.steps ?? defaultSteps(kind),
    seed: request.seed ?? null,
    input_image_url: request.input_image_url ?? null,
    input_image_data: request.input_image_data ?? null,
    input_image_job_id: request.input_image_job_id,
    background: request.background,
    input_strength: request.input_strength ?? null,
    reference_image_urls: request.reference_image_urls ?? null,
    model: request.model?.trim(),
    variant: request.variant,
    guidance_scale: request.guidance_scale,
    shift: request.shift,
    adapter_selections: request.adapter_selections,
    continuity: request.continuity,
    keyframes: request.keyframes,
    duration_seconds: request.duration_seconds,
    fps: request.fps,
    num_frames: request.num_frames,
    lyrics: request.lyrics,
    instrumental: request.instrumental,
    voice: request.voice,
    ref_audio_url: request.ref_audio_url,
    ref_text: request.ref_text,
    temperature: request.temperature,
    language: request.language,
    input_audio_url: request.input_audio_url,
    audio_start_seconds: request.audio_start_seconds,
    audio_end_seconds: request.audio_end_seconds,
    end_image_url: request.end_image_url,
    end_image_strength: request.end_image_strength,
  };

  const job: Job = {
    job_id: jobId,
    required_device_id: request.required_device_id,
    user_id: userId,
    client_id: request.client_id,
    agent_id: null,
    status: 'queued',
    request: jobRequest,
    progress: null,
    result: null,
    error: null,
    created_at: new Date().toISOString(),
    assigned_at: null,
    started_at: null,
    completed_at: null,
    upload_url: uploadUrl,
    direct_image: request.direct_image ?? false,
    webhook_url: request.webhook_url ?? null,
    webhook_sent: false,
    attempts: 0,
    max_attempts: fleetSettings.retry_limit + 1,
    lease_id: null,
    lease_aware: false,
  };

  await ctx.saveJob(job);

  return finishSubmission<SubmitJobResponse>({
    ctx,
    storageKey: `job:${jobId}`,
    removeFromMemory: () => {
      ctx.jobs.delete(jobId);
    },
    assign: async () => {
      await takeFinishedPicture(ctx, job);
      return assignJobToAgent(ctx, job, request.agent_id);
    },
    hasCapableAgent: () => hasCapableAgentForJob(ctx, job),
    getQueuePosition: () => getQueuePosition(ctx, jobId),
    buildAssignedResponse: () => ({
      job_id: jobId,
      status: 'assigned',
      agent_id: job.agent_id!,
      estimated_time_ms: 25000,
    }),
    buildQueuedResponse: (position) => ({
      job_id: jobId,
      status: 'queued',
      position,
      estimated_time_ms: 25000 * (position + 1),
    }),
  });
}

export async function handleGetJob(ctx: RelayContext, jobId: string): Promise<Response> {
  const job = await ctx.getJob(jobId);
  if (!job) {
    return Response.json({ error: 'Job not found' }, { status: 404 });
  }

  const response: JobStatusResponse = {
    required_device_id: job.required_device_id,
    job_id: job.job_id,
    user_id: job.user_id,
    client_id: job.client_id,
    agent_id: job.agent_id,
    status: job.status,
    request: job.request,
    progress: job.progress,
    result: job.result,
    error: job.error,
    created_at: job.created_at,
    assigned_at: job.assigned_at,
    started_at: job.started_at,
    completed_at: job.completed_at,
    direct_image: job.direct_image,
  };

  return Response.json(response);
}

export async function handleCancelJob(ctx: RelayContext, jobId: string): Promise<Response> {
  const job = await ctx.getJob(jobId);
  if (!job) {
    return Response.json({ error: 'Job not found' }, { status: 404 });
  }

  const outcome = await cancelWork({
    ctx,
    work: job,
    workId: job.job_id,
    map: ctx.jobs,
    persist: async (currentJob) => {
      await ctx.storage.put(`job:${currentJob.job_id}`, ctx.prepareJobForStorage(currentJob));
    },
    cancelMessage: { type: 'cancel', job_id: jobId },
    cancelLogLabel: `Failed to send job cancel for ${jobId}:`,
    afterPersist: async () => {
      await ctx.scheduleJobWebhookIfNeeded(job);
    },
    logMessage: `Job ${job.job_id} cancelled`,
  });

  return buildCancelResponse<{ cancelled: boolean }>(outcome, 'Job already completed');
}

export async function handleImageUpload(
  ctx: RelayContext,
  jobId: string,
  request: Request
): Promise<Response> {
  const job = await ctx.getJob(jobId);
  if (!job) {
    return Response.json({ error: 'Job not found or already completed' }, { status: 404 });
  }

  if (!job.user_id) {
    return Response.json({ error: 'Missing user ID in job' }, { status: 400 });
  }

  const outputData = await request.arrayBuffer();
  if (outputData.byteLength === 0) {
    return Response.json({ error: 'Empty output data' }, { status: 400 });
  }

  const contentType = request.headers.get('Content-Type') || 'image/png';
  const mediaUrl = await storeJobOutput(ctx.env, job.user_id, jobId, outputData, contentType);
  return Response.json({
    image_url: mediaUrl,
    media_url: mediaUrl,
    content_type: contentType,
  });
}

export async function handleDeleteJobImage(ctx: RelayContext, jobId: string): Promise<Response> {
  const job = await ctx.getJob(jobId);
  if (!job) {
    return Response.json({ error: 'Job not found' }, { status: 404 });
  }

  await deleteImage(ctx.env, job.user_id, jobId);
  return Response.json({ deleted: true });
}
