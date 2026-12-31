//! Who in a picture talks, and the close-up each of them is filmed in alone.

use crate::moving_pictures::Place;
use crate::people::Head;

/// How much of a picture a close-up shows, in lengths from head to neck. The
/// tightest ones are for when someone else stands close by.
const CLOSE_UPS: [f64; 3] = [3.1, 2.7, 2.3];
/// At least this much is left on either side of a head, for hair and turning.
const BESIDE_HEAD: f64 = 1.3;
/// This far from someone else's middle nothing of their head is left.
const CLEAR_OF_HEAD: f64 = 0.85;
/// Where the head sits in a close-up, from the top.
const HEAD_FROM_TOP: f64 = 0.36;
/// Someone alone with a head this big is filmed as they are: their lips are big enough.
const BIG_HEAD: f64 = 0.22;

pub fn fills_the_picture(heads: &[Head], height: f64) -> bool {
    matches!(heads, [head] if head.size >= BIG_HEAD * height)
}

/// The part of the picture to film one of these people in with nobody else's
/// head in it, or none when they stand too close together.
pub fn close_up(heads: &[Head], at: usize, picture: (f64, f64), shape: f64) -> Option<Place> {
    let head = heads.get(at)?;
    CLOSE_UPS.iter().find_map(|lengths| {
        let height = (lengths * head.size)
            .max(2.0 * BESIDE_HEAD * head.size / shape)
            .min(picture.1)
            .min(picture.0 / shape);
        // Rounding must not make it wider than the picture.
        let width = (height * shape).min(picture.0);
        let y = (head.y - HEAD_FROM_TOP * height).clamp(0.0, picture.1 - height);
        let (mut from, mut to) = (0.0_f64, picture.0 - width);
        for (index, other) in heads.iter().enumerate() {
            let room = CLEAR_OF_HEAD * other.size;
            if index == at || other.y + room < y || other.y - room > y + height {
                continue;
            }
            if other.x < head.x {
                from = from.max(other.x + room);
            } else {
                to = to.min(other.x - room - width);
            }
        }
        // The head keeps its hair, unless the picture itself cuts it.
        let beside = BESIDE_HEAD * head.size * 0.6;
        from = from.max(head.x + beside - width);
        to = to.min(head.x - beside);
        let edge = |value: f64| value.clamp(0.0, picture.0 - width);
        let (from, to) = (edge(from), edge(to));
        let whole = heads.iter().enumerate().all(|(index, other)| {
            let x = (head.x - width / 2.0).clamp(from.min(to), to.max(from));
            index == at
                || other.y < y
                || other.y > y + height
                || other.x + 0.5 * other.size < x
                || other.x - 0.5 * other.size > x + width
        });
        (from <= to && whole).then(|| Place {
            x: (head.x - width / 2.0).clamp(from, to),
            y,
            width,
            height,
        })
    })
}

/// The side on which most of the others are, which is where someone looks who
/// talks to them. Whoever is alone looks where they did.
pub fn faces_towards(heads: &[Head], at: usize) -> Option<&'static str> {
    let own = heads.get(at)?.x;
    let others = heads.iter().enumerate().filter(|(index, _)| *index != at);
    let side: f64 = others.map(|(_, other)| (other.x - own).signum()).sum();
    match side {
        side if side > 0.0 => Some("right"),
        side if side < 0.0 => Some("left"),
        _ => None,
    }
}

/// The part of the picture that shows one head, to tell who it is.
pub fn portrait(head: &Head, picture: (f64, f64)) -> Place {
    let side = (3.0 * head.size).min(picture.0).min(picture.1);
    Place {
        x: (head.x - side / 2.0).clamp(0.0, picture.0 - side),
        y: (head.y - side / 2.0).clamp(0.0, picture.1 - side),
        width: side,
        height: side,
    }
}

/// Gives every person at most one head, and no head to two, so that all of them
/// together look most like their descriptions. `scores` has a row for each person.
pub fn who_is_who(scores: &[Vec<f64>]) -> Vec<Option<usize>> {
    fn best(
        scores: &[Vec<f64>],
        taken: &mut Vec<Option<usize>>,
        found: &mut (f64, usize, Vec<Option<usize>>),
        sum: f64,
    ) {
        let Some(row) = scores.get(taken.len()) else {
            let count = taken.iter().flatten().count();
            if (count, sum) > (found.1, found.0) {
                *found = (sum, count, taken.clone());
            }
            return;
        };
        for (head, score) in row.iter().enumerate() {
            if !taken.contains(&Some(head)) {
                taken.push(Some(head));
                best(scores, taken, found, sum + score);
                taken.pop();
            }
        }
        taken.push(None);
        best(scores, taken, found, sum);
        taken.pop();
    }
    let mut found = (f64::NEG_INFINITY, 0, vec![None; scores.len()]);
    best(scores, &mut Vec::new(), &mut found, 0.0);
    found.2
}

/// Lets a close-up last until the next one starts when less than a `glance` lies
/// between them. Everyone would only flash by. All in seconds.
pub fn without_flashes(parts: &mut [(f64, f64)], glance: f64) {
    let starts: Vec<f64> = parts.iter().map(|part| part.0).collect();
    for (_, end) in parts {
        let after = starts.iter().filter(|start| **start > *end);
        let next = after.copied().fold(f64::INFINITY, f64::min);
        if next - *end < glance {
            *end = next;
        }
    }
}

/// The frames of a shot in which no close-up is shown, so that everyone is.
pub fn between(mut close_ups: Vec<(u32, u32)>, frames: u32) -> Vec<(u32, u32)> {
    close_ups.sort_unstable();
    let (mut found, mut at) = (Vec::new(), 0);
    for (from, to) in close_ups.into_iter().chain([(frames, frames)]) {
        let from = from.min(frames);
        if from > at {
            found.push((at, from));
        }
        at = at.max(to);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: f64 = 768.0 / 448.0;
    const TALL: f64 = 448.0 / 768.0;

    fn head(x: f64, y: f64, size: f64) -> Head {
        Head { x, y, size }
    }

    fn shows(place: &Place, x: f64, y: f64) -> bool {
        (place.x..=place.x + place.width).contains(&x)
            && (place.y..=place.y + place.height).contains(&y)
    }

    #[test]
    fn a_close_up_shows_one_head_and_stays_inside_the_picture() {
        // Two people side by side, far off and near, as three real pictures had them.
        for (one, two) in [
            (head(141.0, 275.3, 43.4), head(261.4, 279.3, 41.0)),
            (head(282.9, 112.4, 108.1), head(546.9, 133.9, 91.8)),
            (head(146.6, 274.9, 44.6), head(262.8, 278.5, 38.4)),
        ] {
            let heads = [one, two];
            for at in [0, 1] {
                for (picture, shape) in [((1024.0, 576.0), WIDE), ((1024.0, 576.0), TALL)] {
                    let place = close_up(&heads, at, picture, shape).expect("a place");
                    let (own, other) = (heads[at], heads[1 - at]);
                    assert!(shows(&place, own.x, own.y), "{place:?}");
                    assert!(!shows(&place, other.x, other.y), "{place:?}");
                    assert!(place.x >= 0.0 && place.x + place.width <= picture.0 + 1e-6);
                    assert!(place.y >= 0.0 && place.y + place.height <= picture.1 + 1e-6);
                    assert!((place.width / place.height - shape).abs() < 1e-6);
                }
            }
        }
    }

    #[test]
    fn people_cheek_to_cheek_cannot_be_filmed_alone() {
        let heads = [head(500.0, 200.0, 100.0), head(560.0, 210.0, 100.0)];
        assert_eq!(close_up(&heads, 0, (1024.0, 576.0), WIDE), None);
        assert_eq!(close_up(&heads, 2, (1024.0, 576.0), WIDE), None);
        // Someone further down, such as a seated child, is no trouble.
        let heads = [head(500.0, 100.0, 60.0), head(560.0, 480.0, 60.0)];
        assert!(close_up(&heads, 0, (1024.0, 576.0), WIDE).is_some());
    }

    #[test]
    fn only_someone_alone_and_near_is_filmed_as_they_are() {
        assert!(fills_the_picture(&[head(500.0, 200.0, 140.0)], 576.0));
        assert!(!fills_the_picture(&[head(500.0, 200.0, 90.0)], 576.0));
        let two = [head(300.0, 200.0, 140.0), head(700.0, 200.0, 140.0)];
        assert!(!fills_the_picture(&two, 576.0));
    }

    #[test]
    fn no_size_a_take_can_have_is_too_much() {
        for (width, height) in (8..=60).flat_map(|x| (8..=60).map(move |y| (x * 32, y * 32))) {
            let (width, height) = (f64::from(width), f64::from(height));
            for part in [0.05, 0.25, 0.32, 0.9] {
                let head = Head {
                    x: width / 2.0,
                    y: height / 2.0,
                    size: part * height,
                };
                let place = close_up(&[head], 0, (width, height), width / height);
                let fits = |place: Place| place.x + place.width <= width + 1e-6;
                assert!(place.is_none_or(fits), "{width} {height} {part}");
            }
        }
    }

    #[test]
    fn people_who_talk_look_at_each_other() {
        let at = |x: f64| head(x, 200.0, 60.0);
        let looks = |heads: &[Head]| -> Vec<_> {
            (0..heads.len())
                .map(|index| faces_towards(heads, index))
                .collect()
        };
        let (left, right) = (Some("left"), Some("right"));
        assert_eq!(looks(&[at(200.0), at(700.0)]), [right, left]);
        assert_eq!(
            looks(&[at(700.0), at(200.0), at(900.0)]),
            [None, right, left]
        );
        assert_eq!(looks(&[at(500.0)]), [None]);
    }

    #[test]
    fn everyone_gets_the_head_that_suits_them_all_best() {
        // Both look most like the first head, but one of them much more so.
        assert_eq!(
            who_is_who(&[vec![0.5, 0.45], vec![0.6, 0.2]]),
            [Some(1), Some(0)]
        );
        // A stranger's head is left over, or a person who is not there.
        assert_eq!(who_is_who(&[vec![0.1, 0.9, 0.3]]), [Some(1)]);
        assert_eq!(who_is_who(&[vec![0.2], vec![0.4]]), [None, Some(0)]);
        assert_eq!(who_is_who(&[vec![], vec![]]), [None, None]);
    }

    #[test]
    fn a_portrait_at_the_edge_stays_in_the_picture() {
        let place = portrait(&head(20.0, 30.0, 80.0), (1024.0, 576.0));
        assert_eq!((place.x, place.y, place.width), (0.0, 0.0, 240.0));
    }

    #[test]
    fn everyone_is_seen_where_no_close_up_is() {
        assert_eq!(between(vec![(71, 128), (0, 81)], 145), [(128, 145)]);
        assert_eq!(
            between(vec![(40, 81), (100, 141)], 145),
            [(0, 40), (81, 100), (141, 145)]
        );
        // One inside another, and one that runs past the end.
        assert!(between(vec![(0, 120), (20, 61), (110, 151)], 145).is_empty());
        assert!(between(vec![(0, 145), (150, 160)], 145).is_empty());
        assert_eq!(between(vec![], 25), [(0, 25)]);
    }

    #[test]
    fn everyone_does_not_flash_by_between_two_lines() {
        let mut parts = [(4.0, 6.0), (0.0, 3.5), (7.5, 9.0)];
        without_flashes(&mut parts, 1.0);
        assert_eq!(parts, [(4.0, 6.0), (0.0, 4.0), (7.5, 9.0)]);
        let mut talking_at_once = [(0.0, 5.0), (3.0, 4.5)];
        without_flashes(&mut talking_at_once, 1.0);
        assert_eq!(talking_at_once, [(0.0, 5.0), (3.0, 4.5)]);
    }
}
