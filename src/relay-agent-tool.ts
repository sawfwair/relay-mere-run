import type {
  Tool,
  ToolErrorMessage,
  ToolProgressMessage,
  ToolResultMessage,
} from './types';
import type { RelayContext } from './relay-context';
import {
  finishTerminalWork,
  forwardMessageToOwnerIfNeeded,
  releaseAgent,
} from './relay-lifecycle';
import { durationMs, recordNodePerformance } from './relay-fleet';
import { isAccountAssetUrl, NOT_RELAY_ASSET_ERROR } from './r2';

const TERMINAL_WORK_RETAIN_MS = 60_000;
export const TOOL_RESULT_TOO_LARGE_ERROR = 'The result was too large for Relay to keep.';

/**
 * A node can still report work that was cancelled or given up on meanwhile. The
 * client has been told, so that stands. The node is freed only if it was given
 * nothing else since. A client that asks instead of being told loses nothing when
 * a node that had gone quiet did the work after all, so that result is kept.
 */
async function isSettled(ctx: RelayContext, tool: Tool, isResult = false): Promise<boolean> {
  if (tool.status === 'processing') return false;
  if (isResult && tool.status === 'failed' && !tool.webhook_url) return false;
  console.warn(`Ignoring a late report for tool ${tool.tool_id}, which is ${tool.status}`);
  releaseAgent(ctx, tool.agent_id, tool.tool_id);
  await ctx.assignQueuedWork();
  return true;
}

/** Storage refuses a record over its limit. Without this the tool would stay unfinished and its client unanswered. */
async function saveResult(ctx: RelayContext, tool: Tool): Promise<void> {
  try {
    await ctx.saveTool(tool);
  } catch (error) {
    console.error(`Could not save the result of tool ${tool.tool_id}:`, error);
    tool.status = 'failed';
    tool.result = null;
    tool.error = TOOL_RESULT_TOO_LARGE_ERROR;
    await ctx.saveTool(tool);
  }
}

export async function handleToolProgress(
  ctx: RelayContext,
  msg: ToolProgressMessage
): Promise<void> {
  const tool = await ctx.getTool(msg.tool_id);
  if (!tool) {
    console.warn(`Progress for unknown tool job: ${msg.tool_id}`);
    return;
  }

  tool.progress = {
    step: msg.step,
    total_steps: msg.total_steps,
    message: msg.message,
  };
  await ctx.saveTool(tool);
}

export async function handleToolResult(
  ctx: RelayContext,
  msg: ToolResultMessage
): Promise<void> {
  const tool = await ctx.getTool(msg.tool_id);
  if (!tool) {
    await forwardMessageToOwnerIfNeeded(
      ctx,
      msg.owner_user_id,
      '/internal/tool-result',
      msg,
      `Result for unknown tool job: ${msg.tool_id}`
    );
    return;
  }

  if (await isSettled(ctx, tool, true)) return;

  // Each artifact URL must be the stored object the relay returned from upload.
  const foreignArtifact = (msg.artifacts ?? []).find(
    (artifact) => Boolean(artifact.url) && !isAccountAssetUrl(ctx.env, tool.user_id, artifact.url as string)
  );
  if (foreignArtifact) {
    console.warn(`Rejecting result for tool ${msg.tool_id}: artifact ${foreignArtifact.name} is not a relay asset of the tool owner`);
    await handleToolError(ctx, { type: 'tool_error', tool_id: msg.tool_id, owner_user_id: msg.owner_user_id, error: NOT_RELAY_ASSET_ERROR });
    return;
  }

  const completedAt = new Date().toISOString();
  tool.status = 'complete';
  tool.result = {
    artifacts: msg.artifacts ?? [],
    run_manifest: msg.run_manifest,
    summary: msg.summary,
  };
	tool.error = null;
	tool.completed_at = completedAt;
	await recordNodePerformance(
		ctx,
		tool.agent_id,
		`${tool.request.plugin}:${tool.request.command}`,
		true,
		durationMs(tool.started_at, tool.completed_at) ?? undefined
	);

  await finishTerminalWork({
    ctx,
    work: tool,
    workId: tool.tool_id,
    agentId: tool.agent_id,
    map: ctx.tools,
    persist: (currentTool) => saveResult(ctx, currentTool),
    retainInMemoryMs: TERMINAL_WORK_RETAIN_MS,
    afterPersist: async () => {
      await ctx.scheduleToolWebhookIfNeeded(tool);
    },
    logMessage: `Tool ${tool.tool_id} completed`,
  });
}

export async function handleToolError(
  ctx: RelayContext,
  msg: ToolErrorMessage
): Promise<void> {
  const tool = await ctx.getTool(msg.tool_id);
  if (!tool) {
    await forwardMessageToOwnerIfNeeded(
      ctx,
      msg.owner_user_id,
      '/internal/tool-error',
      msg,
      `Error for unknown tool job: ${msg.tool_id}`
    );
    return;
  }

  if (await isSettled(ctx, tool)) return;

  tool.status = 'failed';
	tool.error = msg.error;
	tool.completed_at = new Date().toISOString();
	await recordNodePerformance(
		ctx,
		tool.agent_id,
		`${tool.request.plugin}:${tool.request.command}`,
		false
	);

  await finishTerminalWork({
    ctx,
    work: tool,
    workId: tool.tool_id,
    agentId: tool.agent_id,
    map: ctx.tools,
    persist: (currentTool) => ctx.saveTool(currentTool),
    retainInMemoryMs: TERMINAL_WORK_RETAIN_MS,
    afterPersist: async () => {
      await ctx.scheduleToolWebhookIfNeeded(tool);
    },
    logMessage: `Tool ${tool.tool_id} failed: ${msg.error}`,
  });
}
