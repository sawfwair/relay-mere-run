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

## A Take Can Wait For The Picture It Starts From

A client can hand over a whole film in one sitting and leave: every picture,
then every take that begins on one. A job may name another job of the same
account in `input_image_job_id`. It is accepted at once and stays queued. Before
each dispatch the relay gives waiting jobs whose picture is finished its stored
URL (`settlePictureDependencies` in `src/relay-job-dependencies.ts`), and fails
the ones whose picture failed or was cancelled, with a `job.failed` webhook.

The relay does this because nothing else can: the client's credential only lives
as long as the person's own request, so there is no one to submit the take when
the picture arrives. A direct picture (`direct_image`) cannot start anything; it
is deleted once delivered.

`background: true` puts a job in its own queue, which takes turns with
everything else. A forty-shot run no longer makes one retake wait for all forty.
On its turn a queue offers everything it has until something can start, so work
that waits for a busy node or a picture does not cost the rest its turn.
Both fields are ignored by older relays, so `/api/status` reports
`job_dependencies: 1` and a client must check it before relying on either.

## Film Tools Are Built Into The Node

Redoing a moment in a take, sharpening a board, splitting it into layers, making
a sound, moving a camera through a place and performing a scene's lines are
commands of one built-in tool plugin, `mere-run-film`, beside the existing
subject-video tool. They are tool work, not generation job kinds, because they
take files in and can return several, and tools already carry both with
cancellation and upload checks.

The node lists a command only when the models it needs are installed, and always
lists the plugin itself. A client can therefore tell "install this model" from
"update this node", and the relay never sends a node work it would refuse.

`video retake` always writes a sound track. When the take it was given had none,
the node drops the new one again (`node/src-tauri/core/src/mp4_audio.rs` turns the
sound track's box into free space, which moves no other data). A camera move
runs `world serve` on loopback for that one move, with a random key passed in
the environment. The server and a small shell around it are one process group,
which is killed on every way out of the move. The shell also holds a pipe from
the node and stops the server when that closes, for when the node itself quits
or crashes.

A film request may only read files the relay delivered for it. Its inputs come
from outside, and a path written straight into them could otherwise name any
file on the computer, whose contents would then be uploaded as part of the
result. The paths are checked on the parsed request, in the one function every
tool gets its inputs from: the JSON can say the same thing in more than one
shape, and a check of the JSON missed one of them.

Layers are planned from the people in the picture (`people.rs`). Left to choose,
the layer model lifts out what stands out most: in a trial it took a phone on the
table and the far person, and left the nearest one in the background, which
turns depth inside out when the camera moves. macOS finds each person's joints,
a bigger head is taken as a nearer one, and up to three people get a layer each
in front of the place behind them. A picture without people is split in two.

## Performed Lines Come Back As One Recording And Its Cut Points

`perform_lines` speaks each scene in one go with DRAMA-3, listens to it with
Parakeet, and matches the words it heard to the script to find each line. A film
can have hundreds of lines, and the relay's record of a tool job must stay under
128 KiB, so the node returns plain 16-bit WAVs and the first and last sample of
every line. The client cuts them by counting bytes. Scenes share a file up to
about four minutes, because every file adds an entry to that record. A result
that is still too large fails the job and says so; the client would otherwise
wait for an answer that could not be saved.

The whole film is one job. That is what lets a voice stay the same: the first
clear line each person speaks becomes the reference for the parts after it.
A part in which a line cannot be found is tried once more with another seed, and
lines that are still missing are listed rather than guessed at. Speech in the
right place counts as a line only when some of its words were heard. Two kinds of
line are taken by their place alone: one or two words, which are often misheard
whole, and languages mostly written in letters the transcriber does not know.
Neither is ever used as someone's voice for later parts.

A line can be there and still be reported missing. The transcriber may write a
number another way than the script does, or not know the language, which in Latin
letters looks just like a bad performance. We tried rules that take such lines by
their place too. They also took other people's words, so a line that can be asked
for again stays the better answer.

Two mistakes are left, and neither is reported. A misheard name at the end of a line
goes to the next one when that is as short as "Mm." and unclear too. And a line in
Latin letters whose borrowed name has as many signs as the line has other words is
taken by its place.

## New Voices Are Made From A Description

DRAMA-3 picks a voice by itself when it has none to follow, and in our first film it
gave a woman in her thirties and a man of seventy nearly the same one. `cast_lines` is
`perform_lines` with a description for each new speaker. Qwen's voice design model
says one line in a voice made from those words, and DRAMA-3 follows that as it does
any other reference. It is a command of its own, so a client can tell from the
catalogue whether a node can do it.

A voice to sound like is not always followed: the same line in the same voice came out
a third to a half higher in three tries of seven. So `pitch.rs` measures how high every
line is said, and one that is more than 1.3 times away from its speaker's voice is not
taken as theirs. The scene is then performed again, three times at most, and the try
with the most lines in the right voice is kept.

## Someone In A Group Talks In A Take Of Their Own

LTX follows a recording with one face, and only when that face is large. In a group it
moves the wrong lips or none. `film_talk` therefore gives each speaker a close-up of
their own, films it with only their lines, and cuts to it while they speak. In between
the shot shows everyone, silent. Speakers are matched to heads by comparing pictures
with their descriptions.

A take that starts from a still face keeps it nearly still. We filmed one line seven
ways: with the picture as the first frame the mouth hardly moved, and asked for more it
grimaced. With no picture the lips were right and the woman was somebody else. Given the
picture halfway through, at half strength, the model kept her face and she talked. That
is what a talking take gets. It also gets a negative prompt, because a model that is told
what is said likes to write it across the picture.

The close-up is drawn, from a piece of the shot's picture and the whole of it. A piece
alone is small and soft, and looks like it. The speaker looks towards the side where the
others stand. A stranger got into two of our drawings, so each one is checked for exactly
one person and drawn again if need be, and the piece is used when that fails too.

Before this, talking heads were filmed from a piece of the picture and put back into the
silent take. It could be made to fit, and the film was still bad: small stiff faces, and
no reason for the camera to be where it was. Cutting to whoever speaks is what an editor
would do, and it is far less code.

The take of everyone starts when they are first seen, and is given the picture again each
time the shot goes back to them. It was once filmed for the whole shot. In a test the
close-ups covered the first five seconds, and by the time everyone was seen the camera had
wandered into a lamp and lost them both. One such take faded to dark in its last eight
frames, so that many more are filmed than shown. A close-up lasts until the next one, or
the end, when everyone would be seen for less than a second.

Each speaker is filmed only while they speak, with a moment before and after. In a take
as long as the shot, the model kept their lips moving while others talked. Someone who
speaks all along needs no silent take at all.

`lips.rs` checks that a mouth changes shape, with the movement of the head taken out. It
looks at each stretch of a little over a second in which the speaker is heard, because
one take talked for half of a line and then stood with its mouth open. A take whose lips
stop is filmed again with another seed, three times at most, and the one that does best is
kept. Whoever still stops, or never starts, is listed in `silent`. This says that someone
talks, and not that the lips fit the words. Nothing we measured could tell a good match
from a bad one, so that is left to whoever watches.

Faces are found with Apple's Vision framework, which is part of macOS and adds no model
with a licence of its own. The command is offered on macOS only.

People are found by their face as well as their body. In half of 69 frames of a finished
film macOS saw a face and no body, nearly always in a close-up, and in some shots of two
it missed one of them. Going by bodies alone, good drawings were thrown away and a soft
piece of the picture was filmed instead. Someone seen from behind still counts by their
body.

## A Model Can Be Known By Two Names

mere.run 1.0 lists some models under longer names, such as
`speech-asr-parakeet-tdt-0.6b-v3` for `speech-asr-parakeet`. Commands take either, but
a node that looks for the old name in the list of installed models no longer finds it,
and stops offering what needs it. The same goes for Relay when it picks a node for
separating speakers. Both names count, in both places. `cast_lines` and `film_talk` are
newer than that release, so they only know the new names.

## Tool Work Survives A Restart

Tool work now has the same open-work index and orphan check as generation jobs,
so a deploy or hibernation no longer strands a queued tool, and a tool whose
node went away sends its webhook. That webhook goes out with the next alarm: the
failure is found while a node signs in or the queue is being handed out, and a
client that answers slowly must not hold either up. An alarm rings for whichever
webhook is due, and leaves the others their tries for when they are.

Once a client has been told how a tool ended, a late report changes nothing. A
tool without a webhook can still finish after its node was given up on, because
its client only finds out by asking.

## The Node Is A Library That Apps Run

The device agent is its own crate, `node/src-tauri/core`. It knows nothing about
windows or where a sign-in is kept: a host gives it somewhere to send events and
something that returns a Relay pass. The desktop node keeps its saved sign-in
file. Animatic for Mac gives it passes made from the session its window already
holds, so one sign-in covers both. The headless node uses the same crate, which
it had drifted away from, and CI now builds it so that cannot happen quietly.

A host can ask the node to look for models again while it is connected
(`recheck_models`). Animatic does, because macOS can hide an external drive from
a new app until the person answers a question, and the first look may miss it. An
empty later look is ignored, so a slow one never takes models away.

The crate carries the node's own version. Relay uses that number to decide which
work a device can take, so a host must never report its own version instead.
