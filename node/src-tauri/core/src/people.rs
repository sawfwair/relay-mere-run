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

impl Joint {
    fn sure(&self) -> bool {
        self.confidence >= SURE && self.x.is_finite() && self.y.is_finite()
    }
}

/// Where a person is, as the layer model wants it: left, top, right and bottom
/// from 0 to 999.
pub type Area = [u16; 4];

/// A head, in pixels from the top left corner, and how long it is down to the neck.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Head {
    pub x: f64,
    pub y: f64,
    pub size: f64,
}

/// A head smaller than this part of the picture's height has no lips to see.
const SMALLEST_TALKING_HEAD: f64 = 0.04;

/// A face from its brows to its chin, next to how long its head is down to the neck.
const HEAD_OF_FACE: f64 = 1.15;

/// The joints and outlines of someone, in pixels from the top left corner.
fn placed(
    subject: &Subject,
    (width, height): (f64, f64),
) -> impl Iterator<Item = (&str, f64, f64)> {
    let sure = subject.points.iter().filter(|joint| joint.sure());
    sure.map(move |joint| {
        (
            joint.name.as_str(),
            joint.x * width,
            (1.0 - joint.y) * height,
        )
    })
}

fn head_of_body(body: &Subject, picture: (f64, f64)) -> Option<Head> {
    let at = |name: &str| placed(body, picture).find(|(joint, ..)| *joint == name);
    let ((_, x, y), neck) = (at("head_joint")?, at("neck_1_joint")?);
    let size = (x - neck.1).hypot(y - neck.2);
    Some(Head { x, y, size })
}

fn head_of_face(face: &Subject, picture: (f64, f64)) -> Option<Head> {
    let (mut top, mut bottom) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut across, mut down, mut count) = (0.0, 0.0, 0.0);
    for (name, x, y) in placed(face, picture) {
        (top, bottom) = (top.min(y), bottom.max(y));
        if name.starts_with("nose.") {
            (across, down, count) = (across + x, down + y, count + 1.0);
        }
    }
    (count > 0.0 && bottom > top).then_some(Head {
        x: across / count,
        y: down / count,
        size: (bottom - top) * HEAD_OF_FACE,
    })
}

/// Every head that is near enough to see it talk, from left to right. In a close
/// picture macOS often finds a face and no body, and from behind only a body.
pub fn heads(landmarks: &str) -> Result<Vec<Head>> {
    let found: Landmarks = serde_json::from_str(landmarks)?;
    let picture = (found.image_width, found.image_height);
    let of = |kind: &'static str| {
        found
            .subjects
            .iter()
            .filter(move |subject| subject.kind == kind)
    };
    let mut heads: Vec<Head> = of("body")
        .filter_map(|body| head_of_body(body, picture))
        .collect();
    for face in of("face").filter_map(|face| head_of_face(face, picture)) {
        let same = |head: &&mut Head| {
            (head.x - face.x).hypot(head.y - face.y) < 0.6 * head.size.max(face.size)
        };
        match heads.iter_mut().find(same) {
            // A neck that is hidden makes a head look smaller than its face.
            Some(head) => head.size = head.size.max(face.size),
            None => heads.push(face),
        }
    }
    heads.retain(|head| head.size >= SMALLEST_TALKING_HEAD * picture.1);
    heads.sort_by(|one, other| one.x.total_cmp(&other.x));
    Ok(heads)
}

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
    let sure: Vec<&Joint> = joints.iter().filter(|joint| joint.sure()).collect();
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
    fn heads_are_in_pixels_from_the_top_and_go_from_left_to_right() {
        let at = |x: f64, neck: f64, sure: f64| {
            body(&[
                ("head_joint", sure, x, 0.75),
                ("neck_1_joint", 0.9, x, neck),
            ])
        };
        let found = picture(&[
            at(0.75, 0.55, 0.9),
            at(0.25, 0.65, 0.9),
            at(0.5, 0.73, 0.9),
            at(0.6, 0.5, 0.1),
        ]);
        let heads = heads(&found).expect("read");
        let round: Vec<_> = heads
            .iter()
            .map(|head| (head.x.round(), head.y.round(), head.size.round()))
            .collect();
        // The one in the middle is too far off to see, and the last one is only a guess.
        assert_eq!(round, [(320.0, 180.0, 72.0), (960.0, 180.0, 144.0)]);
    }

    #[test]
    fn a_face_without_a_body_is_someone_too_and_one_with_a_body_is_not_someone_else() {
        // Brows, nose and chin.
        let face = |x: f64, y: f64, tall: f64| {
            let mut found = body(&[
                ("leftEyebrow.0", 0.9, x, y + tall / 2.0),
                ("nose.0", 0.9, x - 0.01, y),
                ("nose.1", 0.9, x + 0.01, y),
                ("faceContour.5", 0.9, x, y - tall / 2.0),
            ]);
            found["kind"] = json!("face");
            found
        };
        let with_body = |x: f64, y: f64, neck: f64| {
            body(&[("head_joint", 0.9, x, y), ("neck_1_joint", 0.9, x, neck)])
        };
        let found = |subjects: &[serde_json::Value]| {
            let heads = heads(&picture(subjects)).expect("read");
            let round = heads.iter().map(|head| (head.x.round(), head.size.round()));
            round.collect::<Vec<_>>()
        };
        assert_eq!(found(&[face(0.5, 0.6, 0.25)]), [(640.0, 207.0)]);
        // The body of the one on the right was missed, and the neck of the other one is hidden.
        let two = [
            with_body(0.3, 0.6, 0.55),
            face(0.7, 0.6, 0.2),
            face(0.31, 0.61, 0.2),
        ];
        assert_eq!(found(&two), [(384.0, 166.0), (896.0, 166.0)]);
        // Somebody seen from behind has no face, and a face far off says nothing.
        let behind = [with_body(0.3, 0.6, 0.4), face(0.7, 0.6, 0.02)];
        assert_eq!(found(&behind), [(384.0, 144.0)]);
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
