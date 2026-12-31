//! Films a shot in which people talk among others. A video model follows a voice
//! with the whole picture and picks who speaks by itself: the wrong one, someone
//! who walks in, or nobody. So each speaker gets a close-up of their own, drawn
//! from the shot's picture and filmed with only their own voice, and the shot
//! cuts to it while they speak. In between it shows everyone, silent. What cannot
//! be done that way is done more simply, and the answer says so.

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::cut::{cut, Part};
use crate::film_tools::{
    args, checked_prompt, command_output, joints_in, push, push_prompt, Asked, FULL_VIDEO_MODEL,
};
use crate::lips;
use crate::moving_pictures::{picture_size, save_piece, Place};
use crate::pcm::Sound;
use crate::people::{heads, Head};
use crate::talk_plan::{
    between, close_up, faces_towards, fills_the_picture, portrait, who_is_who, without_flashes,
};

/// Tells which of the people in a picture a description is about.
pub const LOOKING_MODEL: &str = "vision-embed-qwen3-vl-2b";
/// Draws the close-up a speaker is filmed from.
pub const DRAWING_MODEL: &str = "image-flux3-klein";

const FPS: u32 = 24;
const MAX_SECONDS: f64 = 20.0;
const MAX_PEOPLE: usize = 6;
const MAX_NAME_CHARS: usize = 200;
const MAX_LOOK_CHARS: usize = 1200;
const PORTRAIT_SIZE: usize = 448;
/// Far more than the longest shot takes.
const MAX_SOUND_BYTES: u64 = 32 * 1024 * 1024;
/// Close-ups in one shot. Each can take minutes, so whoever comes after is only heard.
const MOST_CLOSE_UPS: usize = 16;
/// More drawings when a stranger got into one, or nobody did.
const DRAWINGS: u64 = 2;
/// How closely a take with a voice keeps to its picture.
const HELD: &str = "0.5";
/// What someone who talks should not turn into. Told what is said, the model
/// likes to write it across the picture, or to add whoever hears it.
const UNWANTED: &str = "second person, other people, shoulder in the foreground, back of a head, subtitles, captions, on-screen text, letters, watermark, logo, still image, frozen face, closed mouth, worst quality, blurry, distorted";
/// More tries when the lips stay shut, or stop before the line does.
const TRIES: u64 = 3;
/// Seconds: what is filmed around speech, the pause that parts it, the least that
/// is worth showing without it, and the shortest take of someone who talks.
const BEFORE: f64 = 0.3;
const AFTER: f64 = 0.4;
const PAUSE: f64 = 1.6;
const GLANCE: f64 = 1.0;
const SHORTEST: f64 = 1.5;
/// Seconds of everyone that are filmed and not shown. A take can fade to dark in
/// its last eight frames.
const UNSEEN: f64 = 8.0 / FPS as f64;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TalkInputs {
    image: String,
    /// All that is heard in the shot.
    sound: String,
    width: u32,
    height: u32,
    seconds: f64,
    #[serde(default)]
    seed: u64,
    /// For the whole shot at once, when someone alone fills it.
    talking: String,
    /// For the whole shot when nobody can be made to talk in it.
    heard: String,
    /// For the take in which nobody talks.
    quiet: String,
    people: Vec<Person>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Person {
    name: String,
    look: String,
    #[serde(default)]
    says: Option<Says>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Says {
    /// Only this person, and silence where others talk.
    sound: String,
    words: String,
}

impl Asked for TalkInputs {
    fn files(&self) -> Vec<&str> {
        let own = self.people.iter().filter_map(|person| person.says.as_ref());
        [self.image.as_str(), self.sound.as_str()]
            .into_iter()
            .chain(own.map(|says| says.sound.as_str()))
            .collect()
    }
}

/// How the shot was made in the end.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Made {
    /// Cut to whoever speaks, with everyone in between.
    Close,
    /// In one go, as any other take.
    Whole,
}

pub struct Talked {
    pub video: PathBuf,
    pub details: Value,
}

fn check(inputs: &TalkInputs) -> Result<()> {
    let sides = [inputs.width, inputs.height];
    if sides
        .iter()
        .any(|side| !(256..=1920).contains(side) || side % 32 != 0)
    {
        return Err(anyhow!(
            "a take is 256 to 1920 pixels wide and high, in steps of 32"
        ));
    }
    if !(1.0..=MAX_SECONDS).contains(&inputs.seconds) {
        return Err(anyhow!("a take can be 1 to {MAX_SECONDS} seconds long"));
    }
    for words in [&inputs.talking, &inputs.heard, &inputs.quiet] {
        checked_prompt(words)?;
    }
    if inputs.people.is_empty() || inputs.people.len() > MAX_PEOPLE {
        return Err(anyhow!(
            "a shot people talk in has 1 to {MAX_PEOPLE} of them"
        ));
    }
    for person in &inputs.people {
        if person.name.trim().is_empty() || person.name.chars().count() > MAX_NAME_CHARS {
            return Err(anyhow!("a name has 1 to {MAX_NAME_CHARS} characters"));
        }
        if let Some(says) = &person.says {
            checked_prompt(&says.words)?;
        }
    }
    if inputs.people.iter().all(|person| person.says.is_none()) {
        return Err(anyhow!("somebody has to say something"));
    }
    Ok(())
}

/// The model makes eight frames at a time, and one more.
fn frames_for(seconds: f64) -> u32 {
    let groups = ((seconds * f64::from(FPS) - 1.0) / 8.0).round().max(1.0);
    (groups as u32).min(60) * 8 + 1
}

/// Enough frames for all of it.
fn frames_over(seconds: f64) -> u32 {
    let groups = ((seconds * f64::from(FPS) - 1.0) / 8.0).ceil().max(1.0);
    (groups as u32).min(60) * 8 + 1
}

/// When somebody speaks, in seconds, with a moment before and after. A long pause
/// parts it in two, so nobody goes on moving their lips while others talk.
fn spoken(sound: &Sound, seconds: f64) -> Vec<(f64, f64)> {
    let (heard, window) = sound.heard();
    let at = |index: usize| (index * window) as f64 / f64::from(sound.rate.max(1));
    let mut found: Vec<(f64, f64)> = Vec::new();
    for (index, speaks) in heard.iter().enumerate() {
        let (from, to) = (at(index) - BEFORE, at(index + 1) + AFTER);
        if !speaks || from >= seconds {
            continue;
        }
        match found.last_mut() {
            Some(last) if from - last.1 < PAUSE - BEFORE - AFTER => last.1 = to,
            _ => found.push((from, to)),
        }
    }
    for (from, to) in &mut found {
        // The shot is not left as it is for less than a glance.
        *from = if *from < GLANCE { 0.0 } else { *from };
        *to = if seconds - *to < GLANCE { seconds } else { *to };
        *to = to.max(*from + SHORTEST).min(seconds);
        *from = from.min(*to - SHORTEST).max(0.0);
    }
    found
}

/// The part of someone's own recording that a take of so many frames follows.
fn part_of(sound: &Sound, from: f64, frames: u32) -> Sound {
    let lasts = f64::from(frames) / f64::from(FPS) + 0.25;
    let mut part = sound.part(sound.at(from), sound.at(from + lasts));
    // The model wants sound to the very end of its take.
    part.samples
        .resize((lasts * f64::from(sound.rate)).ceil() as usize, 0);
    part
}

async fn read_sound(path: &Path) -> Result<Sound> {
    let unread = "a recording of the shot could not be read";
    let size = tokio::fs::metadata(path).await.context(unread)?.len();
    if size > MAX_SOUND_BYTES {
        return Err(anyhow!("a recording of the shot is too long"));
    }
    Sound::from_wav(&tokio::fs::read(path).await.context(unread)?)
}

/// Whether someone's lips move while they are heard.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Talks {
    Always,
    Partly,
    Never,
}

/// One take that is asked for.
struct Shot<'a> {
    words: &'a str,
    picture: &'a Path,
    /// The frames in which a take that starts from its picture is back at it.
    back: &'a [u32],
    size: (u32, u32),
    /// What is heard in it. Without one, the take is silent.
    sound: Option<&'a Path>,
    /// Whether someone's lips follow the sound.
    talks: bool,
    frames: u32,
    seed: u64,
}

fn shot_args(shot: &Shot, output: &Path) -> Result<Vec<OsString>> {
    let mut command = args(["video", "generate"]);
    push(&mut command, "--model", FULL_VIDEO_MODEL);
    push(&mut command, "--width", shot.size.0.to_string());
    push(&mut command, "--height", shot.size.1.to_string());
    push(&mut command, "--num-frames", shot.frames.to_string());
    push(&mut command, "--fps", FPS.to_string());
    push(&mut command, "--seed", shot.seed.to_string());
    if shot.talks {
        // A take that starts from a still face keeps it still. Shown the picture
        // halfway through instead, the model keeps the person and lets them talk.
        let mut held = OsString::from(format!("{}:", shot.frames / 2));
        held.push(shot.picture);
        held.push(format!(":{HELD}"));
        push(&mut command, "--image-conditioning", held);
        push(&mut command, "--negative-prompt", UNWANTED);
    } else {
        push(&mut command, "--image", shot.picture);
        for frame in shot.back {
            let mut held = OsString::from(format!("{frame}:"));
            held.push(shot.picture);
            push(&mut command, "--image-conditioning", held);
        }
    }
    if let Some(sound) = shot.sound {
        push(&mut command, "--audio", sound);
    }
    push(&mut command, "--output", output);
    command.push("--quiet".into());
    push_prompt(&mut command, checked_prompt(shot.words)?);
    Ok(command)
}

/// What a close-up should show: the person in the first picture, in the place in
/// the second, looking at whoever they talk to.
fn drawing_words(look: &str, side: Option<&str>) -> String {
    let look: String = look.trim().chars().take(MAX_LOOK_CHARS).collect();
    let gaze = side.map_or("They look past the camera.".to_string(), |side| {
        format!("Their head is turned three-quarters to the {side} and their eyes look {side}, past the camera.")
    });
    format!(
        "Medium close-up of one person alone, the person in image 1. {look} Keep their face, hair and clothes exactly. {gaze} \
         Both eyes and the whole mouth are clearly visible, lips just parted, and the face is sharp and well lit. \
         Nobody else is in the frame. Behind them, softly out of focus, is the place in image 2, in the same style, light, colours and weather. No text."
    )
}

/// Runs something that keeps a processor busy without holding up the node.
async fn busy<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .context("the work on the take stopped")?
}

/// Someone who can be filmed alone, and when, in seconds.
struct Speaker {
    index: usize,
    /// Where they are in the picture.
    place: Place,
    /// Which way they look.
    side: Option<&'static str>,
    sound: Sound,
    parts: Vec<(f64, f64)>,
}

/// Someone's take, the frame of the shot it starts in, and how many it has.
struct Filmed {
    take: PathBuf,
    from: u32,
    frames: u32,
}

/// Whoever starts later is shown over whoever still speaks, and of two who start
/// together the shorter one. The other way around, nobody would ever see them.
fn layered(mut filmed: Vec<Filmed>) -> Vec<Filmed> {
    filmed.sort_by_key(|one| (one.from, std::cmp::Reverse(one.frames)));
    filmed
}

struct Set<'a> {
    inputs: &'a TalkInputs,
    binary: &'a Path,
    directory: &'a Path,
    frames: u32,
    /// The part of the given picture that the take shows.
    shown: Place,
}

impl Set<'_> {
    fn size(&self) -> (u32, u32) {
        (self.inputs.width, self.inputs.height)
    }

    async fn film(&self, shot: &Shot<'_>, name: &str, what: &str) -> Result<PathBuf> {
        let output = self.directory.join(name);
        command_output(self.binary, shot_args(shot, &output)?, what).await?;
        if !output.is_file() {
            return Err(anyhow!(
                "mere.run finished without the take it was asked for"
            ));
        }
        Ok(output)
    }

    /// Draws the close-up someone is filmed from: them, from a piece of the
    /// picture, in the same place. Falls back on that piece when a drawing does
    /// not show one person.
    async fn draw_close_up(
        &self,
        picture: &Path,
        piece: PathBuf,
        look: &str,
        side: Option<&str>,
        name: &str,
    ) -> Result<PathBuf> {
        let words = drawing_words(look, side);
        for attempt in 0..DRAWINGS {
            let output = self.directory.join(format!("{name}-drawn-{attempt}.png"));
            let mut command = args(["image", "generate", "--model", DRAWING_MODEL]);
            push(&mut command, "--prompt", checked_prompt(&words)?);
            push(&mut command, "--ref-image", &piece);
            push(&mut command, "--ref-image", picture);
            push(&mut command, "--width", self.inputs.width.to_string());
            push(&mut command, "--height", self.inputs.height.to_string());
            let seed = self.inputs.seed.wrapping_add(attempt * 7919);
            push(&mut command, "--seed", seed.to_string());
            push(&mut command, "--output", &output);
            command.push("--quiet".into());
            command_output(self.binary, command, "drawing someone who talks").await?;
            let joints = joints_in(&output, self.directory, self.binary).await?;
            if heads(&joints).is_ok_and(|found| found.len() == 1) {
                return Ok(output);
            }
            eprintln!("film: {name} does not show one person");
        }
        Ok(piece)
    }

    /// Films someone who talks, and again when their lips do not follow all of it.
    /// Keeps the take in which they do best. A face nobody can make out counts as
    /// talking.
    async fn film_talking(&self, mut shot: Shot<'_>, name: &str) -> Result<(PathBuf, Talks)> {
        let everywhere = Place::whole((shot.size.0 as usize, shot.size.1 as usize));
        let sound = match shot.sound {
            Some(path) => read_sound(path).await?,
            None => Sound::default(),
        };
        let mut best: Option<(PathBuf, lips::Movement)> = None;
        for attempt in 0..TRIES {
            shot.seed = self.inputs.seed.wrapping_add(attempt * 7919);
            let output = format!("{name}-{attempt}.mp4");
            let take = self
                .film(&shot, &output, "filming someone who talks")
                .await?;
            let (seen, heard) = (take.clone(), sound.clone());
            let found = busy(move || lips::movement(&seen, &everywhere, &heard, FPS)).await?;
            let Some(moved) = found.filter(|moved| moved.least < lips::TALKS) else {
                return Ok((take, Talks::Always));
            };
            eprintln!("film: the lips stop in {name}, {moved:.3?}");
            if best
                .as_ref()
                .is_none_or(|(_, before)| moved.better_than(before))
            {
                best = Some((take, moved));
            }
        }
        let (take, moved) = best.ok_or_else(|| anyhow!("nothing was filmed"))?;
        let some = moved.most >= lips::TALKS;
        Ok((take, if some { Talks::Partly } else { Talks::Never }))
    }

    /// Which head is whose, by how people are described. With one of each there is nothing to ask.
    async fn whose(&self, picture: &Path, heads: &[Head]) -> Result<Vec<Option<usize>>> {
        let people = &self.inputs.people;
        if heads.len() == 1 && people.len() == 1 {
            return Ok(vec![Some(0)]);
        }
        let size = (f64::from(self.inputs.width), f64::from(self.inputs.height));
        let mut asked: Vec<Value> = people
            .iter()
            .map(|person| {
                let text = format!("{}. {}", person.name.trim(), person.look.trim());
                json!({ "text": text, "instruction": "Find the person this describes." })
            })
            .collect();
        for (index, head) in heads.iter().enumerate() {
            let path = self.directory.join(format!("person-{index}.png"));
            save_piece(
                picture,
                portrait(head, size),
                (PORTRAIT_SIZE, PORTRAIT_SIZE),
                &path,
            )?;
            asked.push(json!({ "image": path }));
        }
        let (from, to) = (
            self.directory.join("who.json"),
            self.directory.join("who-is-who.json"),
        );
        tokio::fs::write(&from, serde_json::to_vec(&asked)?).await?;
        let mut command = args(["vision", "embed", "--model", LOOKING_MODEL]);
        push(&mut command, "--input-json", &from);
        push(&mut command, "--output", &to);
        command_output(self.binary, command, "telling who is who").await?;
        let answer = tokio::fs::read(&to)
            .await
            .context("mere.run finished without telling who is who")?;
        let found: Vec<Vec<f64>> = vectors(&answer)?;
        if found.len() != asked.len() {
            return Err(anyhow!(
                "mere.run did not answer about everyone in the picture"
            ));
        }
        let (described, seen) = found.split_at(people.len());
        let alike =
            |one: &[f64], other: &[f64]| one.iter().zip(other).map(|(a, b)| a * b).sum::<f64>();
        let scores: Vec<Vec<f64>> = described
            .iter()
            .map(|words| seen.iter().map(|face| alike(words, face)).collect())
            .collect();
        Ok(who_is_who(&scores))
    }

    /// All that is heard, to the very end of the take, which the model insists on.
    async fn whole_sound(&self) -> Result<PathBuf> {
        let given = PathBuf::from(&self.inputs.sound);
        let sound = read_sound(&given).await?;
        if sound.seconds() >= f64::from(self.frames) / f64::from(FPS) {
            return Ok(given);
        }
        let longer = self.directory.join("whole.wav");
        tokio::fs::write(&longer, part_of(&sound, 0.0, self.frames).to_wav()).await?;
        Ok(longer)
    }

    /// The whole shot in one go. Someone alone can talk in it; of several people
    /// the model would pick one, so there the voices are only heard.
    async fn whole(&self, picture: &Path) -> Result<Talked> {
        let alone = self.inputs.people.len() == 1;
        let sound = self.whole_sound().await?;
        let shot = Shot {
            words: if alone {
                &self.inputs.talking
            } else {
                &self.inputs.heard
            },
            picture,
            back: &[],
            size: self.size(),
            sound: Some(&sound),
            talks: alone,
            frames: self.frames,
            seed: self.inputs.seed,
        };
        if alone {
            let (take, talks) = self.film_talking(shot, "whole").await?;
            let silent: &[usize] = if talks == Talks::Always { &[] } else { &[0] };
            return self.done(take, Made::Whole, silent).await;
        }
        let take = self.film(&shot, "whole.mp4", "filming the shot").await?;
        self.done(take, Made::Whole, &self.speakers()).await
    }

    fn speakers(&self) -> Vec<usize> {
        let people = self.inputs.people.iter().enumerate();
        people
            .filter(|(_, person)| person.says.is_some())
            .map(|(index, _)| index)
            .collect()
    }

    /// Hands the take over under its own name, and says whose lips do not move in it.
    async fn done(&self, take: PathBuf, made: Made, silent: &[usize]) -> Result<Talked> {
        let video = self.directory.join("talk.mp4");
        if take != video {
            tokio::fs::rename(&take, &video).await?;
        }
        let names: Vec<&str> = silent
            .iter()
            .map(|index| self.inputs.people[*index].name.trim())
            .collect();
        let way = match made {
            Made::Close => "close",
            Made::Whole => "whole",
        };
        Ok(Talked {
            video,
            details: json!({ "way": way, "silent": names }),
        })
    }

    /// Who can be filmed alone, and when. The others are only heard.
    async fn plan(&self, picture: &Path, heads: &[Head]) -> Result<(Vec<Speaker>, Vec<usize>)> {
        let whose = self.whose(picture, heads).await?;
        let (width, height) = (f64::from(self.inputs.width), f64::from(self.inputs.height));
        let lasts = f64::from(self.frames) / f64::from(FPS);
        let (mut alone, mut silent, mut asked) = (Vec::new(), Vec::new(), 0);
        for (index, person) in self.inputs.people.iter().enumerate() {
            let Some(says) = &person.says else { continue };
            let found = whose[index]
                .and_then(|at| Some((at, close_up(heads, at, (width, height), width / height)?)));
            let Some((at, place)) = found else {
                silent.push(index);
                continue;
            };
            let sound = read_sound(Path::new(&says.sound)).await?;
            let parts = spoken(&sound, lasts);
            if parts.is_empty() || asked + parts.len() > MOST_CLOSE_UPS {
                silent.push(index);
                continue;
            }
            asked += parts.len();
            alone.push(Speaker {
                index,
                place,
                side: faces_towards(heads, at),
                sound,
                parts,
            });
        }
        let mut all: Vec<(f64, f64)> = alone.iter().flat_map(|one| one.parts.clone()).collect();
        without_flashes(&mut all, GLANCE);
        let mut all = all.into_iter();
        for speaker in &mut alone {
            speaker.parts = all.by_ref().take(speaker.parts.len()).collect();
        }
        Ok((alone, silent))
    }

    /// Films someone alone each time they speak, and says whether their lips follow all of it.
    async fn close_ups(&self, picture: &Path, speaker: &Speaker) -> Result<(Vec<Filmed>, bool)> {
        let person = &self.inputs.people[speaker.index];
        let words = person.says.as_ref().map_or("", |says| says.words.as_str());
        let name = format!("close-{}", speaker.index + 1);
        let piece = self.directory.join(format!("{name}.png"));
        // Cut from the picture as it was given, which may hold more than the take.
        let (shown, place) = (self.shown, speaker.place);
        let larger = shown.width / f64::from(self.inputs.width);
        let from = Place {
            x: shown.x + place.x * larger,
            y: shown.y + place.y * larger,
            width: place.width * larger,
            height: place.height * larger,
        };
        let pixels = (self.inputs.width as usize, self.inputs.height as usize);
        save_piece(Path::new(&self.inputs.image), from, pixels, &piece)?;
        let drawn = self
            .draw_close_up(picture, piece, &person.look, speaker.side, &name)
            .await?;
        let (mut filmed, mut talks) = (Vec::new(), true);
        for (part, (start, end)) in speaker.parts.iter().enumerate() {
            let from = (start * f64::from(FPS)) as u32;
            let start = f64::from(from) / f64::from(FPS);
            // Someone who speaks all along needs no more than the shot has.
            let frames = frames_over(end - start).min(self.frames);
            let (name, line) = (
                format!("{name}-{}", part + 1),
                self.directory
                    .join(format!("line-{}-{}.wav", speaker.index + 1, part + 1)),
            );
            let own = part_of(&speaker.sound, start, frames);
            tokio::fs::write(&line, own.to_wav()).await?;
            let shot = Shot {
                words,
                picture: &drawn,
                back: &[],
                size: self.size(),
                sound: Some(&line),
                talks: true,
                frames,
                seed: self.inputs.seed,
            };
            let (take, moved) = self.film_talking(shot, &name).await?;
            if moved != Talks::Never {
                filmed.push(Filmed { take, from, frames });
            }
            talks &= moved == Talks::Always;
        }
        Ok((filmed, talks))
    }

    /// Films everyone in silence for when nobody has a close-up. The take starts
    /// when they are first seen, and goes back to the picture each time the shot
    /// does: left alone for some seconds, the camera wanders off.
    async fn everyone(&self, picture: &Path, filmed: &[Filmed]) -> Result<Option<Part>> {
        let covered = filmed.iter().map(|one| (one.from, one.from + one.frames));
        let seen = between(covered.collect(), self.frames);
        let (Some((from, _)), Some((_, to))) = (seen.first(), seen.last()) else {
            return Ok(None);
        };
        let back: Vec<u32> = seen[1..].iter().map(|(at, _)| at - from).collect();
        let lasts = f64::from(to - from) / f64::from(FPS);
        let shot = Shot {
            words: &self.inputs.quiet,
            picture,
            back: &back,
            size: self.size(),
            sound: None,
            talks: false,
            frames: frames_over(lasts.max(1.0) + UNSEEN),
            seed: self.inputs.seed,
        };
        let take = self
            .film(&shot, "quiet.mp4", "filming everyone in silence")
            .await?;
        let from = *from as usize;
        Ok(Some(Part { take, from }))
    }

    /// Cuts to whoever speaks, with everyone in between.
    async fn cut_together(
        &self,
        picture: &Path,
        filmed: Vec<Filmed>,
        silent: &[usize],
    ) -> Result<Talked> {
        let mut parts: Vec<Part> = Vec::from_iter(self.everyone(picture, &filmed).await?);
        parts.extend(layered(filmed).into_iter().map(|one| Part {
            take: one.take,
            from: one.from as usize,
        }));
        let output = self.directory.join("cut.mp4");
        let (sound, to) = (PathBuf::from(&self.inputs.sound), output.clone());
        let size = (self.inputs.width as usize, self.inputs.height as usize);
        let count = self.frames as usize;
        busy(move || cut(&parts, size, count, &sound, &to, FPS)).await?;
        self.done(output, Made::Close, silent).await
    }
}

pub async fn run(inputs: &TalkInputs, output_dir: &Path, binary: &Path) -> Result<Talked> {
    check(inputs)?;
    // Everything starts from this one picture, in the shape of the take, so that
    // a piece of it lies in the take exactly where it was cut from.
    let (given, picture) = (Path::new(&inputs.image), output_dir.join("start.png"));
    let size = (inputs.width as usize, inputs.height as usize);
    let shape = f64::from(inputs.width) / f64::from(inputs.height);
    let set = Set {
        inputs,
        binary,
        directory: output_dir,
        frames: frames_for(inputs.seconds),
        shown: Place::middle(picture_size(given)?, shape),
    };
    save_piece(given, set.shown, size, &picture)?;
    let joints = joints_in(&picture, output_dir, binary).await?;
    let heads = heads(&joints).unwrap_or_default();
    if heads.is_empty()
        || (inputs.people.len() == 1 && fills_the_picture(&heads, f64::from(inputs.height)))
    {
        return set.whole(&picture).await;
    }
    let (alone, mut silent) = set.plan(&picture, &heads).await?;
    let mut filmed = Vec::new();
    for speaker in &alone {
        let (takes, talks) = set.close_ups(&picture, speaker).await?;
        filmed.extend(takes);
        if !talks {
            silent.push(speaker.index);
        }
    }
    silent.sort_unstable();
    if filmed.is_empty() {
        return set.whole(&picture).await;
    }
    set.cut_together(&picture, filmed, &silent).await
}

fn vectors(answer: &[u8]) -> Result<Vec<Vec<f64>>> {
    #[derive(Deserialize)]
    struct Item {
        embedding: Vec<f64>,
    }
    #[derive(Deserialize)]
    struct Answer {
        #[serde(alias = "embeddings", alias = "items")]
        data: Vec<Item>,
    }
    let answer: Answer = serde_json::from_slice(answer)
        .context("mere.run's answer about who is who could not be read")?;
    Ok(answer.data.into_iter().map(|item| item.embedding).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(people: Value) -> TalkInputs {
        serde_json::from_value(json!({
            "image": "start.png", "sound": "all.wav", "width": 1024, "height": 576, "seconds": 3.0, "seed": 5,
            "talking": "Mara talks out loud", "heard": "Mara says", "quiet": "Nobody speaks", "people": people
        }))
        .expect("inputs")
    }

    fn mara() -> Value {
        json!({ "name": "Mara", "look": "A woman in her 30s", "says": { "sound": "mara.wav", "words": "Mara, close up" } })
    }

    fn arthur() -> Value {
        json!({ "name": "Arthur", "look": "" })
    }

    #[test]
    fn a_shot_is_checked_before_anything_is_filmed() {
        assert!(check(&asked(json!([mara()]))).is_ok());
        assert!(check(&asked(json!([mara(), arthur()]))).is_ok());
        for people in [
            json!([]),
            json!([arthur()]),
            json!(vec![mara(); 7]),
            json!([{ "name": " ", "look": "" }, mara()]),
        ] {
            assert!(check(&asked(people)).is_err());
        }
        for (width, height, seconds) in [
            (100, 576, 3.0),
            (1024, 570, 3.0),
            (1024, 576, 21.0),
            (1024, 576, f64::NAN),
        ] {
            let mut inputs = asked(json!([mara()]));
            (inputs.width, inputs.height, inputs.seconds) = (width, height, seconds);
            assert!(check(&inputs).is_err());
        }
        let inputs = asked(json!([arthur(), mara()]));
        assert_eq!(inputs.files(), ["start.png", "all.wav", "mara.wav"]);
    }

    #[test]
    fn a_take_lasts_as_long_as_the_shot_in_whole_groups_of_frames() {
        let counts = [1.0, 3.7083, 7.7083, 20.0].map(frames_for);
        assert_eq!(counts, [25, 89, 185, 481]);
    }

    #[test]
    fn someone_is_filmed_only_while_they_speak() {
        // Speech in these seconds, and next to nothing elsewhere.
        let sound = |parts: &[(f64, f64)]| {
            let speaks = |at: f64| parts.iter().any(|(from, to)| (*from..*to).contains(&at));
            let level = |index: usize| {
                if speaks(index as f64 / 1000.0) {
                    4000
                } else {
                    3
                }
            };
            Sound {
                rate: 1000,
                samples: (0..10_250).map(level).collect(),
            }
        };
        let near = |found: Vec<(f64, f64)>, wanted: &[(f64, f64)]| {
            let same = |one: f64, other: f64| (one - other).abs() < 0.05;
            let all = found.iter().zip(wanted);
            let fits = all.clone().all(|(a, b)| same(a.0, b.0) && same(a.1, b.1));
            assert!(found.len() == wanted.len() && fits, "{found:?} {wanted:?}");
        };
        near(spoken(&sound(&[(4.0, 6.0)]), 10.0), &[(3.7, 6.4)]);
        // A breath does not part a line. A pause for somebody else's does.
        near(
            spoken(&sound(&[(2.0, 3.0), (3.9, 6.0)]), 10.0),
            &[(1.7, 6.4)],
        );
        let two = [(1.7, 3.4), (5.7, 7.4)];
        near(spoken(&sound(&[(2.0, 3.0), (6.0, 7.0)]), 10.0), &two);
        // Nearly the whole shot is all of it, and one word still makes a take.
        near(spoken(&sound(&[(0.5, 9.2)]), 10.0), &[(0.0, 10.0)]);
        near(spoken(&sound(&[(9.8, 9.9)]), 10.0), &[(8.5, 10.0)]);
        assert!(spoken(&sound(&[]).part(0, 0), 10.0).is_empty());
        assert_eq!([1.5, 2.7, 6.0].map(frames_over), [41, 65, 145]);
    }

    #[test]
    fn whoever_starts_later_is_shown_over_whoever_still_speaks() {
        // Mara speaks twice with a short pause, and Arthur in the pause.
        let one = |name: &str, from: u32, frames: u32| Filmed {
            take: name.into(),
            from,
            frames,
        };
        let order = |filmed: Vec<Filmed>| {
            let names = layered(filmed).into_iter().map(|one| one.take);
            names.collect::<Vec<_>>()
        };
        let named = |names: [&str; 2]| names.map(PathBuf::from).to_vec();
        let wanted = named(["mara", "arthur"]);
        assert_eq!(
            order(vec![one("arthur", 45, 41), one("mara", 0, 121)]),
            wanted
        );
        assert_eq!(
            order(vec![one("mara", 0, 121), one("arthur", 45, 41)]),
            wanted
        );
        assert_eq!(
            order(vec![one("arthur", 0, 41), one("mara", 0, 121)]),
            wanted
        );
    }

    #[test]
    fn a_picture_of_another_shape_is_cut_and_not_stretched() {
        let place = Place::middle((1000, 1000), 2.0);
        let found = (place.x, place.y, place.width, place.height);
        assert_eq!(found, (0.0, 250.0, 1000.0, 500.0));
        let place = Place::middle((1280, 720), 1280.0 / 720.0);
        assert!(place.x.abs() < 1e-9 && (place.width - 1280.0).abs() < 1e-9);
    }

    #[test]
    fn someone_who_talks_is_not_held_to_a_still_face() {
        let line = |sound, talks, back: &[u32]| {
            let shot = Shot {
                words: "--quiet",
                picture: Path::new("/in.png"),
                back,
                size: (1024, 576),
                sound,
                talks,
                frames: 89,
                seed: 3,
            };
            let args = shot_args(&shot, Path::new("/out.mp4")).expect("args");
            let words: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
            words.join(" ")
        };
        let sound = Some(Path::new("/line.wav"));
        let (quiet, heard, talking) = (
            line(None, false, &[40, 72]),
            line(sound, false, &[]),
            line(sound, true, &[]),
        );
        assert!(quiet.contains("--image /in.png") && !quiet.contains("--audio"));
        assert!(quiet.contains("--image-conditioning 40:/in.png --image-conditioning 72:/in.png"));
        assert!(!heard.contains("--image-conditioning"));
        assert!(heard.contains("--image /in.png") && heard.contains("--audio /line.wav"));
        assert!(talking.contains("--image-conditioning 44:/in.png:0.5"));
        assert!(!talking.contains("--image /in.png") && talking.contains("--audio /line.wav"));
        assert!(
            talking.contains("--negative-prompt second person") && talking.contains("subtitles")
        );
        assert!(talking.ends_with("-- --quiet"));
    }

    #[test]
    fn a_close_up_is_drawn_looking_at_whoever_is_spoken_to() {
        let words = drawing_words(" A woman in her 30s. ", Some("left"));
        assert!(words.contains("image 1. A woman in her 30s. Keep"));
        assert!(words.contains("their eyes look left") && words.contains("Nobody else"));
        assert!(drawing_words("", None).contains("They look past the camera."));
        let long = drawing_words(&"é".repeat(9000), None);
        assert!(checked_prompt(&long).is_ok());
    }

    /// Films a real shot: `TALK=inputs.json,directory,mere.run`.
    #[tokio::test]
    #[ignore = "needs models, and minutes"]
    async fn really_film_a_shot() {
        let asked = std::env::var("TALK").expect("TALK");
        let [inputs, directory, binary] = asked.split(',').collect::<Vec<_>>()[..] else {
            panic!("inputs, directory, mere.run");
        };
        let inputs = std::fs::read_to_string(inputs).expect("inputs");
        let inputs = serde_json::from_str(&inputs).expect("typed inputs");
        let made = run(&inputs, Path::new(directory), Path::new(binary)).await;
        let made = made.expect("filmed");
        println!("{} {}", made.video.display(), made.details);
    }

    #[cfg(target_os = "macos")]
    mod on_a_mac {
        use super::*;
        use crate::moving_pictures::{Film, Frames};

        /// A picture of a single pixel.
        const DOT: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 4, 0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31,
            0, 3, 3, 2, 0, 239, 162, 21, 153, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ];

        /// Films one shot with a stand-in for mere.run. `heads` are where people's
        /// heads are, from left to right, and how long they are down to the neck,
        /// in parts of the picture.
        async fn talk(name: &str, people: Value, heads: &[(f64, f64)]) -> (Value, String) {
            let root =
                std::env::temp_dir().join(format!("film-talk-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).expect("directory");
            let file = |name: &str| root.join(name);
            std::fs::write(file("given.png"), DOT).expect("picture");
            let sound = Sound {
                rate: 8000,
                samples: vec![900; 32_000],
            };
            std::fs::write(file("all.wav"), sound.to_wav()).expect("sound");
            let mut late = sound.clone();
            late.samples[..16_800].fill(0);
            std::fs::write(file("late.wav"), late.to_wav()).expect("sound");
            // As long as the shot, which is the longest that is asked for.
            let size = (1024, 576);
            let mut film =
                Film::create(&file("made.mp4"), size, FPS, &file("all.wav"), 73.0 / 24.0)
                    .expect("film");
            for shade in 0..73_u8 {
                film.add(&vec![shade * 3; 1024 * 576 * 4]).expect("frame");
            }
            film.finish().expect("made");
            let joint = |name: &str, x: f64, y: f64| json!({ "name": name, "confidence": 1, "x": x, "y": y });
            let bodies: Vec<Value> = heads
                .iter()
                .map(|(x, size)| {
                    let points = [
                        joint("head_joint", *x, 0.7),
                        joint("neck_1_joint", *x, 0.7 - size),
                    ];
                    json!({ "kind": "body", "points": points })
                })
                .collect();
            let joints = json!({ "imageWidth": 1024, "imageHeight": 576, "subjects": bodies });
            std::fs::write(file("joints.json"), joints.to_string()).expect("joints");
            // A drawing shows one person, but the first one of Arthur has a stranger in it.
            let first = &bodies[..bodies.len().min(1)];
            let one = json!({ "imageWidth": 1024, "imageHeight": 576, "subjects": first });
            std::fs::write(file("one.json"), one.to_string()).expect("joints");
            // Everyone looks like the head in their own place.
            let count = people.as_array().map_or(0, Vec::len);
            let row = |at: usize| {
                let own = (0..8).map(|index| f64::from(u8::from(index == at)));
                json!({ "embedding": own.collect::<Vec<_>>() })
            };
            let rows: Vec<Value> = (0..count).chain(0..heads.len()).map(row).collect();
            let alike = json!({ "data": rows }).to_string();
            std::fs::write(file("alike.json"), alike).expect("vectors");
            let script = format!(
                r#"#!/bin/sh
echo "$@" >> '{0}/args.txt'
out=''; prev=''
for arg in "$@"; do case "$prev" in --output|--json-output) out="$arg";; esac; prev="$arg"; done
case "$1 $2 $3" in
  *pose*close-2-drawn-0*) cp '{0}/joints.json' "$out";;
  *pose*drawn*) cp '{0}/one.json' "$out";;
  *pose*) cp '{0}/joints.json' "$out";;
  *embed*) cp '{0}/alike.json' "$out";;
  *image*) cp '{0}/given.png' "$out";;
  *) cp '{0}/made.mp4' "$out";;
esac
"#,
                root.display()
            );
            let binary = file("mere.run");
            crate::stand_in::write(&binary, script);
            let path = |name: &str| file(name).to_string_lossy().into_owned();
            let mut inputs = asked(people);
            (inputs.image, inputs.sound) = (path("given.png"), path("all.wav"));
            for person in &mut inputs.people {
                if let Some(says) = &mut person.says {
                    says.sound = path(if person.name == "Mara" {
                        "all.wav"
                    } else {
                        "late.wav"
                    });
                }
            }
            let made = run(&inputs, &root, &binary).await.expect("filmed");
            let (mut frames, mut data) = (Frames::open(&made.video).expect("a take"), Vec::new());
            let count = std::iter::from_fn(|| frames.next(&mut data).expect("frame").then_some(()));
            assert_eq!(count.count(), 73);
            let asked = std::fs::read_to_string(file("args.txt")).expect("args");
            let _ = std::fs::remove_dir_all(&root);
            (made.details, asked)
        }

        #[tokio::test]
        async fn someone_alone_and_near_talks_in_one_take() {
            let (details, asked) = talk("alone", json!([mara()]), &[(0.5, 0.25)]).await;
            assert_eq!(details, json!({ "way": "whole", "silent": [] }));
            assert_eq!(asked.matches("video generate").count(), 1);
            assert!(asked.contains("--width 1024") && asked.contains("-- Mara talks out loud"));
        }

        #[tokio::test]
        async fn where_nobody_can_be_filmed_alone_the_lines_are_only_heard() {
            let people = json!([mara(), arthur()]);
            let (details, asked) = talk("nobody", people.clone(), &[]).await;
            assert_eq!(details, json!({ "way": "whole", "silent": ["Mara"] }));
            assert!(asked.contains("-- Mara says") && !asked.contains("embed"));
            let cheeks = [(0.5, 0.2), (0.53, 0.2)];
            let (details, _) = talk("cheeks", people, &cheeks).await;
            assert_eq!(details, json!({ "way": "whole", "silent": ["Mara"] }));
        }

        #[tokio::test]
        async fn whoever_speaks_gets_a_close_up_of_their_own() {
            let apart = [(0.25, 0.15), (0.7, 0.15)];
            let (details, asked) = talk("cut", json!([mara(), arthur()]), &apart).await;
            let close = json!({ "way": "close", "silent": [] });
            assert_eq!(details, close);
            let asked_for = |asked: &str, words: &str| asked.matches(words).count();
            // Mara stands on the left, so she looks right. She speaks all along, and
            // nobody has to be filmed around her.
            assert_eq!(asked_for(&asked, "image generate"), 1, "{asked}");
            assert!(asked.contains("their eyes look right"));
            assert_eq!(asked_for(&asked, "video generate"), 1, "{asked}");
            assert!(asked.contains("close-1-drawn-0.png:0.5") && !asked.contains("Nobody speaks"));
            assert!(asked.contains("--num-frames 73") && asked.contains("-- Mara, close up"));

            let mut other = mara();
            other["name"] = json!("Arthur");
            let (details, asked) = talk("both", json!([mara(), &other]), &apart).await;
            assert_eq!(details, close);
            // The first drawing of Arthur has two people in it, and the second is used.
            assert_eq!(asked_for(&asked, "image generate"), 3, "{asked}");
            assert!(asked.contains("close-2-drawn-1.png:0.5"));
            // Mara for the whole shot, and Arthur who starts at 2.1 seconds of three.
            let found =
                ["--num-frames 73", "--num-frames 41"].map(|words| asked_for(&asked, words));
            assert_eq!(found, [1, 1], "{asked}");
            assert!(!asked.contains("-- Nobody speaks"));

            // Until Arthur speaks everyone is seen, and filmed for a moment longer.
            let mut listens = mara();
            listens.as_object_mut().expect("Mara").remove("says");
            let (details, asked) = talk("late", json!([listens, other]), &apart).await;
            assert_eq!(details, close);
            let quiet = asked.lines().find(|line| line.contains("-- Nobody speaks"));
            let quiet = quiet.expect("a take of everyone");
            assert!(quiet.contains("--num-frames 49") && quiet.contains("start.png"));
            assert_eq!(asked_for(&asked, "video generate"), 2, "{asked}");
        }
    }
}
