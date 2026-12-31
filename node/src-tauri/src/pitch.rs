//! How high somebody speaks. A speech model that is given a voice to sound like
//! still says a line now and then in one that is plainly higher or lower.

use crate::pcm::Sound;

/// Speaking voices are between these, in repeats a second.
const LOWEST: f64 = 60.0;
const HIGHEST: f64 = 320.0;
/// Enough to tell them apart, and quick to go through.
const RATE: f64 = 11_000.0;
const STEP_SECONDS: f64 = 0.03;
/// Quieter than this next to the loudest is breath or room.
const QUIET: f64 = 0.05;
/// How well a moment has to repeat itself to be a voice and not a hiss.
const CLEAR: f64 = 0.45;
const FEWEST: usize = 12;
/// Feeling moves a voice this much. More, and it is somebody else's.
const APART: f64 = 1.3;

/// The middle of the pitches somebody speaks at, or nothing for too little speech.
pub fn pitch(sound: &Sound) -> Option<f64> {
    let every = ((f64::from(sound.rate) / RATE).round() as usize).max(1);
    let rate = f64::from(sound.rate) / every as f64;
    let samples: Vec<f64> = sound
        .samples
        .chunks_exact(every)
        .map(|group| group.iter().copied().map(f64::from).sum::<f64>() / every as f64)
        .collect();
    let (shortest, longest) = ((rate / HIGHEST) as usize, (rate / LOWEST) as usize);
    let size = 2 * longest;
    let moments: Vec<&[f64]> = samples
        .windows(size + longest)
        .step_by((rate * STEP_SECONDS) as usize)
        .collect();
    let power = |part: &[f64]| part.iter().map(|value| value * value).sum::<f64>();
    let loudest = moments.iter().map(|m| power(m)).fold(0.0, f64::max);
    let mut found: Vec<f64> = moments
        .into_iter()
        .filter(|moment| power(moment) > QUIET * QUIET * loudest)
        .filter_map(|moment| repeats(moment, size, shortest.max(1)..=longest))
        .map(|length| rate / length as f64)
        .collect();
    found.sort_by(f64::total_cmp);
    (found.len() >= FEWEST).then(|| found[found.len() / 2])
}

/// After how many samples a moment repeats itself: the first length that does
/// so nearly as well as the best, because twice as long repeats just as well.
fn repeats(moment: &[f64], size: usize, lengths: std::ops::RangeInclusive<usize>) -> Option<usize> {
    let first = *lengths.start();
    let own = &moment[..size];
    let like: Vec<f64> = lengths
        .map(|length| {
            let (mut both, mut one, mut other) = (0.0, 0.0, 0.0);
            for (a, b) in own.iter().zip(&moment[length..]) {
                both += a * b;
                one += a * a;
                other += b * b;
            }
            both / (one * other).sqrt().max(1.0)
        })
        .collect();
    let best = like.iter().copied().fold(0.0, f64::max);
    let peak = |at: &usize| {
        let (before, here, after) = (like[at - 1], like[*at], like[at + 1]);
        here >= before && here >= after && here > 0.88 * best
    };
    let at = (1..like.len().saturating_sub(1)).find(peak)?;
    (best > CLEAR).then_some(first + at)
}

/// Whether two pitches can be the same person. Nothing is held against a line
/// that is too short to tell.
pub fn same_voice(one: Option<f64>, other: Option<f64>) -> bool {
    match (one, other) {
        (Some(one), Some(other)) => one.max(other) < APART * one.min(other),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buzz with the overtones of a voice, for a second.
    fn voice(pitch: f64, rate: u32) -> Sound {
        let sample = |index: u32| {
            let turn = f64::from(index) / f64::from(rate) * pitch * std::f64::consts::TAU;
            let tones = [(1.0, 0.5), (2.0, 1.0), (3.0, 0.7), (5.0, 0.3)];
            let sum: f64 = tones.iter().map(|(n, size)| (turn * n).sin() * size).sum();
            (sum * 6000.0) as i16
        };
        Sound {
            rate,
            samples: (0..rate).map(sample).collect(),
        }
    }

    #[test]
    fn a_pitch_is_found_and_not_its_double_or_half() {
        for wanted in [85.0, 119.0, 188.0, 260.0] {
            for rate in [16_000, 24_000, 44_100] {
                let found = pitch(&voice(wanted, rate)).expect("a pitch");
                let off = (found / wanted - 1.0).abs();
                assert!(off < 0.04, "{found} for {wanted} at {rate}");
            }
        }
    }

    #[test]
    fn silence_hiss_and_a_word_too_short_have_none() {
        let mut state = 7u32;
        let mut hiss = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 18) as i16 - 8192
        };
        let rate = 16_000;
        let samples = (0..rate).map(|_| hiss()).collect();
        assert_eq!(pitch(&Sound { rate, samples }), None);
        let samples = vec![0; 16_000];
        assert_eq!(pitch(&Sound { rate, samples }), None);
        let samples = Vec::new();
        assert_eq!(pitch(&Sound { rate, samples }), None);
        assert_eq!(pitch(&voice(120.0, rate).part(0, 2_000)), None);
    }

    #[test]
    fn feeling_is_not_another_voice() {
        assert!(same_voice(Some(119.0), Some(108.0)));
        assert!(same_voice(Some(119.0), Some(150.0)));
        assert!(!same_voice(Some(119.0), Some(162.0)));
        assert!(!same_voice(Some(188.0), Some(119.0)));
        assert!(same_voice(None, Some(119.0)) && same_voice(Some(119.0), None));
    }

    #[test]
    #[ignore = "measures recordings: PITCH=a.wav,b.wav"]
    fn really_measure() {
        for path in std::env::var("PITCH").expect("PITCH").split(',') {
            let sound = Sound::from_wav(&std::fs::read(path).expect("file")).expect("sound");
            println!("{path} {:?}", pitch(&sound));
        }
    }
}
