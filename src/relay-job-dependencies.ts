import type { RelayContext } from './relay-context';
import { queueJobWebhook } from './relay-webhooks';
import type { Job } from './types';

/**
 * A take can start from a picture that another job is still making. The take is
 * accepted at once and waits in the queue, so a client can hand over a whole
 * film and leave: pictures first, then the takes that begin on them.
 */
export const PICTURE_NOT_MADE_ERROR = 'The picture this starts from was not made.';

type PictureRef = Pick<Job, 'request'>;

/** True while a job names a picture job whose result it has not been given yet. */
export function waitsForPicture(job: PictureRef): boolean {
  return Boolean(job.request.input_image_job_id && !job.request.input_image_url?.trim());
}

function makesPicture(job: Job): boolean {
  const kind = job.request.kind ?? 'image';
  // A direct picture is deleted once it is delivered, so nothing could start from it.
  return kind === 'image' && !job.direct_image;
}

/** Why `pictureJobId` cannot start a new job, or null when it can. */
export async function pictureJobError(
  ctx: RelayContext,
  pictureJobId: string | undefined,
  userId: string
): Promise<{ error: string; code: string } | null> {
  if (!pictureJobId) return null;
  const picture = await ctx.getJob(pictureJobId);
  if (!picture || picture.user_id !== userId || !makesPicture(picture)) {
    return { error: 'input_image_job_id is not a picture job of this account', code: 'PICTURE_JOB_NOT_FOUND' };
  }
  if (picture.status === 'failed' || picture.status === 'cancelled' || (picture.status === 'complete' && !picture.result?.image_url)) {
    return { error: PICTURE_NOT_MADE_ERROR, code: 'PICTURE_JOB_FAILED' };
  }
  return null;
}

/** Give a new job its picture at once when that is already made, so it can start without waiting for another dispatch. */
export async function takeFinishedPicture(ctx: RelayContext, job: Job): Promise<void> {
  if (!waitsForPicture(job)) return;
  const picture = await ctx.getJob(job.request.input_image_job_id as string);
  const url = picture?.status === 'complete' ? picture.result?.image_url : undefined;
  if (!url) return;
  job.request = { ...job.request, input_image_url: url };
  await ctx.saveJob(job);
}

async function failForMissingPicture(ctx: RelayContext, job: Job): Promise<void> {
  job.status = 'failed';
  job.error = PICTURE_NOT_MADE_ERROR;
  job.completed_at = new Date().toISOString();
  await ctx.saveJob(job);
  ctx.jobs.delete(job.job_id);
  // The client is waiting on this job; tell it, or it waits forever.
  await queueJobWebhook(ctx, job);
}

/**
 * Give each waiting job the picture it asked for once that picture exists, and
 * fail the ones whose picture will never come. Runs before every dispatch, so
 * it does not wait for the clients it tells: one that answers slowly would hold
 * up everything else in the queue.
 */
export async function settlePictureDependencies(ctx: RelayContext): Promise<void> {
  // A picture can itself start from a picture. When one fails, what waits for it may have been looked at already.
  while (await failOrSupplyWaiting(ctx)) continue;
}

/** One look at every waiting job. True when one failed, which others may be waiting for. */
async function failOrSupplyWaiting(ctx: RelayContext): Promise<boolean> {
  let failed = false;
  const waiting = [...ctx.jobs.values()].filter((job) => job.status === 'queued' && waitsForPicture(job));
  for (const job of waiting) {
    const picture = await ctx.getJob(job.request.input_image_job_id as string);
    // It may have been cancelled while this looked.
    if (job.status !== 'queued') continue;
    if (picture && picture.status !== 'complete' && picture.status !== 'failed' && picture.status !== 'cancelled') continue;
    const url = picture?.status === 'complete' ? picture.result?.image_url : undefined;
    if (url) {
      job.request = { ...job.request, input_image_url: url };
      await ctx.saveJob(job);
    } else {
      await failForMissingPicture(ctx, job);
      failed = true;
    }
  }
  return failed;
}
