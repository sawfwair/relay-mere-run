//! Who is in a picture, nearest first. A layer model left to itself cuts out
//! whatever stands out, a phone on a table before the person leaning over it, so
//! depth is planned from the people: macOS finds their joints, and a bigger head
//! is a nearer one.

use anyhow::Result;
use serde::Deserialize;

/// More people than this are a crowd, which reads as background.
const MOST: usize = 3;
/// How sure a joint must be to count.
const SURE: f64 = 0.2;
/// A head smaller than this part of the picture's height is too far off to lift out.
const SMALLEST_HEAD: f64 = 0.05;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Landmarks {
    image_width: f64,
    image_height: f64,
    subjects: Vec<Subject>,
}

#[derive(Deserialize)]
struct Subject {
    kind: String,
    #[serde(default)]
    points: Vec<Joint>,
}

/// A joint, measured from the bottom left corner in parts of the picture.
#[derive(Deserialize)]
struct Joint {
    name: String,
    confidence: f64,
    x: f64,
    y: f64,
}

/// Where a person is, as the layer model wants it: left, top, right and bottom
/// from 0 to 999.
pub type Area = [u16; 4];

/// The people worth a layer of their own, nearest first.
pub fn nearest_first(landmarks: &str) -> Result<Vec<Area>> {
    let found: Landmarks = serde_json::from_str(landmarks)?;
    if !(found.image_width > 0.0 && found.image_height > 0.0) {
        return Ok(Vec::new());
    }
    let shape = found.image_width / found.image_height;
    let mut people: Vec<(f64, Area)> = found
        .subjects
        .iter()
        .filter(|subject| subject.kind == "body")
        .filter_map(|subject| person(&subject.points, shape))
        .collect();
    people.sort_by(|one, other| other.0.total_cmp(&one.0));
    people.truncate(MOST);
    Ok(people.into_iter().map(|(_, area)| area).collect())
}

/// How big a person's head is, and the room they take up. Joints sit inside the
/// body, so half a head is added all round for hair, sleeves and hands.
fn person(joints: &[Joint], shape: f64) -> Option<(f64, Area)> {
    let sure: Vec<&Joint> = joints
        .iter()
        .filter(|joint| joint.confidence >= SURE && joint.x.is_finite() && joint.y.is_finite())
        .collect();
    let at = |name: &str| sure.iter().find(|joint| joint.name == name);
    let (head, neck) = (at("head_joint")?, at("neck_1_joint")?);
    let size = ((head.x - neck.x) * shape).hypot(head.y - neck.y);
    if size < SMALLEST_HEAD {
        return None;
    }
    let edge = |value: f64| (value.clamp(0.0, 1.0) * 999.0).round() as u16;
    let (mut left, mut right, mut low, mut high) = (1.0_f64, 0.0_f64, 1.0_f64, 0.0_f64);
    for joint in &sure {
        left = left.min(joint.x);
        right = right.max(joint.x);
        low = low.min(joint.y);
        high = high.max(joint.y);
    }
    let room = size / 2.0;
    let across = room / shape;
    let area = [
        edge(left - across),
        edge(1.0 - high - room),
        edge(right + across),
        edge(1.0 - low + room),
    ];
    (area[0] < area[2] && area[1] < area[3]).then_some((size, area))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn body(joints: &[(&str, f64, f64, f64)]) -> serde_json::Value {
        let points: Vec<_> = joints
            .iter()
            .map(|(name, confidence, x, y)| json!({ "name": name, "confidence": confidence, "x": x, "y": y }))
            .collect();
        json!({ "kind": "body", "index": 0, "confidence": 1, "points": points })
    }

    fn picture(subjects: &[serde_json::Value]) -> String {
        json!({ "schemaVersion": 1, "imageWidth": 1280, "imageHeight": 720, "subjects": subjects })
            .to_string()
    }

    #[test]
    fn the_nearest_person_comes_first_and_their_room_covers_them() {
        let far = body(&[
            ("head_joint", 0.9, 0.61, 0.75),
            ("neck_1_joint", 0.9, 0.67, 0.6),
            ("left_hand_joint", 0.7, 0.69, 0.24),
            ("left_forearm_joint", 0.7, 0.81, 0.28),
        ]);
        let near = body(&[
            ("head_joint", 0.9, 0.44, 0.76),
            ("neck_1_joint", 0.9, 0.29, 0.48),
            ("right_hand_joint", 0.6, 0.53, 0.04),
            ("left_shoulder_1_joint", 0.6, 0.16, 0.4),
            ("left_foot_joint", 0.05, 0.99, 0.99),
        ]);
        let people = nearest_first(&picture(&[far, near])).expect("read");
        assert_eq!(people.len(), 2);
        let [left, top, right, bottom] = people[0];
        assert!(
            left < 80 && top < 80 && (560..700).contains(&right) && bottom == 999,
            "{:?}",
            people[0]
        );
        assert!(
            (500..580).contains(&people[1][0]) && people[1][2] > 840,
            "{:?}",
            people[1]
        );
    }

    #[test]
    fn a_crowd_is_cut_to_three_and_the_far_off_and_half_seen_are_left_out() {
        let of_size = |size: f64| {
            body(&[
                ("head_joint", 0.9, 0.5, 0.5 + size),
                ("neck_1_joint", 0.9, 0.5, 0.5),
            ])
        };
        let crowd = picture(&[
            of_size(0.1),
            of_size(0.3),
            of_size(0.02),
            of_size(0.2),
            of_size(0.15),
        ]);
        assert_eq!(nearest_first(&crowd).expect("read").len(), 3);
        assert!(nearest_first(&picture(&[of_size(0.02)]))
            .expect("read")
            .is_empty());
        let headless = body(&[("neck_1_joint", 0.9, 0.5, 0.5)]);
        assert!(nearest_first(&picture(&[headless]))
            .expect("read")
            .is_empty());
        let hand = json!({ "kind": "hand", "points": [] });
        assert!(nearest_first(&picture(&[hand])).expect("read").is_empty());
        assert!(nearest_first("no").is_err());
    }
}
