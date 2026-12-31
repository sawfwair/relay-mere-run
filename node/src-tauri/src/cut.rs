//! Cuts the takes of a shot together, everyone and whoever speaks, over one sound.

use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};

use crate::moving_pictures::{Film, Frames, Place, PIXEL_BYTES};
use crate::pixels::Frame;

/// A take, and the frame of the shot it starts in.
pub struct Part {
    pub take: PathBuf,
    pub from: usize,
}

/// A frame of a take at the size of the shot, cut where the shapes differ.
fn sized(data: &[u8], (width, height): (usize, usize), size: (usize, usize)) -> Vec<u8> {
    let place = Place::middle((width, height), size.0 as f64 / size.1 as f64);
    let frame = Frame {
        width,
        height,
        data,
    };
    let colours = frame.piece(place, size);
    let mut found = vec![255; size.0 * size.1 * PIXEL_BYTES];
    for (channel, plane) in colours.iter().enumerate() {
        let (pixels, _) = found.as_chunks_mut::<PIXEL_BYTES>();
        for (pixel, value) in pixels.iter_mut().zip(&plane.data) {
            pixel[channel] = value.round().clamp(0.0, 255.0) as u8;
        }
    }
    found
}

/// Shows each take for as long as it lasts, over the ones before it. Together
/// they have to fill all `count` frames of the shot.
pub fn cut(
    parts: &[Part],
    size: (usize, usize),
    count: usize,
    sound: &Path,
    output: &Path,
    fps: u32,
) -> Result<()> {
    let mut takes = parts
        .iter()
        .map(|part| Frames::open(&part.take))
        .collect::<Result<Vec<_>>>()?;
    let mut film = Film::create(output, size, fps, sound, count as f64 / f64::from(fps))?;
    let (mut frame, mut next) = (Vec::new(), Vec::new());
    for index in 0..count {
        let mut shown = false;
        for (part, take) in parts.iter().zip(&mut takes) {
            if index < part.from || !take.next(&mut next)? {
                continue;
            }
            shown = true;
            if (take.width, take.height) == size {
                std::mem::swap(&mut frame, &mut next);
            } else {
                frame = sized(&next, (take.width, take.height), size);
            }
        }
        if !shown {
            return Err(anyhow!("a take ended early"));
        }
        film.add(&frame)?;
    }
    film.finish()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::pcm::Sound;

    fn grey_at(take: &Path) -> Vec<u8> {
        let (mut frames, mut data, mut found) =
            (Frames::open(take).expect("take"), Vec::new(), vec![]);
        while frames.next(&mut data).expect("frame") {
            found.push(data[(frames.height / 2 * frames.width + frames.width / 2) * PIXEL_BYTES]);
        }
        found
    }

    #[test]
    fn a_take_is_shown_only_while_it_lasts() {
        let root = std::env::temp_dir().join(format!("film-cut-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("directory");
        let file = |name: &str| root.join(name);
        let quiet = Sound {
            rate: 8000,
            samples: vec![0; 16_000],
        };
        std::fs::write(file("sound.wav"), quiet.to_wav()).expect("sound");
        let make = |name: &str, size: (usize, usize), shade: u8, frames: usize| {
            let mut film = Film::create(
                &file(name),
                size,
                24,
                &file("sound.wav"),
                frames as f64 / 24.0,
            )
            .expect("film");
            for _ in 0..frames {
                film.add(&vec![shade; size.0 * size.1 * PIXEL_BYTES])
                    .expect("frame");
            }
            film.finish().expect("made");
            file(name)
        };
        // Everyone is seen from the third frame, after somebody who starts the shot.
        // One take is as large as the shot, and one is not. The last runs past its end.
        let mut parts = vec![
            Part {
                take: make("wide.mp4", (256, 160), 40, 20),
                from: 2,
            },
            Part {
                take: make("first.mp4", (256, 160), 80, 3),
                from: 0,
            },
            Part {
                take: make("one.mp4", (256, 160), 200, 6),
                from: 4,
            },
            Part {
                take: make("two.mp4", (320, 160), 120, 9),
                from: 18,
            },
        ];
        let (sound, output) = (file("sound.wav"), file("cut.mp4"));
        cut(&parts, (256, 160), 24, &sound, &output, 24).expect("cut");
        let near = |shade: u8, wanted: u8| shade.abs_diff(wanted) < 12;
        let found = grey_at(&output);
        assert_eq!(found.len(), 24);
        for (index, shade) in found.into_iter().enumerate() {
            let wanted = match index {
                0..=2 => 80,
                4..=9 => 200,
                18.. => 120,
                _ => 40,
            };
            assert!(near(shade, wanted), "{index}: {shade}, not {wanted}");
        }
        // Nothing is shown where no take is.
        parts.remove(0);
        assert!(cut(&parts, (256, 160), 24, &sound, &output, 24).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
