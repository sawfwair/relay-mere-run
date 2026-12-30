//! Cuts a take of everyone to the close-ups of whoever speaks, over one sound.

use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};

use crate::moving_pictures::{Film, Frames, Place, PIXEL_BYTES};
use crate::pixels::Frame;

/// Someone who talks, filmed alone, and the frame of the shot their take starts in.
pub struct CloseUp {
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

/// How many frames a take has.
pub fn length(take: &Path) -> Result<usize> {
    let (mut frames, mut data, mut count) = (Frames::open(take)?, Vec::new(), 0);
    while frames.next(&mut data)? {
        count += 1;
    }
    Ok(count)
}

/// Shows each close-up for as long as it lasts, and `everyone` in between.
pub fn cut(
    everyone: &Path,
    close_ups: &[CloseUp],
    sound: &Path,
    output: &Path,
    fps: u32,
) -> Result<()> {
    let count = length(everyone)?;
    let mut wide = Frames::open(everyone)?;
    let size = (wide.width, wide.height);
    let mut takes = close_ups
        .iter()
        .map(|close| Frames::open(&close.take))
        .collect::<Result<Vec<_>>>()?;
    let mut film = Film::create(output, size, fps, sound, count as f64 / f64::from(fps))?;
    let (mut frame, mut near) = (Vec::new(), Vec::new());
    for index in 0..count {
        if !wide.next(&mut frame)? {
            return Err(anyhow!("a take ended early"));
        }
        for (close, take) in close_ups.iter().zip(&mut takes) {
            if index < close.from || !take.next(&mut near)? {
                continue;
            }
            if (take.width, take.height) == size {
                std::mem::swap(&mut frame, &mut near);
            } else {
                frame = sized(&near, (take.width, take.height), size);
            }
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
    fn a_close_up_is_shown_only_while_it_lasts() {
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
        let everyone = make("wide.mp4", (256, 160), 40, 24);
        // One is as large as the shot, and one is not. The second runs past its end.
        let close_ups = [
            CloseUp {
                take: make("one.mp4", (256, 160), 200, 6),
                from: 4,
            },
            CloseUp {
                take: make("two.mp4", (320, 160), 120, 9),
                from: 18,
            },
        ];
        let output = file("cut.mp4");
        cut(&everyone, &close_ups, &file("sound.wav"), &output, 24).expect("cut");
        let near = |shade: u8, wanted: u8| shade.abs_diff(wanted) < 12;
        let found = grey_at(&output);
        assert_eq!(found.len(), 24);
        for (index, shade) in found.into_iter().enumerate() {
            let wanted = match index {
                4..=9 => 200,
                18.. => 120,
                _ => 40,
            };
            assert!(near(shade, wanted), "{index}: {shade}, not {wanted}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
