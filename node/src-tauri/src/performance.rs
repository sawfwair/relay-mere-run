//! Performs whole conversations. Every line of a scene is spoken in one go, so
//! people answer each other instead of reading alone, and each line is then
//! found in the recording. A voice stays the same through the film: what
//! someone said first is what their later scenes are asked to sound like.

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::film_tools::{command_output, Asked};
use crate::line_finder::{find, find_by_pauses, is_unheard, plainly_heard, Found, Heard};
use crate::mererun::parse_timestamped_transcript;
use crate::pcm::Sound;

pub const SPEECH_MODEL: &str = "speech-tts-drama-3";
pub const HEARING_MODEL: &str = "speech-asr-parakeet";

const MAX_LINES: usize = 400;
const MAX_LINE_CHARS: usize = 1500;
/// The model takes 4,096 characters at once, tags included.
const MAX_PART_CHARS: usize = 3600;
const MAX_PART_SPEAKERS: usize = 16;
/// The model takes 30 seconds of voices to sound like.
const MAX_REFERENCE_SECONDS: f64 = 28.0;
const REFERENCE_PAUSE_SECONDS: f64 = 0.4;
/// A voice file larger than this is longer than the model takes, whatever is in it.
const MAX_VOICE_BYTES: u64 = 24 * 1024 * 1024;
/// All voices together stay in memory for the whole performance: 128 MB of them.
const MAX_VOICE_SAMPLES: usize = 64 * 1024 * 1024;
/// A voice is best known by a line about this long.
const GOOD_VOICE_SECONDS: f64 = 6.0;
const MIN_VOICE_SECONDS: f64 = 1.0;
/// Scenes share a recording up to this length. The relay keeps a record of every
/// file, and a record for each of a hundred scenes would be more than it can hold.
const MAX_FILE_SECONDS: f64 = 240.0;
const SCENE_PAUSE_SECONDS: f64 = 0.5;
/// One more try when a line cannot be made out.
const TRIES: u64 = 2;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PerformInputs {
    scenes: Vec<Scene>,
    /// Lines spoken before, by people who should sound the same now.
    #[serde(default)]
    voices: Vec<KnownVoice>,
    #[serde(default)]
    seed: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scene {
    lines: Vec<Line>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    /// Whoever says it; the same name is the same voice.
    speaker: String,
    /// The words, with cues such as `[whispering]` where they apply.
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownVoice {
    speaker: String,
    audio: String,
    text: String,
}

impl Asked for PerformInputs {
    fn files(&self) -> Vec<&str> {
        self.voices
            .iter()
            .map(|voice| voice.audio.as_str())
            .collect()
    }
}

struct Voice {
    sound: Sound,
    text: String,
}

type Cast = HashMap<String, Voice>;

pub struct Performed {
    pub files: Vec<PathBuf>,
    pub details: Value,
}

/// Lines that are spoken in one go, by their place in the whole performance.
struct Part<'a> {
    first: usize,
    lines: Vec<&'a Line>,
}

impl<'a> Part<'a> {
    /// Who speaks, in the order they first do.
    fn speakers(&self) -> Vec<&'a str> {
        let mut names: Vec<&str> = Vec::new();
        for line in &self.lines {
            if !names.contains(&line.speaker.as_str()) {
                names.push(&line.speaker);
            }
        }
        names
    }
}

fn check(inputs: &PerformInputs) -> Result<()> {
    let lines: Vec<&Line> = inputs
        .scenes
        .iter()
        .flat_map(|scene| &scene.lines)
        .collect();
    if lines.is_empty() || lines.len() > MAX_LINES {
        return Err(anyhow!("a performance has 1 to {MAX_LINES} lines"));
    }
    for line in lines {
        let count = line.text.chars().count();
        if line.text.trim().is_empty() || count > MAX_LINE_CHARS {
            return Err(anyhow!("each line has 1 to {MAX_LINE_CHARS} characters"));
        }
    }
    let said = inputs
        .scenes
        .iter()
        .flat_map(|scene| scene.lines.iter().map(|line| &line.text))
        .chain(inputs.voices.iter().map(|voice| &voice.text));
    if inputs.voices.len() > MAX_LINES {
        return Err(anyhow!(
            "a performance has at most {MAX_LINES} known voices"
        ));
    }
    if said.into_iter().any(|text| text.contains("<|")) {
        return Err(anyhow!("a line cannot contain the model's own marks"));
    }
    Ok(())
}

/// The people who speak now and have been heard before. A voice the model could
/// not take is refused: left out quietly, its owner would sound like someone else.
async fn known_voices(inputs: &PerformInputs) -> Result<Cast> {
    let speaking: HashSet<&str> = inputs
        .scenes
        .iter()
        .flat_map(|scene| &scene.lines)
        .map(|line| line.speaker.as_str())
        .collect();
    let (mut cast, mut held) = (Cast::new(), 0);
    for voice in &inputs.voices {
        if !speaking.contains(voice.speaker.as_str()) {
            continue;
        }
        let unread = "a voice to sound like could not be read";
        let size = tokio::fs::metadata(&voice.audio)
            .await
            .context(unread)?
            .len();
        let too_long =
            || anyhow!("a voice to sound like has at most {MAX_REFERENCE_SECONDS} seconds");
        if size > MAX_VOICE_BYTES {
            return Err(too_long());
        }
        let sound = Sound::from_wav(&tokio::fs::read(&voice.audio).await.context(unread)?)?;
        if sound.seconds() > MAX_REFERENCE_SECONDS {
            return Err(too_long());
        }
        held += sound.samples.len();
        if held > MAX_VOICE_SAMPLES {
            return Err(anyhow!("these are too many voices to sound like at once"));
        }
        let text = voice.text.clone();
        cast.insert(voice.speaker.clone(), Voice { sound, text });
    }
    Ok(cast)
}

/// Scenes stay whole unless one is longer than the model takes.
fn parts(scenes: &[Scene]) -> Vec<Part<'_>> {
    let mut parts: Vec<Part> = Vec::new();
    let mut place = 0;
    for scene in scenes {
        let mut size = usize::MAX;
        for line in &scene.lines {
            let length = line.text.chars().count() + "<|speaker:15|> \n".len();
            let full = size.saturating_add(length) > MAX_PART_CHARS
                || parts.last().is_some_and(|part| {
                    let names = part.speakers();
                    names.len() == MAX_PART_SPEAKERS && !names.contains(&line.speaker.as_str())
                });
            if full {
                parts.push(Part {
                    first: place,
                    lines: Vec::new(),
                });
                size = 0;
            }
            if let Some(part) = parts.last_mut() {
                part.lines.push(line);
            }
            size += length;
            place += 1;
        }
    }
    parts
}

fn tagged(speakers: &[&str], speaker: &str, text: &str) -> String {
    let number = speakers
        .iter()
        .position(|name| *name == speaker)
        .unwrap_or(0);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("<|speaker:{number}|> {text}")
}

/// One recording of everyone in this part who has been heard before, and its words.
fn reference(part: &Part, cast: &Cast) -> Option<(Sound, String)> {
    let speakers = part.speakers();
    let mut sound = Sound::default();
    let mut words = Vec::new();
    for speaker in &speakers {
        let Some(voice) = cast.get(*speaker) else {
            continue;
        };
        let pause = if sound.samples.is_empty() {
            0.0
        } else {
            REFERENCE_PAUSE_SECONDS
        };
        if sound.seconds() + pause + voice.sound.seconds() > MAX_REFERENCE_SECONDS {
            continue;
        }
        sound.join(&voice.sound, REFERENCE_PAUSE_SECONDS);
        words.push(tagged(&speakers, speaker, &voice.text));
    }
    (!words.is_empty()).then(|| (sound, words.join("\n")))
}

fn speech_args(
    text: &str,
    voices: Option<(&Path, &str)>,
    seed: u64,
    output: &Path,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["speech", "synthesize", text, "--model", SPEECH_MODEL]
        .iter()
        .map(OsString::from)
        .collect();
    if let Some((sound, words)) = voices {
        args.extend(["--mode", "clone", "--ref-audio"].map(OsString::from));
        args.push(sound.into());
        args.extend(["--ref-text", words].map(OsString::from));
    }
    args.extend(["--seed".into(), seed.to_string().into()]);
    args.extend(["--output".into(), output.into(), "--quiet".into()]);
    args
}

async fn listen(binary: &Path, recording: &Path) -> Result<Vec<Heard>> {
    let mut args: Vec<OsString> = ["speech", "transcribe"].map(OsString::from).to_vec();
    args.push(recording.into());
    args.extend(["--backend", "parakeet", "--timestamps", "--quiet"].map(OsString::from));
    let said = command_output(binary, args, "listening to the performance").await?;
    Ok(parse_timestamped_transcript(&said)
        .unwrap_or_default()
        .into_iter()
        .map(|sentence| Heard {
            text: sentence.text,
            start: sentence.start_seconds,
            end: sentence.end_seconds,
        })
        .collect())
}

/// One part as it was spoken.
struct Spoken {
    sound: Sound,
    found: Vec<Found>,
    /// The lines whose own words were heard, and not only taken from where they are.
    heard: Vec<bool>,
}

/// Remembers how people sound who had not spoken before. Only a line that was
/// heard counts: the words go along with the voice, so they have to be right.
fn remember(cast: &mut Cast, part: &Part, spoken: &Spoken) {
    for speaker in part.speakers() {
        if cast.contains_key(speaker) {
            continue;
        }
        let own = part
            .lines
            .iter()
            .zip(spoken.found.iter().zip(&spoken.heard))
            .filter(|(line, (_, heard))| line.speaker == speaker && **heard)
            .filter_map(|(line, (place, _))| {
                let (start, end) = (*place)?;
                let clip = spoken.sound.part(start, end);
                (MIN_VOICE_SECONDS..=MAX_REFERENCE_SECONDS)
                    .contains(&clip.seconds())
                    .then(|| Voice {
                        sound: clip,
                        text: line.text.clone(),
                    })
            });
        let far = |voice: &Voice| (voice.sound.seconds() - GOOD_VOICE_SECONDS).abs();
        if let Some(best) = own.min_by(|a, b| far(a).total_cmp(&far(b))) {
            cast.insert(speaker.to_string(), best);
        }
    }
}

struct Stage<'a> {
    binary: &'a Path,
    directory: &'a Path,
}

impl Stage<'_> {
    async fn perform(
        &self,
        part: &Part<'_>,
        number: usize,
        cast: &Cast,
        seed: u64,
    ) -> Result<Spoken> {
        let speakers = part.speakers();
        let text = part
            .lines
            .iter()
            .map(|line| tagged(&speakers, &line.speaker, &line.text))
            .collect::<Vec<_>>()
            .join("\n");
        let voices = reference(part, cast);
        let reference_path = self.directory.join(format!("voices-{number:02}.wav"));
        if let Some((sound, _)) = &voices {
            tokio::fs::write(&reference_path, sound.to_wav()).await?;
        }
        let like = voices
            .as_ref()
            .map(|(_, words)| (reference_path.as_path(), words.as_str()));
        let lines: Vec<String> = part.lines.iter().map(|line| line.text.clone()).collect();
        let mut best: Option<Spoken> = None;
        let mut unheard = false;
        for attempt in 0..TRIES {
            let raw = self
                .directory
                .join(format!("said-{number:02}-{attempt}.wav"));
            let args = speech_args(&text, like, seed.wrapping_add(attempt * 7919), &raw);
            command_output(self.binary, args, "performing the lines").await?;
            let bytes = tokio::fs::read(&raw)
                .await
                .context("mere.run finished without the recording it was asked for")?;
            let sound = Sound::from_wav(&bytes)?;
            let said = listen(self.binary, &raw).await?;
            // A whole conversation that is not heard twice over was not said wrong twice. The
            // transcriber does not know the language, and then the pauses have to do.
            let before = std::mem::replace(&mut unheard, is_unheard(&lines, &said));
            let found = if before && unheard {
                find_by_pauses(&sound, &lines, &said)
            } else {
                find(&sound, &lines, &said)
            };
            let count = |all: &[Found]| all.iter().flatten().count();
            let whole = count(&found) == lines.len();
            if best
                .as_ref()
                .is_none_or(|before| count(&found) > count(&before.found))
            {
                let heard = plainly_heard(&lines, &said);
                best = Some(Spoken {
                    sound,
                    found,
                    heard,
                });
            }
            if whole {
                break;
            }
        }
        best.ok_or_else(|| anyhow!("nothing was performed"))
    }
}

/// The recordings that are handed over, and where each line is in them.
#[derive(Default)]
struct Recordings {
    files: Vec<PathBuf>,
    parts: Vec<Value>,
    sound: Sound,
    lines: Vec<Value>,
}

impl Recordings {
    async fn add(
        &mut self,
        directory: &Path,
        sound: &Sound,
        lines: &[(usize, usize, usize)],
    ) -> Result<()> {
        let length = self.sound.seconds() + SCENE_PAUSE_SECONDS + sound.seconds();
        if self.sound.rate != sound.rate || length > MAX_FILE_SECONDS {
            self.close(directory).await?;
        }
        let before = self.sound.join(sound, SCENE_PAUSE_SECONDS);
        self.lines.extend(
            lines
                .iter()
                .map(|(line, start, end)| json!([line, before + start, before + end])),
        );
        Ok(())
    }

    async fn close(&mut self, directory: &Path) -> Result<()> {
        let sound = std::mem::take(&mut self.sound);
        if sound.samples.is_empty() {
            return Ok(());
        }
        let name = format!("part-{:02}.wav", self.files.len() + 1);
        let path = directory.join(&name);
        tokio::fs::write(&path, sound.to_wav()).await?;
        self.files.push(path);
        let lines = std::mem::take(&mut self.lines);
        self.parts
            .push(json!({ "file": name, "rate": sound.rate, "lines": lines }));
        Ok(())
    }
}

pub async fn run(inputs: &PerformInputs, output_dir: &Path, binary: &Path) -> Result<Performed> {
    check(inputs)?;
    let mut cast = known_voices(inputs).await?;
    let stage = Stage {
        binary,
        directory: output_dir,
    };
    let (mut made, mut missing) = (Recordings::default(), Vec::new());
    for (index, part) in parts(&inputs.scenes).iter().enumerate() {
        let number = index + 1;
        let seed = inputs.seed.wrapping_add(index as u64);
        let spoken = stage.perform(part, number, &cast, seed).await?;
        remember(&mut cast, part, &spoken);
        let mut lines = Vec::new();
        for (offset, place) in spoken.found.iter().enumerate() {
            match place {
                Some((start, end)) => lines.push((part.first + offset, *start, *end)),
                None => missing.push(part.first + offset),
            }
        }
        if !lines.is_empty() {
            made.add(output_dir, &spoken.sound, &lines).await?;
        }
    }
    made.close(output_dir).await?;
    if made.files.is_empty() {
        return Err(anyhow!("none of the lines could be made out"));
    }
    Ok(Performed {
        files: made.files,
        details: json!({ "parts": made.parts, "missing": missing }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(value: Value) -> PerformInputs {
        serde_json::from_value(value).expect("inputs")
    }

    fn voice(seconds: usize) -> Voice {
        Voice {
            sound: Sound {
                rate: 1000,
                samples: vec![1; seconds * 1000],
            },
            text: "[low] Hello there.".into(),
        }
    }

    #[tokio::test]
    async fn a_long_performance_is_a_few_files_and_not_one_for_each_scene() {
        let root = std::env::temp_dir().join(format!("perform-files-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("directory");
        let scene = Sound {
            rate: 8000,
            samples: vec![1; 8000 * 50],
        };
        let mut made = Recordings::default();
        for index in 0..6 {
            made.add(&root, &scene, &[(index, 10, 20)])
                .await
                .expect("added");
        }
        let other = Sound {
            rate: 16_000,
            samples: vec![1; 100],
        };
        made.add(&root, &other, &[(6, 0, 100)])
            .await
            .expect("added");
        made.close(&root).await.expect("closed");
        let _ = std::fs::remove_dir_all(&root);
        let counts: Vec<_> = made
            .parts
            .iter()
            .map(|part| {
                (
                    part["rate"].as_u64(),
                    part["lines"].as_array().map(Vec::len),
                )
            })
            .collect();
        assert_eq!(
            counts,
            [
                (Some(8000), Some(4)),
                (Some(8000), Some(2)),
                (Some(16_000), Some(1))
            ]
        );
        assert_eq!(made.parts[1]["lines"][1], json!([5, 404_010, 404_020]));
    }

    #[test]
    fn a_scene_stays_whole_until_it_is_too_long() {
        let long = "word ".repeat(250);
        let inputs = inputs(json!({ "scenes": [
            { "lines": [{ "speaker": "mara", "text": "One." }, { "speaker": "arthur", "text": "Two." }] },
            { "lines": [{ "speaker": "mara", "text": long }, { "speaker": "mara", "text": long }, { "speaker": "arthur", "text": long }] }
        ] }));
        let parts = parts(&inputs.scenes);
        let shape: Vec<_> = parts
            .iter()
            .map(|part| (part.first, part.lines.len()))
            .collect();
        assert_eq!(shape, [(0, 2), (2, 2), (4, 1)]);
        assert_eq!(parts[0].speakers(), ["mara", "arthur"]);
    }

    #[test]
    fn no_more_people_speak_at_once_than_the_model_can_tell_apart() {
        let lines: Vec<Value> = (0..20)
            .map(|index| json!({ "speaker": format!("p{index}"), "text": "Aye." }))
            .collect();
        let inputs = inputs(json!({ "scenes": [{ "lines": lines }] }));
        let shape: Vec<_> = parts(&inputs.scenes)
            .iter()
            .map(|part| part.lines.len())
            .collect();
        assert_eq!(shape, [16, 4]);
    }

    #[test]
    fn known_voices_come_along_under_the_numbers_of_this_part() {
        let inputs = inputs(json!({ "scenes": [{ "lines": [
            { "speaker": "new", "text": "Who is it?" }, { "speaker": "mara", "text": "Me." }, { "speaker": "arthur", "text": "And me." }
        ] }] }));
        let part = &parts(&inputs.scenes)[0];
        let mut cast = Cast::from([("mara".into(), voice(6)), ("arthur".into(), voice(25))]);
        let (sound, words) = reference(part, &cast).expect("a reference");
        // Both would be longer than the model takes, so the first one goes.
        assert_eq!(
            (words.as_str(), sound.seconds()),
            ("<|speaker:1|> [low] Hello there.", 6.0)
        );
        cast.insert("arthur".into(), voice(5));
        let (sound, words) = reference(part, &cast).expect("a reference");
        assert_eq!(
            words,
            "<|speaker:1|> [low] Hello there.\n<|speaker:2|> [low] Hello there."
        );
        assert!((sound.seconds() - 11.4).abs() < 0.01);
        assert!(reference(part, &Cast::new()).is_none());
    }

    #[tokio::test]
    async fn a_voice_the_model_cannot_take_is_refused_and_a_stranger_is_not_read() {
        let root = std::env::temp_dir().join(format!("perform-voices-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("directory");
        let asked = |speaker: &str, seconds: usize| {
            let path = root.join(format!("{speaker}-{seconds}.wav"));
            let samples = vec![1; 8000 * seconds];
            std::fs::write(
                &path,
                Sound {
                    rate: 8000,
                    samples,
                }
                .to_wav(),
            )
            .expect("sound");
            json!({ "speaker": speaker, "audio": path, "text": "Hello." })
        };
        let (fits, long, stranger) = (asked("mara", 28), asked("mara", 29), asked("nobody", 29));
        let with = |voices: Value| {
            inputs(
                json!({ "scenes": [{ "lines": [{ "speaker": "mara", "text": "Hello." }] }], "voices": voices }),
            )
        };
        let ask = with(json!([stranger, fits]));
        let cast = known_voices(&ask).await.expect("voices");
        assert_eq!(cast.len(), 1);
        // The longest one that is taken is also used.
        assert!(reference(&parts(&ask.scenes)[0], &cast).is_some());
        let refused = known_voices(&with(json!([long]))).await.err();
        assert_eq!(
            refused.expect("refused").to_string(),
            "a voice to sound like has at most 28 seconds"
        );
        let many = vec![json!({ "speaker": "mara", "audio": "x", "text": "x" }); 401];
        assert!(check(&with(json!(many))).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_new_voice_is_remembered_by_its_best_line() {
        let inputs = inputs(json!({ "scenes": [{ "lines": [
            { "speaker": "mara", "text": "No." }, { "speaker": "mara", "text": "A line of a good length." }, { "speaker": "arthur", "text": "Hm." }
        ] }] }));
        let part = &parts(&inputs.scenes)[0];
        let sound = Sound {
            rate: 1000,
            samples: vec![1; 9000],
        };
        let mut cast = Cast::new();
        let mut spoken = Spoken {
            sound,
            found: vec![Some((0, 1200)), Some((1500, 7000)), Some((7100, 7400))],
            heard: vec![true; 3],
        };
        remember(&mut cast, part, &spoken);
        assert_eq!(cast["mara"].text, "A line of a good length.");
        // Too short to know a voice by.
        assert!(!cast.contains_key("arthur"));
        // Nor by a line that was only guessed at, however good its length.
        spoken.heard[1] = false;
        let mut cast = Cast::new();
        remember(&mut cast, part, &spoken);
        assert_eq!(cast["mara"].text, "No.");
    }

    #[test]
    fn lines_are_checked_before_anything_is_spoken() {
        for scenes in [
            json!([]),
            json!([{ "lines": [] }]),
            json!([{ "lines": [{ "speaker": "a", "text": "  " }] }]),
            json!([{ "lines": [{ "speaker": "a", "text": "<|speaker:3|> hello" }] }]),
            json!([{ "lines": [{ "speaker": "a", "text": "x".repeat(1501) }] }]),
        ] {
            assert!(check(&inputs(json!({ "scenes": scenes }))).is_err());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_language_nobody_knows_is_cut_at_its_pauses_the_second_time() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("perform-unknown-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("directory");
        let mut samples = Vec::new();
        for (level, count) in [
            (9000i16, 8000),
            (0, 2400),
            (9000, 8000),
            (0, 2400),
            (9000, 8000),
        ] {
            samples.extend((0..count).map(|index| if index % 2 == 0 { level } else { -level }));
        }
        let said = Sound {
            rate: 8000,
            samples,
        };
        std::fs::write(root.join("made.wav"), said.to_wav()).expect("sound");
        let binary = root.join("mere.run");
        let script = format!(
            "#!/bin/sh\nif [ \"$2\" = transcribe ]; then\n  echo listened >> '{0}/listened.txt'\n  echo '[00:00.000 --> 00:03.600] Bosh evden goal mission.'\n  exit 0\nfi\nwhile [ $# -gt 0 ]; do if [ \"$1\" = --output ]; then cp '{0}/made.wav' \"$2\"; fi; shift; done\n",
            root.display()
        );
        std::fs::write(&binary, script).expect("stand-in");
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let scene = json!({ "lines": [
            { "speaker": "mara", "text": "Yarın sabah erkenden gelecek misin?" },
            { "speaker": "arthur", "text": "Belki de hiç gelmem artık." },
            { "speaker": "mara", "text": "Kapıyı yine de açık bırakırım." },
        ] });
        let made = run(
            &inputs(json!({ "scenes": [scene], "seed": 5 })),
            &root,
            &binary,
        )
        .await
        .expect("performed");
        let listened = std::fs::read_to_string(root.join("listened.txt")).expect("listened");
        let _ = std::fs::remove_dir_all(&root);
        // It is performed once more before the transcriber is given up on.
        assert_eq!(listened.lines().count(), 2);
        assert_eq!(made.details["missing"], json!([]));
        assert_eq!(
            made.details["parts"][0]["lines"].as_array().map(Vec::len),
            Some(3)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_performance_comes_back_as_one_file_and_the_place_of_each_line() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("perform-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("directory");
        let mut samples = Vec::new();
        for (level, count) in [(9000i16, 8000), (0, 2400), (9000, 9600)] {
            samples.extend((0..count).map(|index| if index % 2 == 0 { level } else { -level }));
        }
        let said = Sound {
            rate: 8000,
            samples,
        };
        std::fs::write(root.join("made.wav"), said.to_wav()).expect("sound");
        let binary = root.join("mere.run");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{0}/args.txt'\nif [ \"$2\" = transcribe ]; then\n  echo '[00:00.000 --> 00:01.000] Good evening.'\n  echo '[00:01.300 --> 00:02.500] Is it?'\n  exit 0\nfi\nwhile [ $# -gt 0 ]; do if [ \"$1\" = --output ]; then cp '{0}/made.wav' \"$2\"; fi; shift; done\n",
            root.display()
        );
        std::fs::write(&binary, script).expect("stand-in");
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let scene = json!({ "lines": [{ "speaker": "mara", "text": "[tired] Good evening." }, { "speaker": "arthur", "text": "Is it?" }] });
        let made = run(
            &inputs(json!({ "scenes": [scene, scene], "seed": 5 })),
            &root,
            &binary,
        )
        .await
        .expect("performed");
        let args = std::fs::read_to_string(root.join("args.txt")).expect("args");
        let _ = std::fs::remove_dir_all(&root);
        // Both scenes share a file, the second half a second after the first.
        assert_eq!(made.files.len(), 1);
        assert_eq!(made.details["missing"], json!([]));
        let part = &made.details["parts"][0];
        assert_eq!(
            (&part["file"], &part["rate"]),
            (&json!("part-01.wav"), &json!(8000))
        );
        let lines = part["lines"].as_array().expect("lines");
        assert_eq!(lines.len(), 4);
        let starts = |line: usize| lines[line][1].as_u64().expect("a place");
        assert_eq!((&lines[2][0], starts(2) - starts(0)), (&json!(2), 24_000));
        assert!(args.contains("<|speaker:0|> [tired] Good evening.\n<|speaker:1|> Is it?"));
        // The second scene is asked to sound like the first.
        assert_eq!(args.matches("--ref-audio").count(), 1);
    }
}
