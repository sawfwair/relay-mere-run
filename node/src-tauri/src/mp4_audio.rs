//! The two things the film tools need to know about a take's sound: whether an
//! MP4 has any, and how to leave it out. `video retake` always writes a sound
//! track, so a silent take would come back with one it never had.

use anyhow::{anyhow, Result};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

/// A `moov` box larger than this is not a take this node made.
const MAX_MOOV_BYTES: u64 = 64 * 1024 * 1024;
/// Nor is one with more boxes than this side by side. A file of nothing but tiny
/// ones would otherwise be read box by box for minutes.
const MAX_BOXES: usize = 10_000;

#[derive(Debug, Clone, Copy)]
struct AtomSpan {
    kind: [u8; 4],
    start: usize,
    body: usize,
    end: usize,
}

fn be_u32(bytes: &[u8], at: usize) -> Option<u64> {
    let raw: [u8; 4] = bytes.get(at..at.checked_add(4)?)?.try_into().ok()?;
    Some(u64::from(u32::from_be_bytes(raw)))
}

fn be_u64(bytes: &[u8], at: usize) -> Option<u64> {
    let raw: [u8; 8] = bytes.get(at..at.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_be_bytes(raw))
}

/// The boxes directly inside `bytes[start..end]`; stops at the first bad one.
fn atoms(bytes: &[u8], start: usize, end: usize) -> Vec<AtomSpan> {
    let mut spans = Vec::new();
    let mut at = start;
    while at + 8 <= end && spans.len() < MAX_BOXES {
        let Some(kind) = bytes
            .get(at + 4..at + 8)
            .and_then(|raw| raw.try_into().ok())
        else {
            break;
        };
        let (size, header) = match be_u32(bytes, at) {
            Some(0) => ((end - at) as u64, 8),
            Some(1) => match be_u64(bytes, at + 8) {
                Some(size) => (size, 16),
                None => break,
            },
            Some(size) => (size, 8),
            None => break,
        };
        let Some(next) = usize::try_from(size)
            .ok()
            .filter(|size| *size >= header)
            .and_then(|size| at.checked_add(size))
            .filter(|next| *next <= end)
        else {
            break;
        };
        spans.push(AtomSpan {
            kind,
            start: at,
            body: at + header,
            end: next,
        });
        at = next;
    }
    spans
}

fn child(bytes: &[u8], parent: AtomSpan, kind: &[u8; 4]) -> Option<AtomSpan> {
    atoms(bytes, parent.body, parent.end)
        .into_iter()
        .find(|atom| &atom.kind == kind)
}

/// Where each sound track's box starts inside the `moov` bytes.
fn sound_tracks(moov: &[u8]) -> Vec<usize> {
    atoms(moov, 0, moov.len())
        .into_iter()
        .filter(|atom| &atom.kind == b"trak")
        .filter(|track| {
            // hdlr: version and flags (4), pre_defined (4), then the handler type.
            child(moov, *track, b"mdia")
                .and_then(|media| child(moov, media, b"hdlr"))
                .and_then(|handler| moov.get(handler.body + 8..handler.body + 12))
                == Some(b"soun".as_slice())
        })
        .map(|track| track.start)
        .collect()
}

/// The `moov` contents and where they start in the file.
fn read_moov(file: &mut File) -> Result<(u64, Vec<u8>)> {
    let length = file.metadata()?.len();
    let mut at = 0_u64;
    for _ in 0..MAX_BOXES {
        if at + 8 > length {
            break;
        }
        let mut header = [0_u8; 16];
        let available = usize::try_from((length - at).min(16))?;
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut header[..available])?;
        let (size, header_size) = match be_u32(&header, 0) {
            Some(0) => (length - at, 8),
            Some(1) if available == 16 => (be_u64(&header, 8).unwrap_or(0), 16),
            Some(size) => (size, 8),
            None => (0, 8),
        };
        let next = at.checked_add(size).filter(|next| *next <= length);
        let Some(next) = next.filter(|_| size >= header_size) else {
            break;
        };
        if &header[4..8] == b"moov" {
            let body = size - header_size;
            if body > MAX_MOOV_BYTES {
                break;
            }
            let mut moov = vec![0_u8; usize::try_from(body)?];
            file.seek(SeekFrom::Start(at + header_size))?;
            file.read_exact(&mut moov)?;
            return Ok((at + header_size, moov));
        }
        at = next;
    }
    Err(anyhow!("the video has no readable track list"))
}

pub fn has_sound(path: &Path) -> Result<bool> {
    let (_, moov) = read_moov(&mut File::open(path)?)?;
    Ok(!sound_tracks(&moov).is_empty())
}

/// Leave the sound out: each sound track's box becomes free space, which every
/// player skips. Nothing moves, so the picture's offsets stay right.
pub fn silence(path: &Path) -> Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let (moov_at, moov) = read_moov(&mut file)?;
    for start in sound_tracks(&moov) {
        file.seek(SeekFrom::Start(moov_at + start as u64 + 4))?;
        file.write_all(b"free")?;
    }
    file.flush()?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut bytes = u32::try_from(body.len() + 8)
            .expect("small atom")
            .to_be_bytes()
            .to_vec();
        bytes.extend_from_slice(kind);
        bytes.extend_from_slice(body);
        bytes
    }

    fn track(handler: &[u8; 4]) -> Vec<u8> {
        let mut hdlr = vec![0_u8; 8];
        hdlr.extend_from_slice(handler);
        hdlr.extend_from_slice(&[0_u8; 13]);
        let mut media = atom(b"mdhd", &[0_u8; 24]);
        media.extend(atom(b"hdlr", &hdlr));
        let mut body = atom(b"tkhd", &[0_u8; 84]);
        body.extend(atom(b"mdia", &media));
        atom(b"trak", &body)
    }

    /// A take's box layout with nothing in it to play.
    pub(crate) fn take(sound: bool) -> Vec<u8> {
        let mut moov = atom(b"mvhd", &[0_u8; 100]);
        moov.extend(track(b"vide"));
        if sound {
            moov.extend(track(b"soun"));
        }
        let mut bytes = atom(b"ftyp", b"isom0000isom");
        bytes.extend(atom(b"mdat", &[7_u8; 64]));
        bytes.extend(atom(b"moov", &moov));
        bytes
    }

    fn write(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("mp4-audio-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).expect("fixture");
        path
    }

    #[test]
    fn tells_a_take_with_sound_from_a_silent_one() {
        let with = write("with.mp4", &take(true));
        let without = write("without.mp4", &take(false));
        assert!(has_sound(&with).expect("readable"));
        assert!(!has_sound(&without).expect("readable"));
        let _ = std::fs::remove_file(with);
        let _ = std::fs::remove_file(without);
    }

    #[test]
    fn silencing_drops_only_the_sound_and_moves_nothing() {
        let original = take(true);
        let path = write("silence.mp4", &original);
        silence(&path).expect("silenced");
        let after = std::fs::read(&path).expect("file");
        assert!(!has_sound(&path).expect("readable"));
        assert_eq!(after.len(), original.len());
        let changed = original
            .iter()
            .zip(&after)
            .filter(|(before, after)| before != after)
            .count();
        assert!(changed > 0 && changed <= 4, "changed {changed} bytes");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_broken_file_is_an_error_not_a_hang() {
        for (name, bytes) in [
            ("empty.mp4", Vec::new()),
            ("zeros.mp4", vec![0_u8; 40]),
            ("short.mp4", take(true)[..120].to_vec()),
            ("tiny-box.mp4", {
                let mut bytes = 3_u32.to_be_bytes().to_vec();
                bytes.extend_from_slice(b"moov");
                bytes
            }),
        ] {
            let path = write(name, &bytes);
            assert!(has_sound(&path).is_err(), "{name}");
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn a_file_of_nothing_but_tiny_boxes_is_given_up_on() {
        let path = std::env::temp_dir().join(format!("tiny-boxes-{}.mp4", std::process::id()));
        let mut bytes = b"\0\0\0\x08free".repeat(MAX_BOXES);
        bytes.extend(take(true));
        std::fs::write(&path, &bytes).expect("file");
        let found = has_sound(&path);
        // The same take is found when it is not buried.
        std::fs::write(&path, &bytes[8 * (MAX_BOXES / 2)..]).expect("file");
        let shorter = has_sound(&path);
        let _ = std::fs::remove_file(&path);
        assert!(found.is_err());
        assert!(shorter.expect("readable"));
    }
}
