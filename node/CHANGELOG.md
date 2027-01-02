# mere.run Node changelog

## 0.2.28 - 2027-01-02

- Fix Stop and signing out, which never finished. Stop now lets the current job
  end, then stops the node. Signing out cancels the current job, waits at most
  five seconds for it, and then removes the saved sign-in.
- Show "stopped" instead of "draining" after the node stops.
- End the short `mere.run` checks that could keep running after the node
  stopped.

## 0.2.27 - 2027-01-01

- Fix a crash on macOS while the app made a video from its takes, such as a shot
  of people talking. It could happen in the first frames and end the app.
- Update `zbus` to address RUSTSEC-2026-0752.

## 0.2.26 - 2026-12-30

- Film people who talk. Each speaker gets a close-up of their own, filmed with
  only their lines, and the shot cuts to it while they speak. This needs macOS
  and the models it uses. The node films a take again when the lips stop, and
  says so when they still do.
- Give someone without a voice one from a description before a scene is
  performed. Lines that come out much higher or lower than their speaker's
  voice are performed again.
- Offer performed lines, live dictation, text reading, and speaker separation
  again with mere.run 1.0, which lists some models under longer names.
- Update `zbus` and `zvariant` to address RUSTSEC-2026-0724, RUSTSEC-2026-0740,
  and RUSTSEC-2026-0741.

## 0.2.25 - 2026-12-22

- Add film tools for Animatic: redo a moment of a take, sharpen a picture, split
  it into layers, move a camera through it, make a sound, and perform a scene's
  lines. The node offers each one only when the models it needs are installed.
- Start a video from a picture that another job is still making.
- Run speech jobs with the model the job names, and make music without singing.
- Accept LTX 2.5 distilled jobs that ask for a number of steps. They were refused
  before.
- Say which warnings stopped a video job instead of only that it was stopped.
- Update `cookie`, `serde_json`, and `url` to address RUSTSEC-2026-0592,
  RUSTSEC-2026-0594, RUSTSEC-2026-0649, and RUSTSEC-2026-0650.

## 0.2.24 - 2026-11-21

- The macOS desktop app checks for signed updates with Sparkle and installs
  them automatically when the node is idle. Use **Help > Check for Updates…**
  to check manually.
- Update the pinned `rustls` dependency to 0.23.46 to address
  RUSTSEC-2026-0346, RUSTSEC-2026-0347, RUSTSEC-2026-0348, and
  RUSTSEC-2026-0349.

## 0.2.23 - 2026-09-22

- Reuse the installed LTX 2.5 distilled unified-AV model across compatible
  Relay video jobs, including Animatic draft shots. Keep advanced jobs on the
  existing one-shot path and release the resident process when it is idle or
  the Node disconnects.
- Preserve video render controls through Relay so the Node can select the
  resident path only when its JSONL request represents the submitted job. Pass
  `variant: unified-av` to the one-shot fallback as well, preserving Animatic's
  requested audio/video lane.

## 0.2.17 - 2026-08-06

- Discover exact operator-approved application companions from the private
  Node plugin registry while continuing to ignore unlisted, relative, missing,
  and invalid entries.

## 0.2.16 - 2026-08-03

- Discover every trusted `mere.run` installation, select the newest binary
  that satisfies the current runtime contract, and show conflicting or legacy
  binaries in the Node UI. Explicit `MERERUN_BIN` pins remain authoritative and
  are never silently overridden.

## 0.2.15 - 2026-07-29

- Route opt-in batch ASR diarization only to Nodes with the native
  `speech-diarization-sortformer` checkpoint installed.
- Run `mere.run speech diarize` after transcription and return validated
  speaker intervals through Relay webhooks and public clients.

## 0.2.14 - 2026-07-28

- Execute Relay OCR requests through installed LightOnOCR or native
  Infinity-Parser2 models with bounded image downloads, typed responses, and
  cooperative cancellation.
- Advertise OCR only when both a supported checkpoint and the public
  `mere.run vision ocr` command are available.
- Normalize batch transcription into one clean transcript with structured
  sentence timestamps, and terminate the child process when Relay cancels ASR.

## 0.2.13 - 2026-07-28

- Advertise Relay Talk whenever a compatible speech synthesis model is
  installed, including on Nodes whose saved preferred-model list predates TTS.

## 0.2.12 - 2026-07-28

- Handle Relay `talk_request` jobs through the installed
  `mere.run speech synthesize` runtime so clients such as AgentsMarkdown can
  read documents aloud.
- Advertise `talk-nano` only when the Qwen3-TTS checkpoint is installed and the
  local `mere.run` binary exposes speech synthesis.
- Return uploaded or inline WAV audio with measured duration and sample rate.
- Cooperatively cancel the TTS child process when Relay cancels a talk or the
  Node supervisor stops.

## 0.2.11 - 2026-07-28

- Advertise installed Parakeet and Qwen live-ASR backends from the local
  `mere.run` runtime.
- Preserve explicit ASR backend selection through Relay, Node, and the
  `mere.run speech transcribe` child process.
- Resolve automatic live streams only to a ready backend and report the
  selected backend in the stream ticket response.
- Keep Node 0.2.10 compatible with Parakeet when `mere.run` 0.24 or newer and
  the Parakeet model are installed.
- Reject Parakeet translation requests before they enter the queue.
