//! One camera move through a still place. `world serve` is mere.run's only way
//! to do this, and it is a server: this starts one on loopback with a key only
//! this process knows, asks for a single move, takes the clip and stops it.

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};

use crate::film_tools::{checked_prompt, failure_reason, Asked};

const FPS: f64 = 16.0;
const MIN_SECONDS: f64 = 2.0;
const MAX_SECONDS: f64 = 15.0;
const MAX_MOVES: usize = 12;
const MAX_WIDTH: u32 = 1280;
const MAX_HEIGHT: u32 = 704;
/// The server answers its health check before it loads a model.
const START_TIMEOUT: Duration = Duration::from_secs(60);
const MOVE_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// A killed server is gone in a moment, unless it holds a great deal of memory.
const END_TIMEOUT: Duration = Duration::from_secs(20);
const START_TRIES: usize = 4;
const POLL_EVERY: Duration = Duration::from_secs(2);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveInputs {
    image: String,
    prompt: String,
    /// In order; join two that happen together with `+`: `forward+turn_left`.
    moves: Vec<String>,
    seconds: f64,
    width: u32,
    height: u32,
    #[serde(default)]
    seed: Option<u64>,
}

impl Asked for MoveInputs {
    fn files(&self) -> Vec<&str> {
        vec![&self.image]
    }
}

#[derive(Debug)]
pub struct MadeMove {
    pub video: PathBuf,
    pub last_frame: PathBuf,
    pub seconds: f64,
}

/// The runtime steers with keys: WASD to move, IJKL to look.
fn move_key(name: &str) -> Result<char> {
    Ok(match name.trim() {
        "forward" => 'w',
        "back" => 's',
        "left" => 'a',
        "right" => 'd',
        "look_up" => 'i',
        "look_down" => 'k',
        "turn_left" => 'j',
        "turn_right" => 'l',
        other => return Err(anyhow!("unknown camera move: {other}")),
    })
}

fn action(step: &str) -> Result<String> {
    let mut keys = String::new();
    for name in step.split('+') {
        let key = move_key(name)?;
        let opposite = match key {
            'w' => 's',
            's' => 'w',
            'a' => 'd',
            'd' => 'a',
            'i' => 'k',
            'k' => 'i',
            'j' => 'l',
            _ => 'j',
        };
        if keys.contains(opposite) {
            return Err(anyhow!("a camera cannot go both ways at once: {step}"));
        }
        if !keys.contains(key) {
            keys.push(key);
        }
    }
    Ok(keys)
}

/// The runtime counts in groups of three latent frames, each four frames long.
fn latent_frames(seconds: f64) -> u32 {
    let wanted = ((seconds * FPS - 1.0) / 4.0 + 1.0) / 3.0;
    let groups = wanted.round().clamp(1.0, 63.0);
    // Clamped above, so this is a small whole number.
    groups as u32 * 3
}

fn seconds_for(latent: u32) -> f64 {
    f64::from((latent - 1) * 4 + 1) / FPS
}

fn rollout(inputs: &MoveInputs, output: &Path) -> Result<(Value, f64)> {
    let prompt = checked_prompt(&inputs.prompt)?;
    if inputs.moves.is_empty() || inputs.moves.len() > MAX_MOVES {
        return Err(anyhow!("a camera move has 1 to {MAX_MOVES} steps"));
    }
    if !(MIN_SECONDS..=MAX_SECONDS).contains(&inputs.seconds) {
        return Err(anyhow!(
            "a camera move can be {MIN_SECONDS} to {MAX_SECONDS} seconds long"
        ));
    }
    let fits = |value: u32, max: u32| value > 0 && value <= max && value.is_multiple_of(32);
    if !fits(inputs.width, MAX_WIDTH) || !fits(inputs.height, MAX_HEIGHT) {
        return Err(anyhow!(
            "a camera move is at most {MAX_WIDTH} by {MAX_HEIGHT}, in steps of 32"
        ));
    }
    let actions = inputs
        .moves
        .iter()
        .map(|step| action(step))
        .collect::<Result<Vec<_>>>()?;
    let latent = latent_frames(inputs.seconds);
    let body = json!({
        "prompt": prompt,
        "action_seq": actions,
        "action_speed_list": vec![1; actions.len()],
        "source_image": inputs.image,
        "output": output.to_string_lossy(),
        "width": inputs.width,
        "height": inputs.height,
        "num_output_frames": latent,
        "seed": inputs.seed.unwrap_or(42),
        "fps": FPS as u32,
    });
    Ok((body, seconds_for(latent)))
}

/// A server for one move. Dropping it stops the server, so a cancelled or
/// failed move never leaves a model holding the Mac's memory.
/// Runs a server that ends when this process does, however that happens. The
/// shell holds a pipe from here, and once that closes because the app is gone, it
/// stops the server. A server that stops by itself ends the shell too, which is
/// how that is noticed.
const WHILE_HELD: &str = r#"exec 3<&0
"$@" 3<&- </dev/null &
server=$!
(
  cat <&3 >/dev/null
  kill "$server" 2>/dev/null
  for wait in 1 2 3 4 5 6 7 8 9 10; do
    kill -0 "$server" 2>/dev/null || exit
    sleep 0.5
  done
  kill -9 "$server" 2>/dev/null
) >/dev/null 2>&1 &
exec 3<&-
wait "$server""#;

fn while_held(binary: &Path) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", WHILE_HELD, "world-serve"])
        .arg(binary)
        .stdin(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    command
}

struct WorldServer {
    child: Child,
    /// The shell, the server and whatever that starts are one process group.
    #[cfg(unix)]
    group: Option<i32>,
    log: PathBuf,
    base: String,
    key: String,
    client: reqwest::Client,
}

/// Whether anyone in a process group is left. One that was stopped and is still
/// giving its memory back may not be asked, and that is an answer too.
#[cfg(unix)]
fn is_there(group: i32) -> bool {
    let answer = unsafe { libc::killpg(group, 0) };
    answer == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Closing the pipe is not enough here: a program started at the same moment can
/// have been handed its other end by the system, and would keep the server alive.
impl Drop for WorldServer {
    fn drop(&mut self) {
        self.kill();
    }
}

impl WorldServer {
    fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(group) = self.group.take() {
            // The shell's watcher lives until the pipe closes, so the number is still this group's.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
    }

    /// Stops the server and waits until the system has taken it down. Its memory is
    /// wanted for the next piece of work, and the shell can be gone before it is.
    async fn end(mut self) {
        #[cfg(unix)]
        let group = self.group;
        self.kill();
        let _ = self.child.wait().await;
        #[cfg(unix)]
        if let Some(group) = group {
            let deadline = tokio::time::Instant::now() + END_TIMEOUT;
            while is_there(group) && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }

    /// Another program can take the port that was found free before the server
    /// does. Then it is started on another one.
    async fn start(
        output_dir: &Path,
        binary: &Path,
        model: &str,
        base_model: &str,
    ) -> Result<Self> {
        for _ in 1..START_TRIES {
            match Self::start_once(output_dir, binary, model, base_model).await {
                Err(error) if port_was_taken(&error) => {}
                settled => return settled,
            }
        }
        Self::start_once(output_dir, binary, model, base_model).await
    }

    async fn start_once(
        output_dir: &Path,
        binary: &Path,
        model: &str,
        base_model: &str,
    ) -> Result<Self> {
        let port = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await?
            .local_addr()?
            .port();
        let key = random_key()?;
        let log = output_dir.join("world.log");
        let child = while_held(binary)
            .args(["world", "serve", "--host", "127.0.0.1", "--port"])
            .arg(port.to_string())
            .args([
                "--backend",
                "dreamx",
                "--model",
                model,
                "--base-model",
                base_model,
            ])
            .arg("--state-directory")
            .arg(output_dir.join("world-state"))
            // In the environment, not the arguments: those are visible to every process.
            .env("MERERUN_API_KEY", &key)
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log)?)
            .spawn()?;
        let mut server = Self {
            #[cfg(unix)]
            group: child.id().and_then(|id| i32::try_from(id).ok()),
            child,
            log,
            base: format!("http://127.0.0.1:{port}"),
            key,
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(120))
                .build()?,
        };
        server.wait_until_up().await?;
        Ok(server)
    }

    fn stopped(&mut self) -> Result<()> {
        if self.child.try_wait()?.is_none() {
            return Ok(());
        }
        let log = std::fs::read(&self.log).unwrap_or_default();
        Err(anyhow!(
            "the camera move failed: {}",
            failure_reason(b"", &log)
        ))
    }

    async fn wait_until_up(&mut self) -> Result<()> {
        let deadline = tokio::time::Instant::now() + START_TIMEOUT;
        loop {
            self.stopped()?;
            let health = self
                .client
                .get(format!("{}/health", self.base))
                .send()
                .await;
            if health.is_ok_and(|response| response.status().is_success()) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!("the camera move did not start in time"));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn json(&self, request: reqwest::RequestBuilder) -> Result<Value> {
        let response = request.bearer_auth(&self.key).send().await?;
        let ok = response.status().is_success();
        let body: Value = response
            .json()
            .await
            .context("the camera move returned something unreadable")?;
        if ok {
            return Ok(body);
        }
        let reason = body.get("error").and_then(Value::as_str);
        Err(anyhow!(
            "the camera move was refused: {}",
            reason.unwrap_or("no reason given")
        ))
    }

    /// Ask for the move and wait for it; returns the finished job's id.
    async fn make(&mut self, body: &Value) -> Result<String> {
        let url = format!("{}/v1/world/session/rollouts", self.base);
        let started = self.json(self.client.post(url).json(body)).await?;
        let id = started
            .get("job_id")
            .and_then(Value::as_str)
            .filter(|id| id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
            .ok_or_else(|| anyhow!("the camera move returned no job"))?
            .to_string();
        let deadline = tokio::time::Instant::now() + MOVE_TIMEOUT;
        loop {
            self.stopped()?;
            let job = self
                .json(self.client.get(format!("{}/v1/world/jobs/{id}", self.base)))
                .await?;
            match job.get("status").and_then(Value::as_str) {
                Some("completed") => return Ok(id),
                Some("failed" | "cancelled") => {
                    let reason = job.get("error").and_then(Value::as_str);
                    return Err(anyhow!(
                        "the camera move failed: {}",
                        reason.unwrap_or("no reason given")
                    ));
                }
                _ if tokio::time::Instant::now() >= deadline => {
                    return Err(anyhow!("the camera move took longer than an hour"));
                }
                _ => tokio::time::sleep(POLL_EVERY).await,
            }
        }
    }

    async fn save(&self, id: &str, asset: &str, path: &Path) -> Result<()> {
        let response = self
            .client
            .get(format!("{}/v1/world/jobs/{id}/media/{asset}", self.base))
            .bearer_auth(&self.key)
            .send()
            .await?
            .error_for_status()?;
        tokio::fs::write(path, response.bytes().await?).await?;
        Ok(())
    }
}

fn port_was_taken(error: &anyhow::Error) -> bool {
    error
        .to_string()
        .to_lowercase()
        .contains("address already in use")
}

fn random_key() -> Result<String> {
    use std::io::Read;
    let mut bytes = [0_u8; 24];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub async fn run(
    inputs: &MoveInputs,
    output_dir: &Path,
    binary: &Path,
    model: &str,
    base_model: &str,
) -> Result<MadeMove> {
    let (body, seconds) = rollout(inputs, &output_dir.join("rollout.mp4"))?;
    let mut server = WorldServer::start(output_dir, binary, model, base_model).await?;
    let id = server.make(&body).await?;
    let made = MadeMove {
        video: output_dir.join("move.mp4"),
        last_frame: output_dir.join("last-frame.png"),
        seconds,
    };
    server.save(&id, "output", &made.video).await?;
    server.save(&id, "terminal-frame", &made.last_frame).await?;
    server.end().await;
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(value: Value) -> MoveInputs {
        let mut base = json!({
            "image": "/in/place.png", "prompt": "the same harbour", "moves": ["forward"],
            "seconds": 5, "width": 1280, "height": 704
        });
        for (key, value) in value.as_object().expect("object") {
            base[key] = value.clone();
        }
        serde_json::from_value(base).expect("inputs")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_group_is_there_until_the_last_of_it_is_gone() {
        let mut child = Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("sleep");
        let group = i32::try_from(child.id().expect("running")).expect("number");
        assert!(is_there(group));
        // Stopped and not yet taken down: the system may answer that it cannot be asked.
        unsafe { libc::killpg(group, libc::SIGKILL) };
        assert!(is_there(group));
        let _ = child.wait().await;
        assert!(!is_there(group));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_server_ends_when_it_is_let_go_and_its_own_end_is_noticed() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("world-held-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("folder");
        let script = |name: &str, body: &str| {
            let path = root.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("mode");
            path
        };
        let pid = root.join("pid");
        let server = script(
            "serve",
            &format!("echo $$ > '{}'; exec sleep 60", pid.display()),
        );
        let child = while_held(&server).spawn().expect("started");
        let alive = || {
            let id = std::fs::read_to_string(&pid).unwrap_or_default();
            !id.trim().is_empty()
                && std::process::Command::new("kill")
                    .args(["-0", id.trim()])
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success())
        };
        let within = |wanted: bool| async move {
            // Other tests start programs too, and one of those can hold the pipe until it ends.
            for _ in 0..300 {
                if alive() == wanted {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            false
        };
        assert!(within(true).await, "it runs");
        // As when the app is gone: nothing is called, the pipe just closes.
        drop(child);
        assert!(within(false).await, "it ended");

        let mut brief = while_held(&script("brief", "exit 3"))
            .spawn()
            .expect("started");
        let held = brief.stdin.take();
        let ended = tokio::time::timeout(Duration::from_secs(5), brief.wait()).await;
        assert_eq!(ended.expect("noticed").expect("status").code(), Some(3));
        drop(held);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn plain_moves_become_the_runtimes_keys() {
        assert_eq!(action("forward").expect("key"), "w");
        assert_eq!(action("forward+turn_left").expect("keys"), "wj");
        assert_eq!(action("look_up + left").expect("keys"), "ia");
        assert!(action("forward+back").is_err());
        assert!(action("turn_left+turn_right").is_err());
        assert!(action("sideways").is_err());
        assert!(action("").is_err());
    }

    #[test]
    fn the_length_lands_on_a_whole_group_near_what_was_asked() {
        assert_eq!(latent_frames(5.0), 21);
        for seconds in [2.0, 3.0, 5.0, 8.0, 12.0, 15.0] {
            let latent = latent_frames(seconds);
            assert_eq!(latent % 3, 0);
            assert!((seconds_for(latent) - seconds).abs() <= 0.4, "{seconds}");
        }
    }

    #[test]
    fn a_move_is_asked_for_exactly() {
        let (body, seconds) = rollout(
            &inputs(json!({ "moves": ["forward", "forward+turn_right"], "seed": 9 })),
            Path::new("/out/rollout.mp4"),
        )
        .expect("rollout");
        assert_eq!(body["action_seq"], json!(["w", "wl"]));
        assert_eq!(body["action_speed_list"], json!([1, 1]));
        assert_eq!(body["num_output_frames"], 21);
        assert_eq!(body["seed"], 9);
        assert!((seconds - 81.0 / 16.0).abs() < 1e-9);
    }

    #[test]
    fn a_move_out_of_range_is_refused() {
        for change in [
            json!({ "moves": [] }),
            json!({ "seconds": 60 }),
            json!({ "seconds": 0 }),
            json!({ "width": 1920 }),
            json!({ "height": 700 }),
            json!({ "prompt": " " }),
        ] {
            assert!(
                rollout(&inputs(change.clone()), Path::new("/o")).is_err(),
                "{change}"
            );
        }
    }

    #[test]
    fn each_server_gets_its_own_key() {
        let first = random_key().expect("key");
        assert_eq!(first.len(), 48);
        assert_ne!(first, random_key().expect("key"));
    }

    /// A stand-in for `mere.run world serve` with the replies the real one gives.
    #[cfg(unix)]
    const SERVER: &str = r#"#!/usr/bin/env python3
import json, os, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
key = "Bearer " + os.environ["MERERUN_API_KEY"]
if key.split()[1] in sys.argv: sys.exit("the key must not be an argument")
open(os.path.join(os.path.dirname(sys.argv[0]), "pid"), "w").write(str(os.getpid()))
JOB = "0F8FAD5B-D9CB-469F-A165-70867728950E"
polls = 0
class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def reply(self, status, body, kind="application/json"):
        body = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(status); self.send_header("content-type", kind)
        self.send_header("content-length", str(len(body))); self.end_headers(); self.wfile.write(body)
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        if self.headers.get("authorization") != key: return self.reply(401, {"error": "no key"})
        if body["prompt"] == "refuse": return self.reply(400, {"error": "DreamX rollout prompt must not be empty."})
        self.reply(202, {"job_id": JOB, "status": "queued"})
    def do_GET(self):
        global polls
        if self.path == "/health": return self.reply(200, {"status": "ok"})
        if self.headers.get("authorization") != key: return self.reply(401, {"error": "no key"})
        if self.path.endswith("/media/output"): return self.reply(200, b"movie", "video/mp4")
        if self.path.endswith("/media/terminal-frame"): return self.reply(200, b"frame", "image/png")
        polls += 1
        self.reply(200, {"job_id": JOB, "status": "generating" if polls < 2 else "completed"})
HTTPServer(("127.0.0.1", int(sys.argv[sys.argv.index("--port") + 1])), Handler).serve_forever()
"#;

    #[cfg(unix)]
    fn stand_in(name: &str, script: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("world-move-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("workspace");
        let binary = root.join("mere.run");
        std::fs::write(&binary, script).expect("script");
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).expect("mode");
        (root, binary)
    }

    #[cfg(unix)]
    async fn server_is_gone(root: &Path) -> bool {
        let pid: i32 = std::fs::read_to_string(root.join("pid"))
            .expect("pid")
            .parse()
            .expect("number");
        for _ in 0..50 {
            // Signal 0 only asks whether the process is there.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_move_is_made_saved_and_the_server_stopped() {
        let (root, binary) = stand_in("made", SERVER);
        let made = run(&inputs(json!({})), &root, &binary, "world", "base")
            .await
            .expect("move");
        assert_eq!(std::fs::read(&made.video).expect("video"), b"movie");
        assert_eq!(std::fs::read(&made.last_frame).expect("frame"), b"frame");
        assert!(server_is_gone(&root).await);
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refused_or_abandoned_move_also_stops_the_server() {
        let (root, binary) = stand_in("refused", SERVER);
        let error = run(
            &inputs(json!({ "prompt": "refuse" })),
            &root,
            &binary,
            "world",
            "base",
        )
        .await
        .expect_err("refused");
        assert!(error.to_string().contains("must not be empty"), "{error}");
        assert!(server_is_gone(&root).await);
        let _ = std::fs::remove_file(root.join("pid"));

        let mv = inputs(json!({}));
        let abandoned = run(&mv, &root, &binary, "world", "base");
        let early = tokio::time::timeout(Duration::from_millis(1500), abandoned).await;
        assert!(early.is_err(), "{:?}", early.map(|made| made.err()));
        assert!(server_is_gone(&root).await);
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_port_taken_meanwhile_is_not_the_end_of_it() {
        let taken = "import os, sys\nonce = os.path.join(os.path.dirname(sys.argv[0]), \"once\")\nif not os.path.exists(once):\n    open(once, \"w\").close(); sys.exit(\"Error: Address already in use (errno: 48)\")\n";
        let (root, binary) = stand_in(
            "taken",
            &SERVER.replacen("import json", &format!("{taken}import json"), 1),
        );
        let made = run(&inputs(json!({})), &root, &binary, "world", "base").await;
        assert!(made.is_ok(), "{:?}", made.err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_server_that_will_not_start_says_why() {
        let (root, binary) = stand_in(
            "blocked",
            "#!/bin/sh\necho 'Error: Inference was not started because only 7.18 GB of disk space is available.' >&2\nexit 1\n",
        );
        let error = run(&inputs(json!({})), &root, &binary, "world", "base")
            .await
            .expect_err("blocked");
        assert_eq!(
            error.to_string(),
            "the camera move failed: Inference was not started because only 7.18 GB of disk space is available."
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
