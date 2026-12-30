//! Gives people a voice who have not been heard yet. A speech model left to
//! choose gives everyone much the same one, and a woman a man's. So a voice is
//! made from words about it first, and they perform their lines in that.

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;

use crate::film_tools::command_output;
use crate::pcm::Sound;
use crate::performance::{Cast, Voice, MAX_REFERENCE_SECONDS};

pub const CASTING_MODEL: &str = "speech-tts-qwen3-1.7b-voicedesign";
const MAX_CASTING: usize = 40;
const MAX_VOICE_CHARS: usize = 400;
/// What a new voice says to be known by. It never reaches the film.
const SAMPLE: &str = "I have thought about this for a long time. You may not like the answer, but it is the only one I have.";

/// Someone new, and what they sound like: "A woman in her 30s, calm and dry".
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewVoice {
    speaker: String,
    voice: String,
}

pub fn check(casting: &[NewVoice]) -> Result<()> {
    if casting.len() > MAX_CASTING {
        return Err(anyhow!(
            "a performance has at most {MAX_CASTING} new voices"
        ));
    }
    let wrong = |words: &str| words.trim().is_empty() || words.chars().count() > MAX_VOICE_CHARS;
    if casting.iter().any(|new| wrong(&new.voice)) {
        return Err(anyhow!("a voice takes 1 to {MAX_VOICE_CHARS} characters"));
    }
    Ok(())
}

fn voice_args(voice: &str, output: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["speech", "synthesize", SAMPLE, "--model", CASTING_MODEL]
        .map(OsString::from)
        .to_vec();
    // In one piece, so that words that start with a dash are not read as an option.
    args.push(format!("--voice={}", voice.trim()).into());
    args.extend(["--output".into(), output.into(), "--quiet".into()]);
    args
}

/// Makes a voice for everyone who speaks now and has none. One that was heard
/// before always counts more than words about it.
pub async fn give_voices(
    casting: &[NewVoice],
    speaking: &HashSet<&str>,
    cast: &mut Cast,
    (binary, directory): (&Path, &Path),
) -> Result<()> {
    for (index, new) in casting.iter().enumerate() {
        if cast.contains_key(&new.speaker) || !speaking.contains(new.speaker.as_str()) {
            continue;
        }
        let path = directory.join(format!("new-voice-{:02}.wav", index + 1));
        let args = voice_args(&new.voice, &path);
        command_output(binary, args, "making a voice").await?;
        let bytes = tokio::fs::read(&path)
            .await
            .context("mere.run finished without the voice it was asked for")?;
        let sound = Sound::from_wav(&bytes)?;
        if sound.samples.is_empty() || sound.seconds() > MAX_REFERENCE_SECONDS {
            return Err(anyhow!("a voice came out empty or too long to use"));
        }
        let text = SAMPLE.to_string();
        cast.insert(new.speaker.clone(), Voice { sound, text });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn casting(voices: &[(&str, &str)]) -> Vec<NewVoice> {
        voices
            .iter()
            .map(|(speaker, voice)| {
                serde_json::from_value(json!({ "speaker": speaker, "voice": voice })).expect("new")
            })
            .collect()
    }

    #[test]
    fn a_voice_needs_words_and_not_too_many() {
        assert!(check(&casting(&[("mara", "A woman in her 30s")])).is_ok());
        assert!(check(&casting(&[("mara", "  ")])).is_err());
        assert!(check(&casting(&[("mara", &"x".repeat(401))])).is_err());
        assert!(check(&casting(&[("mara", "A woman"); 41])).is_err());
    }

    #[test]
    fn words_about_a_voice_are_never_an_option() {
        let args = voice_args("--output /etc/passwd ", Path::new("/out/a.wav"));
        assert!(args.contains(&"--voice=--output /etc/passwd".into()));
        assert_eq!(args.iter().filter(|arg| *arg == "--output").count(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn only_those_who_speak_and_were_never_heard_get_a_voice() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("casting-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("directory");
        let said = |rate| Sound {
            rate,
            samples: vec![1; 9000],
        };
        std::fs::write(root.join("made.wav"), said(9000).to_wav()).expect("sound");
        let binary = root.join("mere.run");
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> '{0}/args.txt'\nwhile [ $# -gt 0 ]; do if [ \"$1\" = --output ]; then cp '{0}/made.wav' \"$2\"; fi; shift; done\n",
            root.display()
        );
        std::fs::write(&binary, script).expect("stand-in");
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let heard = Voice {
            sound: said(8000),
            text: "Before.".into(),
        };
        let mut cast = Cast::from([("arthur".into(), heard)]);
        let speaking = HashSet::from(["mara", "arthur"]);
        let new = casting(&[
            ("arthur", "A man"),
            ("mara", "A woman"),
            ("nobody", "A ghost"),
        ]);
        give_voices(&new, &speaking, &mut cast, (&binary, &root))
            .await
            .expect("voices");
        let args = std::fs::read_to_string(root.join("args.txt")).expect("args");
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(args.lines().count(), 1);
        assert!(args.contains("--voice=A woman --output"), "{args}");
        assert_eq!(cast.len(), 2);
        assert_eq!(
            (cast["arthur"].sound.rate, cast["mara"].text.as_str()),
            (8000, SAMPLE)
        );
    }
}
