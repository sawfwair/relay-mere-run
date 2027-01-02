//! One channel of 16-bit sound: reading what mere.run writes, joining and
//! cutting it, and finding where it is quiet.

use anyhow::{anyhow, Result};

#[derive(Debug, Clone, Default)]
pub struct Sound {
    pub rate: u32,
    pub samples: Vec<i16>,
}

/// Speech is never outside these. A header that claims more would ask for gigabytes.
const RATES: std::ops::RangeInclusive<u32> = 8_000..=192_000;
/// Quietness is measured over windows this long.
const WINDOW_SECONDS: f64 = 0.02;
/// Speech is at least this loud next to the loudest of it.
const HEARD: f64 = 0.04;

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

struct Format {
    float: bool,
    channels: usize,
    rate: u32,
    bytes: usize,
}

fn format(bytes: &[u8], at: usize) -> Option<Format> {
    let (kind, bits) = (u16_at(bytes, at)?, u16_at(bytes, at + 14)?);
    // 0xFFFE is the extensible form; its first two bytes of GUID say what it holds.
    let kind = if kind == 0xfffe {
        u16_at(bytes, at + 24)?
    } else {
        kind
    };
    let format = Format {
        float: kind == 3,
        channels: usize::from(u16_at(bytes, at + 2)?),
        rate: u32_at(bytes, at + 4)?,
        bytes: usize::from(bits / 8),
    };
    let known = matches!((kind, bits), (1, 16) | (3, 32));
    (known && format.channels > 0 && RATES.contains(&format.rate)).then_some(format)
}

impl Sound {
    /// Reads a 16-bit or 32-bit float WAV and mixes its channels into one.
    pub fn from_wav(bytes: &[u8]) -> Result<Sound> {
        let bad = || anyhow!("the recording is not a WAV file this can read");
        if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
            return Err(bad());
        }
        let (mut at, mut found) = (12, None);
        while let Some(size) = u32_at(bytes, at + 4) {
            let (kind, start) = (&bytes[at..at + 4], at + 8);
            if kind == b"fmt " {
                found = format(bytes, start);
            } else if kind == b"data" {
                let format = found.ok_or_else(bad)?;
                // A writer that streams leaves the length out; the rest of the file is sound.
                let end = match size as usize {
                    0 => bytes.len(),
                    size => bytes.len().min(start.saturating_add(size)),
                };
                return Ok(Sound::mixed(&bytes[start..end], &format));
            }
            at = start
                .checked_add(size as usize + size as usize % 2)
                .ok_or_else(bad)?;
        }
        Err(bad())
    }

    fn mixed(data: &[u8], format: &Format) -> Sound {
        let value = |raw: &[u8]| -> f32 {
            if format.float {
                f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) * 32767.0
            } else {
                f32::from(i16::from_le_bytes([raw[0], raw[1]]))
            }
        };
        let samples = data
            .chunks_exact(format.bytes * format.channels)
            .map(|frame| {
                let sum: f32 = frame.chunks_exact(format.bytes).map(value).sum();
                (sum / format.channels as f32).round() as i16
            })
            .collect();
        Sound {
            rate: format.rate,
            samples,
        }
    }

    /// Always the same 44-byte header, so a reader can cut it by counting bytes.
    pub fn to_wav(&self) -> Vec<u8> {
        let data = (self.samples.len() * 2) as u32;
        let mut wav = Vec::with_capacity(44 + self.samples.len() * 2);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&self.rate.to_le_bytes());
        wav.extend_from_slice(&(self.rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data.to_le_bytes());
        for sample in &self.samples {
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        wav
    }

    pub fn seconds(&self) -> f64 {
        self.samples.len() as f64 / f64::from(self.rate.max(1))
    }

    pub fn at(&self, seconds: f64) -> usize {
        ((seconds.max(0.0) * f64::from(self.rate)) as usize).min(self.samples.len())
    }

    pub fn part(&self, from: usize, to: usize) -> Sound {
        let to = to.min(self.samples.len());
        Sound {
            rate: self.rate,
            samples: self.samples[from.min(to)..to].to_vec(),
        }
    }

    /// Adds another sound after a short pause, at this one's rate. Returns where it starts.
    pub fn join(&mut self, other: &Sound, pause: f64) -> usize {
        if self.rate == 0 {
            self.rate = other.rate;
        }
        if !self.samples.is_empty() {
            let silence = (pause * f64::from(self.rate)) as usize;
            self.samples.resize(self.samples.len() + silence, 0);
        }
        let start = self.samples.len();
        let step = f64::from(other.rate) / f64::from(self.rate);
        let count = (other.samples.len() as f64 / step) as usize;
        self.samples.extend((0..count).map(|index| {
            let at = index as f64 * step;
            let before = at as usize;
            let (a, b) = (
                f64::from(other.samples[before]),
                f64::from(
                    *other
                        .samples
                        .get(before + 1)
                        .unwrap_or(&other.samples[before]),
                ),
            );
            (a + (b - a) * at.fract()).round() as i16
        }));
        start
    }

    /// How loud each short window is, and how many samples a window holds.
    pub fn loudness(&self) -> (Vec<f64>, usize) {
        let window = ((f64::from(self.rate) * WINDOW_SECONDS) as usize).max(1);
        let levels = self
            .samples
            .chunks(window)
            .map(|part| {
                let sum: f64 = part.iter().map(|value| f64::from(*value).powi(2)).sum();
                (sum / part.len() as f64).sqrt()
            })
            .collect();
        (levels, window)
    }

    /// Where somebody is heard, over windows of so many samples.
    pub fn heard(&self) -> (Vec<bool>, usize) {
        let (levels, window) = self.loudness();
        let loudest = levels.iter().copied().fold(0.0, f64::max);
        let enough = (HEARD * loudest).max(1.0);
        (
            levels.iter().map(|level| *level >= enough).collect(),
            window,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sound_survives_being_written_and_read() {
        let sound = Sound {
            rate: 44_100,
            samples: vec![0, 1200, -1200, 32_000],
        };
        let wav = sound.to_wav();
        assert_eq!(wav.len(), 44 + 8);
        let read = Sound::from_wav(&wav).expect("wav");
        assert_eq!((read.rate, read.samples), (44_100, sound.samples));
    }

    #[test]
    fn float_and_stereo_become_one_channel_of_whole_numbers() {
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        for value in [3u16, 2] {
            wav.extend_from_slice(&value.to_le_bytes());
        }
        wav.extend_from_slice(&24_000u32.to_le_bytes());
        wav.extend_from_slice(&192_000u32.to_le_bytes());
        for value in [8u16, 32] {
            wav.extend_from_slice(&value.to_le_bytes());
        }
        // No length given: everything after it is sound.
        wav.extend_from_slice(b"data\0\0\0\0");
        for value in [1.0f32, 0.0, -1.0, -1.0] {
            wav.extend_from_slice(&value.to_le_bytes());
        }
        let read = Sound::from_wav(&wav).expect("wav");
        assert_eq!((read.rate, read.samples), (24_000, vec![16_384, -32_767]));
        // A rate no recording has would be stretched into gigabytes.
        for rate in [0, 1, 4_000_000_000u32] {
            wav[24..28].copy_from_slice(&rate.to_le_bytes());
            assert!(Sound::from_wav(&wav).is_err());
        }
        assert!(Sound::from_wav(b"RIFF").is_err());
        assert!(Sound::from_wav(b"not a sound at all").is_err());
    }

    #[test]
    fn sounds_join_at_the_first_ones_rate() {
        let mut sound = Sound::default();
        sound.join(
            &Sound {
                rate: 100,
                samples: vec![5; 100],
            },
            0.5,
        );
        sound.join(
            &Sound {
                rate: 200,
                samples: vec![9; 200],
            },
            0.5,
        );
        assert_eq!((sound.rate, sound.samples.len()), (100, 250));
        assert_eq!(
            (sound.samples[99], sound.samples[120], sound.samples[200]),
            (5, 0, 9)
        );
    }
}
