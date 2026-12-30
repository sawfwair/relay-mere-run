//! Film work that is not a plain "make me one of these": redo a moment inside a
//! take, sharpen a board, split it into layers, make a sound, move a camera
//! through a place, perform a scene's lines. Each runs native mere.run commands
//! and is advertised only when the models it needs are installed, so the relay
//! never sends this node work it would have to refuse.

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;

use crate::casting;
use crate::film_talk;
use crate::mererun::resolve_mere_run_binary;
use crate::mp4_audio;
use crate::people;
use crate::performance;
use crate::protocol::{PluginCapability, ToolRequest};
use crate::world_move;

pub const PLUGIN_NAME: &str = "mere-run-film";
const SCHEMA: &str = "mere.run.film-tool.v1";

const RETAKE_COMMAND: &str = "retake_moment";
const SHARPEN_COMMAND: &str = "sharpen_image";
const LAYERS_COMMAND: &str = "split_layers";
const SOUND_COMMAND: &str = "make_sound";
const CAMERA_COMMAND: &str = "move_camera";
const PERFORM_COMMAND: &str = "perform_lines";
/// The same, with a voice made for everyone who has not been heard yet.
const CAST_COMMAND: &str = "cast_lines";
/// Films a shot in which people talk among others.
const TALK_COMMAND: &str = "film_talk";

pub(crate) const RETAKE_MODEL: &str = "video-ltx25-distilled-bf16";
pub(crate) const FULL_VIDEO_MODEL: &str = "video-ltx25-full-bf16";
const SHARPEN_MODEL: &str = "image-kandinsky-imagesr-2";
const LAYERS_MODEL: &str = "image-ming-design-layer";
const WORLD_MODEL: &str = "video-dreamx-world-5b-ar-mlx";
const WORLD_BASE_MODEL: &str = "video-wan22-ti2v-5b-mlx";

pub const COMMANDS: &[&str] = &[
    RETAKE_COMMAND,
    SHARPEN_COMMAND,
    LAYERS_COMMAND,
    SOUND_COMMAND,
    CAMERA_COMMAND,
    PERFORM_COMMAND,
    CAST_COMMAND,
    TALK_COMMAND,
];

/// The models each command needs: every id in one of its groups.
const REQUIREMENTS: &[(&str, &[&[&str]])] = &[
    (RETAKE_COMMAND, &[&[RETAKE_MODEL], &[FULL_VIDEO_MODEL]]),
    (SHARPEN_COMMAND, &[&[SHARPEN_MODEL]]),
    (LAYERS_COMMAND, &[&[LAYERS_MODEL]]),
    (SOUND_COMMAND, &[&[FULL_VIDEO_MODEL]]),
    (CAMERA_COMMAND, &[&[WORLD_MODEL, WORLD_BASE_MODEL]]),
    (
        PERFORM_COMMAND,
        &[
            &[performance::SPEECH_MODEL, performance::HEARING_MODEL],
            &[performance::SPEECH_MODEL, performance::HEARING_MODEL_BEFORE],
        ],
    ),
    (
        CAST_COMMAND,
        &[&[
            performance::SPEECH_MODEL,
            performance::HEARING_MODEL,
            casting::CASTING_MODEL,
        ]],
    ),
    (
        TALK_COMMAND,
        &[&[
            FULL_VIDEO_MODEL,
            film_talk::DRAWING_MODEL,
            film_talk::LOOKING_MODEL,
        ]],
    ),
];

const MAX_PROMPT_CHARS: usize = 4000;

fn installed_group<'a>(command: &str, has: impl Fn(&str) -> bool) -> Option<&'a [&'static str]> {
    REQUIREMENTS
        .iter()
        .find(|(name, _)| *name == command)?
        .1
        .iter()
        .copied()
        .find(|group| group.iter().all(|model| has(model)))
}

/// What this node can do for a film with the models it has. The plugin is
/// always listed, so a client can tell "install this model" from "update".
pub fn capability(models: &[String]) -> PluginCapability {
    let has = |model: &str| models.iter().any(|known| known.eq_ignore_ascii_case(model));
    let mut commands = Vec::new();
    let mut capabilities = Vec::new();
    for (command, _) in REQUIREMENTS {
        let Some(group) = installed_group(command, has) else {
            continue;
        };
        // Cutting takes and watching lips is left to macOS.
        if *command == TALK_COMMAND && !cfg!(target_os = "macos") {
            continue;
        }
        commands.push((*command).to_string());
        capabilities.push((*command).to_string());
        for model in group {
            if !capabilities.iter().any(|known| known == model) {
                capabilities.push((*model).to_string());
            }
        }
    }
    PluginCapability {
        name: PLUGIN_NAME.to_string(),
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
        executable: None,
        description: Some(
            "Native mere.run film tools: retakes, sharper boards, layers, sounds, camera moves, performed lines and people talking together"
                .to_string(),
        ),
        commands,
        capabilities,
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetakeInputs {
    source: String,
    prompt: String,
    start_seconds: f64,
    end_seconds: f64,
    /// Keep the take's own sound under the new picture.
    #[serde(default = "yes")]
    keep_sound: bool,
    #[serde(default)]
    seed: Option<u64>,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharpenInputs {
    image: String,
    #[serde(default = "double")]
    scale: u8,
    #[serde(default = "gentle")]
    creativity: u8,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LayersInputs {
    image: String,
    /// Left out, every person gets a layer, nearest first, with the place behind.
    #[serde(default)]
    layer_count: Option<u8>,
    #[serde(default = "full_resolution")]
    resolution: u16,
    #[serde(default)]
    seed: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SoundInputs {
    prompt: String,
    /// Left out, the model chooses a length that suits the sound.
    #[serde(default)]
    duration_seconds: Option<f64>,
    #[serde(default)]
    seed: Option<u64>,
}

fn yes() -> bool {
    true
}

fn double() -> u8 {
    2
}

/// Low, so sharpening keeps the drawing instead of redrawing it.
fn gentle() -> u8 {
    2
}

fn full_resolution() -> u16 {
    1024
}

pub(crate) fn checked_prompt(prompt: &str) -> Result<&str> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(anyhow!("a description is required"));
    }
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(anyhow!(
            "the description is longer than {MAX_PROMPT_CHARS} characters"
        ));
    }
    Ok(prompt)
}

/// What a tool is asked for. Each one names the files it would read, so that no
/// tool can be added without saying so.
pub(crate) trait Asked: serde::de::DeserializeOwned {
    fn files(&self) -> Vec<&str>;
}

impl Asked for RetakeInputs {
    fn files(&self) -> Vec<&str> {
        vec![&self.source]
    }
}

impl Asked for SharpenInputs {
    fn files(&self) -> Vec<&str> {
        vec![&self.image]
    }
}

impl Asked for LayersInputs {
    fn files(&self) -> Vec<&str> {
        vec![&self.image]
    }
}

impl Asked for SoundInputs {
    fn files(&self) -> Vec<&str> {
        Vec::new()
    }
}

/// The only way to a tool's inputs. The files are checked on what was understood
/// and not on the JSON, which can say the same thing in more than one shape.
fn typed<T: Asked>(request: &ToolRequest, output_dir: &Path) -> Result<T> {
    let inputs: T = serde_json::from_value(request.inputs.clone())
        .with_context(|| format!("invalid {} inputs", request.command))?;
    only_delivered_files(&inputs.files(), &output_dir.join("inputs"))?;
    Ok(inputs)
}

/// Every file a request reads has to be one the relay delivered for it. A path
/// written into the request itself could name anything on this computer, and what
/// is made from it is uploaded.
fn only_delivered_files(files: &[&str], delivered: &Path) -> Result<()> {
    let delivered = delivered.canonicalize();
    for path in files {
        let inside = match (&delivered, Path::new(path).canonicalize()) {
            (Ok(folder), Ok(file)) => file.starts_with(folder) && file.is_file(),
            _ => false,
        };
        if !inside {
            return Err(anyhow!(
                "film work can only use files sent with the request"
            ));
        }
    }
    Ok(())
}

pub(crate) fn args<const N: usize>(values: [&str; N]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

pub(crate) fn push(args: &mut Vec<OsString>, flag: &str, value: impl Into<OsString>) {
    args.push(flag.into());
    args.push(value.into());
}

/// A description goes last and after `--`, so one that starts with a dash is
/// read as words and never as an option.
pub(crate) fn push_prompt(args: &mut Vec<OsString>, prompt: &str) {
    args.push("--".into());
    args.push(prompt.into());
}

fn retake_args(inputs: &RetakeInputs, keep_sound: bool, output: &Path) -> Result<Vec<OsString>> {
    let prompt = checked_prompt(&inputs.prompt)?;
    let (start, end) = (inputs.start_seconds, inputs.end_seconds);
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
        return Err(anyhow!("the moment to redo needs a start before its end"));
    }
    let model = inputs.model.as_deref().unwrap_or(RETAKE_MODEL);
    if ![RETAKE_MODEL, FULL_VIDEO_MODEL].contains(&model) {
        return Err(anyhow!("a moment can only be redone with LTX 2.5"));
    }
    let mut command = args(["video", "retake"]);
    push(&mut command, "--source", &inputs.source);
    push(&mut command, "--start-time", start.to_string());
    push(&mut command, "--end-time", end.to_string());
    push(&mut command, "--model", model);
    push(&mut command, "--output", output);
    if let Some(seed) = inputs.seed {
        push(&mut command, "--seed", seed.to_string());
    }
    if keep_sound {
        command.push("--preserve-audio".into());
    }
    command.push("--quiet".into());
    push_prompt(&mut command, prompt);
    Ok(command)
}

fn sharpen_args(inputs: &SharpenInputs, output: &Path) -> Result<Vec<OsString>> {
    if ![1, 2, 4].contains(&inputs.scale) {
        return Err(anyhow!("a picture can be sharpened 1, 2 or 4 times"));
    }
    if inputs.creativity > 8 {
        return Err(anyhow!("creativity goes from 0 to 8"));
    }
    let mut command = args(["image", "upscale"]);
    command.push((&inputs.image).into());
    push(&mut command, "--scale", inputs.scale.to_string());
    push(&mut command, "--creativity", inputs.creativity.to_string());
    push(&mut command, "--output", output);
    command.push("--quiet".into());
    Ok(command)
}

/// The command, and how many layers it makes.
fn layers_args(
    inputs: &LayersInputs,
    people: &[people::Area],
    output_dir: &Path,
) -> Result<(Vec<OsString>, usize)> {
    if !(2..=6).contains(&inputs.layer_count.unwrap_or(2)) {
        return Err(anyhow!("a picture can be split into 2 to 6 layers"));
    }
    if ![512, 1024].contains(&inputs.resolution) {
        return Err(anyhow!("layers are made at 512 or 1024"));
    }
    let mut command = args(["image", "decompose"]);
    command.push((&inputs.image).into());
    let count = if people.is_empty() {
        let count = usize::from(inputs.layer_count.unwrap_or(2));
        push(&mut command, "--num-layers", count.to_string());
        count
    } else {
        for [left, top, right, bottom] in people {
            let area = format!("{left},{top},{right},{bottom},person");
            push(&mut command, "--box", area);
        }
        people.len() + 1
    };
    push(&mut command, "--resolution", inputs.resolution.to_string());
    if let Some(seed) = inputs.seed {
        push(&mut command, "--seed", seed.to_string());
    }
    push(&mut command, "--output-dir", output_dir);
    Ok((command, count))
}

fn sound_args(inputs: &SoundInputs, output: &Path) -> Result<Vec<OsString>> {
    let prompt = checked_prompt(&inputs.prompt)?;
    let mut command = args(["audio", "generate"]);
    push(&mut command, "--model", FULL_VIDEO_MODEL);
    if let Some(seconds) = inputs.duration_seconds {
        if !(1.0..=20.0).contains(&seconds) {
            return Err(anyhow!("a sound can be 1 to 20 seconds long"));
        }
        push(&mut command, "--duration", seconds.to_string());
    }
    if let Some(seed) = inputs.seed {
        push(&mut command, "--seed", seed.to_string());
    }
    push(&mut command, "--output", output);
    push_prompt(&mut command, prompt);
    Ok(command)
}

/// What went wrong, in the runtime's own words: its last `Error:` line, or the
/// end of what it printed. Progress lines before it are noise.
pub(crate) fn failure_reason(stdout: &[u8], stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    if let Some(at) = stderr.rfind("Error: ") {
        return tail(stderr[at + "Error: ".len()..].trim());
    }
    let stderr = stderr.trim();
    if stderr.is_empty() {
        tail(String::from_utf8_lossy(stdout).trim())
    } else {
        tail(stderr)
    }
}

fn tail(text: &str) -> String {
    const KEEP: usize = 600;
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(KEEP)).collect()
}

/// Runs one command and returns what it printed.
pub(crate) async fn command_output(
    binary: &Path,
    command: Vec<OsString>,
    what: &str,
) -> Result<String> {
    let output = Command::new(binary)
        .args(command)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    Err(anyhow!(
        "{what} failed: {}",
        failure_reason(&output.stdout, &output.stderr)
    ))
}

async fn run_mere_run(binary: &Path, command: Vec<OsString>, what: &str) -> Result<()> {
    command_output(binary, command, what).await.map(drop)
}

pub(crate) fn artifact(path: &Path, name: &str, kind: &str, label: &str) -> Value {
    json!({ "name": name, "kind": kind, "label": label, "path": path.to_string_lossy() })
}

fn finished(command: &str, details: Value, artifacts: Vec<Value>) -> Result<Value> {
    for item in &artifacts {
        let path = item.get("path").and_then(Value::as_str).unwrap_or_default();
        if !Path::new(path).is_file() {
            return Err(anyhow!(
                "mere.run finished without the file it was asked for"
            ));
        }
    }
    Ok(json!({
        "schema": SCHEMA,
        "tool": { "plugin": PLUGIN_NAME, "command": command, "status": "succeeded", "details": details },
        "artifacts": { "items": artifacts },
    }))
}

async fn retake(request: &ToolRequest, output_dir: &Path, binary: &Path) -> Result<Value> {
    let inputs: RetakeInputs = typed(request, output_dir)?;
    let source_has_sound = mp4_audio::has_sound(Path::new(&inputs.source))?;
    let keep_sound = inputs.keep_sound && source_has_sound;
    let output = output_dir.join("retake.mp4");
    run_mere_run(
        binary,
        retake_args(&inputs, keep_sound, &output)?,
        "the retake",
    )
    .await?;
    if !source_has_sound {
        // The runtime always writes sound; a silent take stays silent.
        mp4_audio::silence(&output)?;
    }
    let sound = match (source_has_sound, keep_sound) {
        (false, _) => "silent",
        (true, true) => "kept",
        (true, false) => "new",
    };
    finished(
        RETAKE_COMMAND,
        json!({ "sound": sound }),
        vec![artifact(&output, "retake.mp4", "video", "Retake")],
    )
}

async fn sharpen(request: &ToolRequest, output_dir: &Path, binary: &Path) -> Result<Value> {
    let inputs: SharpenInputs = typed(request, output_dir)?;
    let output = output_dir.join("sharp.png");
    run_mere_run(binary, sharpen_args(&inputs, &output)?, "sharpening").await?;
    finished(
        SHARPEN_COMMAND,
        json!({ "scale": inputs.scale, "creativity": inputs.creativity }),
        vec![artifact(&output, "sharp.png", "image", "Sharper picture")],
    )
}

/// The joints and faces of everyone in a picture, as `people` reads them.
pub(crate) async fn joints_in(image: &Path, output_dir: &Path, binary: &Path) -> Result<String> {
    let found = output_dir.join("people.json");
    let mut command = args(["vision", "pose"]);
    command.push(image.into());
    command.extend(args(["--no-hands"]));
    push(&mut command, "--json-output", &found);
    run_mere_run(binary, command, "finding the people").await?;
    let joints = tokio::fs::read_to_string(&found).await.unwrap_or_default();
    let _ = tokio::fs::remove_file(&found).await;
    Ok(joints)
}

/// Who is in the picture. Not finding out is no reason to fail: the layer model
/// then chooses for itself.
async fn people_in(image: &str, output_dir: &Path, binary: &Path) -> Vec<people::Area> {
    match joints_in(Path::new(image), output_dir, binary).await {
        Ok(joints) => people::nearest_first(&joints).unwrap_or_default(),
        Err(error) => {
            eprintln!("film: {error}");
            Vec::new()
        }
    }
}

async fn layers(request: &ToolRequest, output_dir: &Path, binary: &Path) -> Result<Value> {
    let inputs: LayersInputs = typed(request, output_dir)?;
    let directory = output_dir.join("layers");
    let people = match inputs.layer_count {
        Some(_) => Vec::new(),
        None => people_in(&inputs.image, output_dir, binary).await,
    };
    let (command, count) = layers_args(&inputs, &people, &directory)?;
    run_mere_run(binary, command, "splitting the picture").await?;
    let items = (1..=count)
        .map(|index| {
            let name = format!("layer-{index:02}.png");
            let label = format!("Layer {index}, front to back");
            artifact(&directory.join(&name), &name, "layer", &label)
        })
        .collect();
    finished(
        LAYERS_COMMAND,
        json!({ "order": "front-to-back", "layer_count": count, "people": people.len() }),
        items,
    )
}

async fn sound(request: &ToolRequest, output_dir: &Path, binary: &Path) -> Result<Value> {
    let inputs: SoundInputs = typed(request, output_dir)?;
    let output = output_dir.join("sound.wav");
    run_mere_run(binary, sound_args(&inputs, &output)?, "making the sound").await?;
    finished(
        SOUND_COMMAND,
        json!({ "model": FULL_VIDEO_MODEL }),
        vec![artifact(&output, "sound.wav", "audio", "Sound")],
    )
}

async fn camera(request: &ToolRequest, output_dir: &Path, binary: &Path) -> Result<Value> {
    let inputs: world_move::MoveInputs = typed(request, output_dir)?;
    let made = world_move::run(&inputs, output_dir, binary, WORLD_MODEL, WORLD_BASE_MODEL).await?;
    finished(
        CAMERA_COMMAND,
        json!({ "seconds": made.seconds }),
        vec![
            artifact(&made.video, "move.mp4", "video", "Camera move"),
            artifact(
                &made.last_frame,
                "last-frame.png",
                "image",
                "Where the camera stops",
            ),
        ],
    )
}

async fn perform(request: &ToolRequest, output_dir: &Path, binary: &Path) -> Result<Value> {
    let inputs: performance::PerformInputs = typed(request, output_dir)?;
    let made = performance::run(&inputs, output_dir, binary).await?;
    let items = made
        .files
        .iter()
        .map(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            artifact(path, &name, "audio", "Performed lines")
        })
        .collect();
    finished(&request.command, made.details, items)
}

async fn talk(request: &ToolRequest, output_dir: &Path, binary: &Path) -> Result<Value> {
    let inputs: film_talk::TalkInputs = typed(request, output_dir)?;
    let made = film_talk::run(&inputs, output_dir, binary).await?;
    let video = artifact(&made.video, "talk.mp4", "video", "Take with people talking");
    finished(TALK_COMMAND, made.details, vec![video])
}

pub async fn run(request: &ToolRequest, output_dir: &Path) -> Result<Value> {
    run_with_binary(request, output_dir, &resolve_mere_run_binary().await).await
}

async fn run_with_binary(request: &ToolRequest, output_dir: &Path, binary: &Path) -> Result<Value> {
    match request.command.as_str() {
        RETAKE_COMMAND => retake(request, output_dir, binary).await,
        SHARPEN_COMMAND => sharpen(request, output_dir, binary).await,
        LAYERS_COMMAND => layers(request, output_dir, binary).await,
        SOUND_COMMAND => sound(request, output_dir, binary).await,
        CAMERA_COMMAND => camera(request, output_dir, binary).await,
        TALK_COMMAND => talk(request, output_dir, binary).await,
        PERFORM_COMMAND | CAST_COMMAND => perform(request, output_dir, binary).await,
        other => Err(anyhow!("unsupported film command: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn models(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_string()).collect()
    }

    fn strings(args: Vec<OsString>) -> Vec<String> {
        args.into_iter()
            .map(|arg| arg.into_string().expect("utf-8"))
            .collect()
    }

    /// A request's inputs alone, for tests of what they turn into. No file is looked at.
    fn understood<T: Asked>(request: &ToolRequest) -> Result<T> {
        Ok(serde_json::from_value(request.inputs.clone())?)
    }

    fn request(command: &str, inputs: Value) -> ToolRequest {
        serde_json::from_value(json!({
            "plugin": PLUGIN_NAME, "command": command, "inputs": inputs
        }))
        .expect("request")
    }

    #[test]
    fn advertises_only_what_the_installed_models_can_do() {
        assert!(capability(&[]).commands.is_empty());
        assert_eq!(capability(&[]).name, PLUGIN_NAME);
        assert_eq!(
            capability(&models(&[RETAKE_MODEL])).commands,
            vec![RETAKE_COMMAND]
        );
        assert_eq!(
            capability(&models(&[FULL_VIDEO_MODEL])).commands,
            vec![RETAKE_COMMAND, SOUND_COMMAND]
        );
        // A camera move needs both of its models.
        // mere.run 1.0 gave the transcriber a longer name.
        for hearing in ["speech-asr-parakeet-tdt-0.6b-v3", "speech-asr-parakeet"] {
            let speaking = models(&[performance::SPEECH_MODEL, hearing]);
            assert_eq!(capability(&speaking).commands, [PERFORM_COMMAND]);
        }
        assert!(capability(&models(&[WORLD_MODEL])).commands.is_empty());
        let everything: Vec<_> = REQUIREMENTS
            .iter()
            .flat_map(|(_, groups)| groups.iter().flat_map(|group| group.iter()))
            .map(|model| (*model).to_string())
            .collect();
        let mut all = COMMANDS.to_vec();
        all.retain(|command| *command != TALK_COMMAND || cfg!(target_os = "macos"));
        assert_eq!(capability(&everything).commands, all);
        assert_eq!(
            capability(&models(&[WORLD_MODEL, WORLD_BASE_MODEL])).commands,
            vec![CAMERA_COMMAND]
        );
    }

    #[test]
    fn a_retake_keeps_the_sound_and_puts_the_words_last() {
        let inputs: RetakeInputs = understood(&request(
            RETAKE_COMMAND,
            json!({
                "source": "/in/take.mp4", "prompt": "--she looks up",
                "start_seconds": 1.5, "end_seconds": 3, "seed": 7
            }),
        ))
        .expect("inputs");
        let args = strings(retake_args(&inputs, true, Path::new("/out/retake.mp4")).expect("args"));
        assert_eq!(
            args,
            [
                "video",
                "retake",
                "--source",
                "/in/take.mp4",
                "--start-time",
                "1.5",
                "--end-time",
                "3",
                "--model",
                RETAKE_MODEL,
                "--output",
                "/out/retake.mp4",
                "--seed",
                "7",
                "--preserve-audio",
                "--quiet",
                "--",
                "--she looks up"
            ]
        );
    }

    #[test]
    fn a_retake_refuses_a_backwards_moment_no_words_and_other_models() {
        for inputs in [
            json!({ "source": "a", "prompt": "x", "start_seconds": 3, "end_seconds": 1 }),
            json!({ "source": "a", "prompt": "x", "start_seconds": -1, "end_seconds": 1 }),
            json!({ "source": "a", "prompt": "  ", "start_seconds": 0, "end_seconds": 1 }),
            json!({ "source": "a", "prompt": "x", "start_seconds": 0, "end_seconds": 1, "model": "/tmp/other" }),
        ] {
            let inputs: RetakeInputs = understood(&request(RETAKE_COMMAND, inputs)).expect("typed");
            assert!(retake_args(&inputs, true, Path::new("/out.mp4")).is_err());
        }
    }

    #[test]
    fn sharpening_and_layers_stay_inside_what_the_models_take() {
        let sharpen: SharpenInputs = understood(&request(
            SHARPEN_COMMAND,
            json!({ "image": "/in/board.png" }),
        ))
        .expect("typed");
        assert_eq!(
            strings(sharpen_args(&sharpen, Path::new("/out/sharp.png")).expect("args")),
            [
                "image",
                "upscale",
                "/in/board.png",
                "--scale",
                "2",
                "--creativity",
                "2",
                "--output",
                "/out/sharp.png",
                "--quiet"
            ]
        );
        let odd: SharpenInputs = understood(&request(
            SHARPEN_COMMAND,
            json!({ "image": "a", "scale": 3 }),
        ))
        .expect("typed");
        assert!(sharpen_args(&odd, Path::new("/out.png")).is_err());

        let layers: LayersInputs = understood(&request(
            LAYERS_COMMAND,
            json!({ "image": "/in/board.png", "layer_count": 4, "seed": 3 }),
        ))
        .expect("typed");
        assert_eq!(
            strings(
                layers_args(&layers, &[], Path::new("/out/layers"))
                    .expect("args")
                    .0
            ),
            [
                "image",
                "decompose",
                "/in/board.png",
                "--num-layers",
                "4",
                "--resolution",
                "1024",
                "--seed",
                "3",
                "--output-dir",
                "/out/layers"
            ]
        );
        let many: LayersInputs = understood(&request(
            LAYERS_COMMAND,
            json!({ "image": "a", "layer_count": 9 }),
        ))
        .expect("typed");
        assert!(layers_args(&many, &[], Path::new("/out")).is_err());
        let open: LayersInputs =
            understood(&request(LAYERS_COMMAND, json!({ "image": "/in/a.png" }))).expect("typed");
        let (command, count) = layers_args(
            &open,
            &[[0, 10, 500, 999], [600, 100, 900, 800]],
            Path::new("/out"),
        )
        .expect("args");
        let command = strings(command).join(" ");
        assert_eq!(count, 3);
        assert!(
            command.contains("--box 0,10,500,999,person --box 600,100,900,800,person")
                && !command.contains("--num-layers"),
            "{command}"
        );
        assert_eq!(
            layers_args(&open, &[], Path::new("/out")).expect("args").1,
            2
        );
    }

    #[test]
    fn a_sound_is_made_with_ltx_and_has_a_length() {
        let inputs: SoundInputs = understood(&request(
            SOUND_COMMAND,
            json!({ "prompt": "rain on glass", "duration_seconds": 4.5 }),
        ))
        .expect("typed");
        assert_eq!(
            strings(sound_args(&inputs, Path::new("/out/sound.wav")).expect("args")),
            [
                "audio",
                "generate",
                "--model",
                FULL_VIDEO_MODEL,
                "--duration",
                "4.5",
                "--output",
                "/out/sound.wav",
                "--",
                "rain on glass"
            ]
        );
        let long: SoundInputs = understood(&request(
            SOUND_COMMAND,
            json!({ "prompt": "rain", "duration_seconds": 45 }),
        ))
        .expect("typed");
        assert!(sound_args(&long, Path::new("/out.wav")).is_err());
        let open: SoundInputs =
            understood(&request(SOUND_COMMAND, json!({ "prompt": "rain" }))).expect("typed");
        let args = strings(sound_args(&open, Path::new("/out.wav")).expect("args"));
        assert!(!args.contains(&"--duration".to_string()));
    }

    #[test]
    fn unknown_inputs_and_commands_are_refused() {
        let error = typed::<SharpenInputs>(
            &request(
                SHARPEN_COMMAND,
                json!({ "image": "a", "model_path": "/tmp/other" }),
            ),
            Path::new("/tmp"),
        )
        .expect_err("refused");
        assert!(error.to_string().starts_with("invalid"), "{error}");
    }

    #[test]
    fn a_failure_is_reported_in_the_runtimes_own_words() {
        let stderr = b"Engine: native LTX 2.5 Retake\nError: Inference was not started because only 7.24 GB of disk space is available.\n";
        assert_eq!(
            failure_reason(b"", stderr),
            "Inference was not started because only 7.24 GB of disk space is available."
        );
        assert_eq!(failure_reason(b"plain", b""), "plain");
        assert_eq!(failure_reason(b"", &[b'x'; 2000]).len(), 600);
    }

    #[tokio::test]
    async fn a_file_the_runtime_did_not_write_is_a_failure() {
        let missing = artifact(
            Path::new("/nope/retake.mp4"),
            "retake.mp4",
            "video",
            "Retake",
        );
        assert!(finished(RETAKE_COMMAND, json!({}), vec![missing]).is_err());
        assert!(run(&request("make_coffee", json!({})), Path::new("/tmp"))
            .await
            .is_err());
    }

    #[cfg(unix)]
    fn workspace(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("film-tools-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("inputs")).expect("workspace");
        root
    }

    /// A stand-in for mere.run that notes its arguments and copies a file out.
    #[cfg(unix)]
    fn stand_in(root: &Path, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join("mere.run");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{0}/args.txt'\nout=''\nprev=''\nfor arg in \"$@\"; do\n  case \"$prev\" in --output|--output-dir) out=\"$arg\";; esac\n  prev=\"$arg\"\ndone\n{body}\n",
            root.display()
        );
        std::fs::write(&path, script).expect("script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("mode");
        path
    }

    #[cfg(unix)]
    async fn retake_a_take(name: &str, sound: bool, keep: bool) -> (Value, String, bool) {
        let root = workspace(name);
        let source = root.join("inputs/take.mp4");
        std::fs::write(&source, crate::mp4_audio::tests::take(sound)).expect("take");
        // The runtime always writes a sound track, whatever it was given.
        std::fs::write(root.join("made.mp4"), crate::mp4_audio::tests::take(true)).expect("made");
        let binary = stand_in(&root, &format!("cp '{}/made.mp4' \"$out\"", root.display()));
        let manifest = run_with_binary(
            &request(
                RETAKE_COMMAND,
                json!({ "source": source, "prompt": "she looks up", "start_seconds": 1, "end_seconds": 2, "keep_sound": keep }),
            ),
            &root,
            &binary,
        )
        .await
        .expect("retake");
        let args = std::fs::read_to_string(root.join("args.txt")).expect("args");
        let has_sound = mp4_audio::has_sound(&root.join("retake.mp4")).expect("readable");
        let _ = std::fs::remove_dir_all(root);
        (manifest, args, has_sound)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_silent_take_stays_silent_and_a_kept_sound_is_asked_for() {
        let (manifest, args, has_sound) = retake_a_take("silent", false, true).await;
        assert_eq!(manifest["tool"]["details"]["sound"], "silent");
        assert!(!args.contains("--preserve-audio") && !has_sound);

        let (manifest, args, has_sound) = retake_a_take("kept", true, true).await;
        assert_eq!(manifest["tool"]["details"]["sound"], "kept");
        assert!(args.contains("--preserve-audio") && has_sound);

        let (manifest, args, has_sound) = retake_a_take("new", true, false).await;
        assert_eq!(manifest["tool"]["details"]["sound"], "new");
        assert!(!args.contains("--preserve-audio") && has_sound);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn layers_come_back_front_to_back_and_a_missing_one_fails() {
        let root = workspace("layers");
        let joints = json!([
            { "name": "head_joint", "confidence": 1, "x": 0.5, "y": 0.8 },
            { "name": "neck_1_joint", "confidence": 1, "x": 0.5, "y": 0.6 }
        ]);
        let body = json!({ "kind": "body", "points": joints });
        std::fs::write(
            root.join("two.json"),
            json!({ "imageWidth": 16, "imageHeight": 9, "subjects": [body, body] }).to_string(),
        )
        .expect("landmarks");
        // Two people and the place behind them.
        let binary = stand_in(
            &root,
            &format!(
                "if [ \"$1\" = vision ]; then for last; do :; done; cp '{}/two.json' \"$last\"; exit; fi\nmkdir -p \"$out\"; for n in 01 02 03; do echo x > \"$out/layer-$n.png\"; done",
                root.display()
            ),
        );
        let image = root.join("inputs/board.png");
        std::fs::write(&image, b"x").expect("board");
        let made = run_with_binary(
            &request(LAYERS_COMMAND, json!({ "image": image })),
            &root,
            &binary,
        )
        .await
        .expect("layers");
        let names: Vec<_> = made["artifacts"]["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["name"].as_str().expect("name").to_string())
            .collect();
        assert_eq!(names, ["layer-01.png", "layer-02.png", "layer-03.png"]);
        assert_eq!(made["tool"]["details"]["people"], 2);
        assert!(!root.join("people.json").exists());
        let short = run_with_binary(
            &request(LAYERS_COMMAND, json!({ "image": image, "layer_count": 4 })),
            &root,
            &binary,
        )
        .await;
        assert!(short.is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn only_files_sent_with_the_request_are_read() {
        let root = workspace("delivered");
        let inputs = root.join("inputs");
        std::fs::write(root.join("private.wav"), b"x").expect("file");
        std::fs::write(inputs.join("000-board.png"), b"x").expect("file");
        std::os::unix::fs::symlink(root.join("private.wav"), inputs.join("link.wav"))
            .expect("link");
        let binary = stand_in(&root, "touch \"$0.started\"");
        let sent = inputs.join("000-board.png");
        assert!(only_delivered_files(&[sent.to_str().expect("path")], &inputs).is_ok());
        assert!(only_delivered_files(&[], &root.join("none")).is_ok());
        for path in [
            root.join("private.wav"),
            inputs.join("../private.wav"),
            inputs.join("link.wav"),
            inputs.join("gone.png"),
            inputs.clone(),
            "/dev/zero".into(),
        ] {
            let scenes = json!([{ "lines": [{ "speaker": "a", "text": "Hello." }] }]);
            // The same request can be written with names or as plain lists.
            for (command, asked) in [
                (LAYERS_COMMAND, json!({ "image": path })),
                (SHARPEN_COMMAND, json!({ "image": path })),
                (SHARPEN_COMMAND, json!([path, 2, 2])),
                (
                    RETAKE_COMMAND,
                    json!({ "source": path, "prompt": "she looks up", "start_seconds": 1, "end_seconds": 2 }),
                ),
                (
                    RETAKE_COMMAND,
                    json!([path, "she looks up", 1, 2, true, null, null]),
                ),
                (
                    CAMERA_COMMAND,
                    json!({ "image": path, "prompt": "a harbour", "moves": ["forward"], "seconds": 5, "width": 1280, "height": 704 }),
                ),
                (
                    PERFORM_COMMAND,
                    json!({ "scenes": scenes, "voices": [{ "speaker": "a", "text": "b", "audio": path }] }),
                ),
                (
                    PERFORM_COMMAND,
                    json!({ "scenes": scenes, "voices": [["a", path, "b"]] }),
                ),
                (PERFORM_COMMAND, json!([scenes, [["a", path, "b"]], 0])),
                (
                    TALK_COMMAND,
                    json!({ "image": sent, "sound": sent, "width": 1024, "height": 576, "seconds": 3, "talking": "a", "heard": "a", "quiet": "a",
                        "people": [{ "name": "a", "look": "", "says": { "sound": path, "words": "b" } }] }),
                ),
            ] {
                let error = run_with_binary(&request(command, asked.clone()), &root, &binary)
                    .await
                    .expect_err("refused");
                assert_eq!(
                    error.to_string(),
                    "film work can only use files sent with the request",
                    "{asked}"
                );
            }
        }
        assert!(!root.join("mere.run.started").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Runs one request with the models on this machine:
    /// `FILM_REQUEST=request.json FILM_OUT=folder cargo test really_run -- --ignored`
    #[tokio::test]
    #[ignore = "needs mere.run, its models and minutes of time"]
    async fn really_run_a_request_with_the_installed_models() {
        let (Ok(request), Ok(out)) = (std::env::var("FILM_REQUEST"), std::env::var("FILM_OUT"))
        else {
            panic!("set FILM_REQUEST and FILM_OUT");
        };
        let request: ToolRequest =
            serde_json::from_slice(&std::fs::read(request).expect("request")).expect("request");
        std::fs::create_dir_all(&out).expect("folder");
        let manifest = run(&request, Path::new(&out)).await.expect("made");
        let text = serde_json::to_string_pretty(&manifest).expect("manifest");
        std::fs::write(Path::new(&out).join("manifest.json"), text).expect("manifest");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refusal_reaches_the_person_who_asked() {
        let root = workspace("refused");
        let binary = stand_in(
            &root,
            "echo 'Error: Inference was not started because only 7.24 GB of disk space is available.' >&2; exit 1",
        );
        let error = run_with_binary(
            &request(
                SOUND_COMMAND,
                json!({ "prompt": "rain", "duration_seconds": 4 }),
            ),
            &root,
            &binary,
        )
        .await
        .expect_err("refused");
        assert_eq!(
            error.to_string(),
            "making the sound failed: Inference was not started because only 7.24 GB of disk space is available."
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
