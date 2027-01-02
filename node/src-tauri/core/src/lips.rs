//! Whether someone in a take really talks. A video model given a voice can still
//! leave the mouth shut, and only a look at the lips tells. How far apart they
//! are is no help, since that is guesswork on a small or dark face. How much the
//! mouth itself changes from one moment to the next is: in takes where someone
//! talked it was at least a fifth more than in any where they only breathed.

use anyhow::Result;
use std::path::Path;

use crate::moving_pictures::{faces, Face, Frames, Place};
use crate::pcm::Sound;
use crate::pixels::{Frame, Plane};

/// A mouth that changes this much is talking. Over the 26 shots of a film, silent
/// ones stayed under 0.125 and those that spoke reached 0.15 to 0.39, but for one
/// with hands in front of the chin.
pub const TALKS: f64 = 0.13;
/// Lips are judged over stretches this long, wherever somebody is heard for most of it.
const STRETCH_SECONDS: f64 = 1.25;
/// Every second frame is enough: speech moves lips a few times a second.
const STEP: usize = 2;
/// Below this share of frames with a face, nothing can be said about it.
const SEEN: f64 = 0.2;
/// Around the mouth, in parts of the face's width.
const MOUTH: (f64, f64) = (0.55, 0.42);
/// The size a mouth is compared at, and how far it may have moved between two looks.
const LOOK: (usize, usize) = (40, 30);
const MARGIN: usize = 6;
const WIDE: (usize, usize) = (LOOK.0 + 2 * MARGIN, LOOK.1 + 2 * MARGIN);
/// Each way by itself, or a mouth would be compared with a stretched one.
const WIDER: (f64, f64) = (WIDE.0 as f64 / LOOK.0 as f64, WIDE.1 as f64 / LOOK.1 as f64);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Movement {
    /// Over the whole take.
    pub most: f64,
    /// In the stretch of speech in which it moves least.
    pub least: f64,
}

impl Movement {
    /// Lips that move in part of a line are worth more than ones that never do.
    pub fn better_than(&self, other: &Movement) -> bool {
        let rank = |one: &Movement| (one.most >= TALKS, one.least);
        rank(self) > rank(other)
    }
}

#[derive(Clone, Copy)]
struct Mouth {
    x: f64,
    y: f64,
    face: f64,
}

/// The largest face in this part of the frame.
fn face_in(frame: Frame, region: &Place) -> Option<Face> {
    let inside = |face: &Face| {
        (region.x..=region.x + region.width).contains(&face.middle)
            && (region.y..=region.y + region.height).contains(&(face.top + face.width / 2.0))
    };
    let mut found = faces(frame.data, frame.width, frame.height);
    found.retain(|face| inside(face) && face.width > 0.0);
    found
        .into_iter()
        .max_by(|one, other| one.width.total_cmp(&other.width))
}

/// Fills in the frames where the face was not found and takes the jitter out.
fn steadied(found: &[Option<Mouth>]) -> Option<Vec<Mouth>> {
    let seen: Vec<(usize, Mouth)> = found
        .iter()
        .enumerate()
        .filter_map(|(index, mouth)| Some((index, (*mouth)?)))
        .collect();
    if (seen.len() as f64) < SEEN * found.len() as f64 || seen.is_empty() {
        return None;
    }
    let at = |index: usize| {
        let after = seen.partition_point(|(place, _)| *place < index);
        let (next, last) = (
            seen.get(after),
            after.checked_sub(1).map(|place| seen[place]),
        );
        match (last, next) {
            (Some((from, one)), Some(&(to, other))) => {
                let along = (index - from) as f64 / (to - from) as f64;
                let mix = |a: f64, b: f64| a + (b - a) * along;
                Mouth {
                    x: mix(one.x, other.x),
                    y: mix(one.y, other.y),
                    face: mix(one.face, other.face),
                }
            }
            (Some((_, only)), None) | (None, Some(&(_, only))) => only,
            (None, None) => unreachable!("a face was seen"),
        }
    };
    let all: Vec<Mouth> = (0..found.len()).map(at).collect();
    const REACH: usize = 4;
    let mean = |index: usize, of: fn(&Mouth) -> f64| {
        let near = &all[index.saturating_sub(REACH)..(index + REACH + 1).min(all.len())];
        near.iter().map(of).sum::<f64>() / near.len() as f64
    };
    Some(
        (0..all.len())
            .map(|index| Mouth {
                x: mean(index, |mouth| mouth.x),
                y: mean(index, |mouth| mouth.y),
                face: mean(index, |mouth| mouth.face),
            })
            .collect(),
    )
}

/// How different two looks at a mouth are once the head's own movement is taken
/// out, in parts of how much light and dark there is in it.
fn change(before: &Plane, after: &Plane) -> f64 {
    let own = before.mean();
    let spread = (before
        .data
        .iter()
        .map(|value| (value - own).powi(2))
        .sum::<f32>()
        / before.data.len() as f32)
        .sqrt()
        + 4.0;
    let mut least = f32::INFINITY;
    for down in 0..=after.height - before.height {
        for right in 0..=after.width - before.width {
            let rows = || {
                before
                    .data
                    .chunks(before.width)
                    .enumerate()
                    .map(|(y, row)| {
                        let start = (y + down) * after.width + right;
                        (row, &after.data[start..start + before.width])
                    })
            };
            let sum: f32 = rows().map(|(_, row)| row.iter().sum::<f32>()).sum();
            let mean = sum / before.data.len() as f32;
            let apart: f32 = rows()
                .flat_map(|(one, other)| one.iter().zip(other))
                .map(|(one, other)| ((one - own) - (other - mean)).abs())
                .sum();
            least = least.min(apart / before.data.len() as f32);
        }
    }
    f64::from(least / spread)
}

fn around(mouth: &Mouth, wider: (f64, f64)) -> Place {
    let width = MOUTH.0 * mouth.face * wider.0;
    let height = MOUTH.1 * mouth.face * wider.1;
    Place {
        x: mouth.x - width / 2.0,
        y: mouth.y - height / 2.0,
        width,
        height,
    }
}

/// How much the mouth of whoever is in this part of the take moves at its
/// liveliest, or none when there is no face to go by.
pub fn movement(take: &Path, region: &Place, sound: &Sound, fps: u32) -> Result<Option<Movement>> {
    let mut frames = Frames::open(take)?;
    let (width, height) = (frames.width, frames.height);
    let (mut data, mut found) = (Vec::new(), Vec::new());
    while frames.next(&mut data)? {
        let frame = Frame {
            width,
            height,
            data: &data,
        };
        found.push(face_in(frame, region).map(|face| Mouth {
            x: face.mouth.0,
            y: face.mouth.1,
            face: face.width,
        }));
    }
    let Some(mouths) = steadied(&found) else {
        return Ok(None);
    };
    let (mut frames, mut before, mut changes) = (Frames::open(take)?, None, Vec::new());
    for (index, mouth) in mouths.iter().enumerate() {
        if !frames.next(&mut data)? {
            break;
        }
        if index % STEP != 0 {
            continue;
        }
        let frame = Frame {
            width,
            height,
            data: &data,
        };
        if let Some((earlier, look)) = before {
            changes.push(change(&look, &frame.grey(around(earlier, WIDER), WIDE)));
        }
        before = Some((mouth, frame.grey(around(mouth, (1.0, 1.0)), LOOK)));
    }
    Ok(judged(&changes, sound, fps))
}

/// Sums up how much a mouth changed from look to look, against what was heard.
/// In one take the lips stopped halfway through a line, and over the whole of it
/// they had moved as much as any that talk.
fn judged(changes: &[f64], sound: &Sound, fps: u32) -> Option<Movement> {
    let high = |part: &[f64]| {
        let mut part = part.to_vec();
        part.sort_by(f64::total_cmp);
        part.get(part.len() * 4 / 5).copied()
    };
    let (heard, window) = sound.heard();
    let speaks = |from: f64| {
        let at = |seconds: f64| (seconds * f64::from(sound.rate)) as usize / window;
        let part = heard.get(at(from)..at(from + STRETCH_SECONDS))?;
        let loud = part.iter().filter(|speaks| **speaks).count();
        (loud * 2 > part.len()).then_some(())
    };
    let looks = f64::from(fps) / STEP as f64;
    let long = (STRETCH_SECONDS * looks) as usize;
    let stretches = changes.windows(long).enumerate().step_by((long / 2).max(1));
    let least = stretches
        .filter(|(index, _)| speaks(*index as f64 / looks).is_some())
        .filter_map(|(_, part)| high(part))
        .min_by(f64::total_cmp);
    let most = high(changes)?;
    let least = least.unwrap_or(most);
    Some(Movement { most, least })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mouth_that_only_moves_along_with_the_head_has_not_changed() {
        let shape = |x: f64, y: f64| {
            if (x - 20.0).hypot((y - 15.0) * 2.0) < 9.0 {
                40.0
            } else {
                160.0
            }
        };
        let before = Plane::new(LOOK.0, LOOK.1, |x, y| shape(x as f64, y as f64));
        let wide = |right: f64, down: f64, open: f64| {
            Plane::new(WIDE.0, WIDE.1, |x, y| {
                let (x, y) = (
                    x as f64 - MARGIN as f64 - right,
                    y as f64 - MARGIN as f64 - down,
                );
                shape(x, 15.0 + (y - 15.0) / open) + 20.0
            })
        };
        assert!(change(&before, &wide(4.0, -3.0, 1.0)) < 0.001);
        assert!(change(&before, &wide(0.0, 0.0, 2.5)) > TALKS);
    }

    #[test]
    fn a_mouth_that_does_not_move_has_not_changed() {
        let (width, height) = (240, 200);
        let shade = |at: usize| {
            let (x, y) = ((at % width) as f64, (at / width) as f64);
            let lips = (x - 120.0).hypot((y - 110.0) * 3.0) < 20.0;
            if lips {
                30
            } else {
                120 + ((x * 0.2).sin() * 30.0) as u8
            }
        };
        let data: Vec<u8> = (0..width * height).flat_map(|at| [shade(at); 4]).collect();
        let frame = Frame {
            width,
            height,
            data: &data,
        };
        let mouth = Mouth {
            x: 120.0,
            y: 110.0,
            face: 90.0,
        };
        let before = frame.grey(around(&mouth, (1.0, 1.0)), LOOK);
        let after = frame.grey(around(&mouth, WIDER), WIDE);
        assert!(change(&before, &after) < 0.001);
    }

    #[test]
    fn a_take_that_talks_in_part_is_better_than_one_that_never_does() {
        let take = |most: f64, least: f64| Movement { most, least };
        assert!(take(0.3, 0.05).better_than(&take(0.07, 0.06)));
        assert!(!take(0.07, 0.06).better_than(&take(0.3, 0.05)));
        assert!(take(0.3, 0.1).better_than(&take(0.4, 0.05)));
    }

    #[test]
    fn a_face_that_is_lost_for_a_moment_is_followed_across_it() {
        let at = |x: f64| {
            Some(Mouth {
                x,
                y: 5.0,
                face: 50.0,
            })
        };
        let mouths = steadied(&[
            at(0.0),
            None,
            None,
            None,
            at(4.0),
            at(5.0),
            at(6.0),
            at(7.0),
            at(8.0),
        ])
        .expect("seen");
        assert!((mouths[4].x - 4.0).abs() < 1e-9 && (mouths[2].x - 3.0).abs() < 1e-9);
        assert!(steadied(&[None, None, None]).is_none());
        let mut rare = vec![None; 20];
        rare[3] = at(1.0);
        assert!(steadied(&rare).is_none());
    }

    #[test]
    fn lips_that_stop_halfway_through_a_line_are_found_out() {
        // Two looks at a mouth are a twelfth of a second apart. Six seconds of them.
        let moves = |until: usize| -> Vec<f64> {
            let much = |at: usize| if at < until { 0.3 } else { 0.07 };
            (0..72).map(much).collect()
        };
        let heard = |until: usize| Sound {
            rate: 1000,
            samples: (0..6000)
                .map(|at| if at < until { 5000 } else { 0 })
                .collect(),
        };
        let judge = |moves: &[f64], sound: &Sound| judged(moves, sound, 24).expect("judged");
        let stopped = judge(&moves(40), &heard(6000));
        assert!(stopped.most > TALKS && stopped.least < TALKS, "{stopped:?}");
        // They may rest as soon as the voice does.
        assert!(judge(&moves(40), &heard(3300)).least > TALKS);
        assert!(judge(&moves(72), &heard(6000)).least > TALKS);
        // Without a voice there is only the whole take to go by.
        let silent = judge(&moves(40), &heard(0));
        assert_eq!(silent.least, silent.most);
        assert_eq!(judged(&[], &heard(0), 24), None);
    }

    /// `LIPS=a.mp4,b.mp4 cargo test --release really_look -- --ignored --nocapture`
    #[test]
    #[ignore = "needs takes to look at"]
    fn really_look_at_takes() {
        for path in std::env::var("LIPS").expect("LIPS").split(',') {
            let everywhere = Place {
                x: 0.0,
                y: 0.0,
                width: 1e6,
                height: 1e6,
            };
            let sound = std::fs::read(path.replace(".mp4", ".wav")).expect("its sound");
            let sound = Sound::from_wav(&sound).expect("a sound");
            let found = movement(Path::new(path), &everywhere, &sound, 24).expect("a take");
            println!("{path} {found:?}");
        }
    }
}
