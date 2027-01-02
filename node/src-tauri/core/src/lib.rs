//! The mere.run node's engine: the Relay connection, the job runners and the
//! film tools. It has no window. The desktop node, the headless Linux node and
//! Animatic for Mac all run this same code, each supplying its own events
//! ([`event_sink::NodeEvents`]) and sign-in ([`relay_auth::RelayAuth`]).

pub mod agent;
mod asr_stream;
mod casting;
mod cut;
pub mod deviceauth;
pub mod event_sink;
mod film_talk;
mod film_tools;
mod graph;
mod graph_custody;
mod hardware;
mod line_finder;
mod lips;
pub mod mererun;
mod model_plan;
mod moving_pictures;
mod mp4_audio;
mod native_video;
mod pcm;
mod people;
mod performance;
mod pitch;
mod pixels;
pub mod plugins;
mod process_activity;
pub mod protocol;
pub mod relay_auth;
mod resident_video;
pub mod runtime_binary;
#[cfg(all(test, unix))]
mod stand_in;
mod talk_plan;
pub mod work_gate;
mod world_move;

/// The engine version the node reports to Relay.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
