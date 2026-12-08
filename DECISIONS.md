# Architectural decisions

These records capture non-obvious constraints. Change an accepted decision only
with a replacement record and protocol-level regression tests.

## ADR-001 — Account state is owned by one Durable Object

Status: accepted

Public requests authenticate at the Worker and route to a Durable Object named by
the account user id. That object is the serialization boundary for connected
nodes, queues, leases, stored work, alarms, and fleet policy. Cross-account
results are forwarded to the owner's object rather than mutating foreign state.
This keeps scheduling decisions deterministic and prevents process-local Worker
state from becoming authoritative.

## ADR-002 — Runtime data is parser-first and forward-compatible

Status: accepted

TypeScript types do not validate JSON. HTTP bodies and responses, agent
WebSocket messages, OAuth responses, graph manifests, browser responses, and
public-client responses are parsed from `unknown` through executable contracts.
Public object schemas retain unknown fields so newer senders remain compatible,
while required fields and discriminators must match. Invalid request JSON returns
an actionable 400 before queue or lifecycle mutation; malformed upstream or SDK
responses fail closed.

## ADR-003 — Lease identity protects retry and terminal state

Status: accepted

Lease-aware work may be requeued after a node disconnects. A result from an
expired lease is ignored, and cancellation remains terminal even if a node later
reports success or failure. Do not simplify this to agent-id or job-id matching:
doing so permits stale nodes to overwrite reassigned or cancelled work.

## ADR-004 — Portable graph execution is a two-phase immutable contract

Status: accepted

Graph submission validates and persists canonical documents and asset digests;
commit performs placement and execution. Workers receive byte-stable bundle
documents, verified assets, pinned provider/model requirements, and scoped upload
credentials. Fingerprints, 64-bit numeric bytes, event ordering, quota checks,
multipart verification, and cancellation/retry behavior are protocol, not
implementation detail.

## ADR-005 — Nodes are outbound-only and public uploads remain owner-scoped

Status: accepted

Nodes connect to the relay over authenticated WebSockets and receive relay upload
URLs. Upload URLs carry the owner identity and are routed back to the owning
Durable Object; local filesystem paths are never a remote input contract. This
avoids inbound node exposure and prevents an uploader's account from selecting
the persistence owner.

## ADR-006 — Verification has fast, coverage, and release tiers

Status: accepted

`verify:fast` is the canonical sub-30-second correction loop and pre-push gate.
Coverage is measured separately because instrumentation is slower; Cloudflare
Worker tests use Istanbul because the Workers runtime does not support native V8
coverage. `verify:full` adds production builds plus Swift and warning-denied Rust
checks. CI runs the same named gates rather than maintaining a divergent command
list. A green source gate does not establish that a Worker was deployed or a
desktop artifact was signed and published.

## ADR-007 — Main accepts reviewed, fully verified changes only

Status: accepted

`main` requires the Worker/web, macOS Rust/Swift, and Linux Rust/package checks,
one approving review, dismissal after new commits, resolved conversations, and
linear history. Administrators are included; force-pushes and branch deletion
remain disabled. `scripts/configure-main-protection.sh` is the canonical policy
application path so required check names stay aligned with CI. Repository-plan
or Actions-billing failures are external readiness blockers, not reasons to
weaken or simulate enforcement.

## ADR-008 — Complexity is measured and ratcheted

Status: accepted

TypeScript and TSX use classic McCabe cyclomatic complexity with Radon-style
grades: A 1–5, B 6–10, C 11–20, D 21–30, E 31–40, and F above 40. New functions
must remain at C or better. Existing D–F hotspots have explicit per-function
ceilings in `complexity-baseline.json`; improvement requires lowering or removing
the ceiling, while regression fails the fast gate. Rust uses Clippy's cognitive
complexity lint with warnings denied and a current ceiling of 45, which must be
lowered as hotspots are decomposed. Complexity is a maintainability signal, not
permission to change protocol semantics solely to improve a score.

## ADR-009 — Batch fan-out schedules complete immutable graph children

Status: accepted

The account Durable Object owns batch records and item descriptors. A bounded window
admits ordinary graph jobs and aggregates verified outputs in item order. Each graph
stays on one worker. Batch children require attempt-token-aware nodes and share
quota and fair scheduling with ordinary work. Cancellation persists before child
cleanup and remains terminal across restart. Retry reactivates failed items only
and carries an idempotent operation key. Local-custody batches require a separate
contract and are rejected by batch v1.

## Production deploys require a private Wrangler configuration

The committed `wrangler.toml` intentionally carries placeholder identifiers
(`identity.example.com`, a placeholder R2 bucket, localhost URLs) because this
is the open-source distribution. Deploying it verbatim replaces the live
Worker's environment with those placeholders and breaks relay authentication
for every paired device — this happened on 2026-08-17 and was recovered with
`wrangler rollback`. `pnpm run deploy` now runs
`scripts/check-deploy-config.mjs`, which refuses any configuration that still
contains placeholder markers; production deploys set `WRANGLER_CONFIG` to a
private, uncommitted configuration (reconstructable from the live version via
`wrangler versions view <id>`, which lists every var and binding).

## A result URL is only ever a relay-stored object of the work's owner

A node uploads its output to the relay, receives the stored object's URL, and
reports that URL in its result. The relay now accepts a URL in a job result, a
talk response, or a tool artifact only when it is under
`MERE_RUN_ASSET_BASE_URL` and inside the owner's `relay/<user id>/` key space,
with no query, fragment, or path traversal (`isAccountAssetUrl` in `src/r2.ts`).
Anything else fails the work with "Result URL was not issued by this relay."

Before this, the URL was passed through as the node sent it, so a node could
make the relay present any address to the work's owner and to their webhook
receiver as a stored result, and a receiver that downloads results would fetch
it. Inline `image_data`, `media_data`, and `audio_data` are unaffected. A node
that reports a URL from a different asset base than the relay is configured
with (for example after `MERE_RUN_ASSET_BASE_URL` changes mid-run) will have
that result rejected.

## Speech Is A Generation Job Kind, And Music Can Be Instrumental

A `speech` job (`kind: "speech"` on `POST /api/generate`) renders one line on a
node with the model it names, and comes back as `audio/wav` with
`output_kind: "speech"` through the same result, storage and webhook path as
music. The line is `prompt`; `voice`, `language`, `ref_audio_url`, `ref_text`,
`temperature` and `seed` carry the rest. The relay sends a speech job only to a
node that advertises `speech_jobs: 1` and lists the named model, or
`speech-tts` when none is named. Older nodes list speech models but reject the
job kind, which is why the flag exists.

The node passes each model what it accepts. DRAMA-3 gets a `<|speaker:0|>` tag
on the line (an existing tag is kept), the seed, and a clone reference when
one is sent; it takes no voice direction or language. Other models get the
voice direction and language as before, and the seed only where
`speech synthesize` honours it (Breeze, Phonon). The interactive talk path is
unchanged and stays on qwen3-nano.

Music jobs take `instrumental`, which the node passes as `--instrumental` when
no lyrics are sent; YuE2 needs it for a cue without vocals. Music and speech
jobs no longer default to 4 steps: they send 0, so the node leaves the model to
its own default (YuE2 runs 32).

## Open Generation Jobs Survive A Cold Relay

Generation jobs are dispatched from memory, but a deploy or hibernation starts
the Relay object empty. Every saved open job (queued, assigned, generating)
now also writes an `open-job:<id>` index entry; the first dispatch on a cold
object loads those jobs back, and drops entries for jobs that have settled.

Each dispatch also settles jobs whose node is gone, or whose connected node
reports it is running something else (it restarted or reconnected idle). These
go through the same path as a disconnect: a lease-aware job with attempts left
is queued again, anything else fails. A job that fails this way now sends its
`job.failed` webhook, so the client stops waiting on it.
