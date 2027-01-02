//! The few things a frame needs done to it, on one channel at a time.

use crate::moving_pictures::{Place, PIXEL_BYTES};

/// One channel of a picture, or how much of something there is at each pixel.
#[derive(Debug, Clone, PartialEq)]
pub struct Plane {
    pub width: usize,
    pub height: usize,
    pub data: Vec<f32>,
}

/// A frame as the system gives it, four bytes a pixel.
#[derive(Clone, Copy)]
pub struct Frame<'a> {
    pub width: usize,
    pub height: usize,
    pub data: &'a [u8],
}

/// Where each pixel of a row falls between two others, and how far along.
fn between(from: f64, length: f64, count: usize, most: usize) -> Vec<(usize, usize, f32)> {
    let step = length / count as f64;
    (0..count)
        .map(|index| {
            let at = (from + (index as f64 + 0.5) * step - 0.5).clamp(0.0, (most - 1) as f64);
            let before = at as usize;
            (before, (before + 1).min(most - 1), at.fract() as f32)
        })
        .collect()
}

impl Frame<'_> {
    fn sampled(&self, place: Place, size: (usize, usize), value: impl Fn(&[u8]) -> f32) -> Plane {
        let across = between(place.x, place.width, size.0, self.width);
        let down = between(place.y, place.height, size.1, self.height);
        let at = |x: usize, y: usize| {
            let start = (y * self.width + x) * PIXEL_BYTES;
            value(&self.data[start..start + PIXEL_BYTES])
        };
        let mut data = Vec::with_capacity(size.0 * size.1);
        for (top, bottom, low) in down {
            for (left, right, along) in &across {
                let upper = at(*left, top) * (1.0 - along) + at(*right, top) * along;
                let lower = at(*left, bottom) * (1.0 - along) + at(*right, bottom) * along;
                data.push(upper * (1.0 - low) + lower * low);
            }
        }
        Plane {
            width: size.0,
            height: size.1,
            data,
        }
    }

    /// A piece of the frame at another size, in blue, green and red.
    pub fn piece(&self, place: Place, size: (usize, usize)) -> [Plane; 3] {
        [0, 1, 2].map(|channel| self.sampled(place, size, |pixel| f32::from(pixel[channel])))
    }

    /// The same, only light and dark.
    pub fn grey(&self, place: Place, size: (usize, usize)) -> Plane {
        self.sampled(place, size, |pixel| {
            0.114 * f32::from(pixel[0]) + 0.587 * f32::from(pixel[1]) + 0.299 * f32::from(pixel[2])
        })
    }
}

impl Plane {
    #[cfg(test)]
    pub fn new(width: usize, height: usize, value: impl Fn(usize, usize) -> f32) -> Plane {
        let mut data = Vec::with_capacity(width * height);
        for y in 0..height {
            data.extend((0..width).map(|x| value(x, y)));
        }
        Plane {
            width,
            height,
            data,
        }
    }

    pub fn mean(&self) -> f32 {
        self.data.iter().sum::<f32>() / self.data.len().max(1) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slope() -> Vec<u8> {
        // Blue grows to the right, green grows down, red is always 9.
        (0..6)
            .flat_map(|y| (0..8).flat_map(move |x| [x as u8 * 10, y as u8 * 10, 9, 255]))
            .collect()
    }

    #[test]
    fn a_piece_of_a_frame_falls_between_its_pixels() {
        let data = slope();
        let frame = Frame {
            width: 8,
            height: 6,
            data: &data,
        };
        let whole = Place {
            x: 0.0,
            y: 0.0,
            width: 8.0,
            height: 6.0,
        };
        let [blue, green, red] = frame.piece(whole, (8, 6));
        assert_eq!((blue.data[3], green.data[2 * 8]), (30.0, 20.0));
        assert!(red.data.iter().all(|value| (value - 9.0).abs() < 1e-4));
        let part = Place {
            x: 2.0,
            y: 1.0,
            width: 2.0,
            height: 2.0,
        };
        let [blue, ..] = frame.piece(part, (4, 4));
        assert_eq!(&blue.data[..4], [17.5, 22.5, 27.5, 32.5]);
        assert!(
            (frame.grey(part, (1, 1)).data[0] - (0.114 * 25.0 + 0.587 * 15.0 + 0.299 * 9.0)).abs()
                < 1e-3
        );
    }
}
