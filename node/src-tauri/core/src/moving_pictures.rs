//! The frames of a video, and what macOS sees in them. A thin and safe layer
//! over `moving_pictures.m`: nothing is decided here. Other systems have none of
//! it, and the node offers no work there that needs it.

/// One pixel is blue, green, red and a byte that says nothing.
pub const PIXEL_BYTES: usize = 4;

/// A face and the middle of its mouth, in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Face {
    pub middle: f64,
    pub top: f64,
    pub width: f64,
    pub mouth: (f64, f64),
}

/// A piece of a picture, in pixels from its top left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Place {
    /// All of a picture.
    pub fn whole((width, height): (usize, usize)) -> Place {
        Place {
            x: 0.0,
            y: 0.0,
            width: width as f64,
            height: height as f64,
        }
    }

    /// The middle of a picture in another shape, without stretching it.
    pub fn middle((width, height): (usize, usize), shape: f64) -> Place {
        let (width, height) = (width as f64, height as f64);
        let (across, down) = (width.min(height * shape), height.min(width / shape));
        Place {
            x: (width - across) / 2.0,
            y: (height - down) / 2.0,
            width: across,
            height: down,
        }
    }
}

#[cfg(target_os = "macos")]
mod native {
    use super::{Face, Place, PIXEL_BYTES};
    use anyhow::{anyhow, Context, Result};
    use std::ffi::{c_char, c_double, c_int, c_void, CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::NonNull;

    extern "C" {
        fn mere_frames_open(
            path: *const c_char,
            width: *mut usize,
            height: *mut usize,
            fps: *mut c_double,
            why: *mut c_char,
            room: usize,
        ) -> *mut c_void;
        fn mere_frames_next(
            handle: *mut c_void,
            into: *mut u8,
            why: *mut c_char,
            room: usize,
        ) -> c_int;
        fn mere_frames_close(handle: *mut c_void);
        fn mere_film_open(
            path: *const c_char,
            width: usize,
            height: usize,
            fps: c_int,
            sound: *const c_char,
            why: *mut c_char,
            room: usize,
        ) -> *mut c_void;
        fn mere_film_add(
            handle: *mut c_void,
            frame: *const u8,
            length: c_double,
            why: *mut c_char,
            room: usize,
        ) -> c_int;
        fn mere_film_close(
            handle: *mut c_void,
            keep: c_int,
            length: c_double,
            why: *mut c_char,
            room: usize,
        ) -> c_int;
        fn mere_picture_size(path: *const c_char, width: *mut usize, height: *mut usize) -> c_int;
        fn mere_picture_piece(
            path: *const c_char,
            x: c_double,
            y: c_double,
            width: c_double,
            height: c_double,
            to_width: usize,
            to_height: usize,
            to: *const c_char,
        ) -> c_int;
        fn mere_faces(
            frame: *const u8,
            width: usize,
            height: usize,
            into: *mut c_double,
            most: usize,
        ) -> usize;
    }

    /// Room for what went wrong, in the system's words.
    struct Why([c_char; 400]);

    impl Why {
        fn new() -> Self {
            Why([0; 400])
        }
        fn error(&self, what: &str) -> anyhow::Error {
            // SAFETY: the buffer starts as zeros and the other side always ends what it writes with one.
            let said = unsafe { CStr::from_ptr(self.0.as_ptr()) }.to_string_lossy();
            anyhow!("{what}: {said}")
        }
    }

    fn c_path(path: &Path) -> Result<CString> {
        CString::new(path.as_os_str().as_bytes()).context("a file name has a zero in it")
    }

    pub struct Frames {
        handle: NonNull<c_void>,
        pub width: usize,
        pub height: usize,
    }

    impl Frames {
        pub fn open(path: &Path) -> Result<Self> {
            let (name, mut why) = (c_path(path)?, Why::new());
            let (mut width, mut height, mut fps) = (0, 0, 0.0);
            // SAFETY: every pointer is to something alive for the whole call, and the room given is what there is.
            let handle = unsafe {
                mere_frames_open(
                    name.as_ptr(),
                    &mut width,
                    &mut height,
                    &mut fps,
                    why.0.as_mut_ptr(),
                    why.0.len(),
                )
            };
            let handle =
                NonNull::new(handle).ok_or_else(|| why.error("a take could not be read"))?;
            Ok(Frames {
                handle,
                width,
                height,
            })
        }

        /// The next frame, or false when there are no more.
        pub fn next(&mut self, into: &mut Vec<u8>) -> Result<bool> {
            into.resize(self.width * self.height * PIXEL_BYTES, 0);
            let mut why = Why::new();
            // SAFETY: `into` holds one whole frame of the size this video said it has.
            let got = unsafe {
                mere_frames_next(
                    self.handle.as_ptr(),
                    into.as_mut_ptr(),
                    why.0.as_mut_ptr(),
                    why.0.len(),
                )
            };
            match got {
                1 => Ok(true),
                0 => Ok(false),
                _ => Err(why.error("a take broke off")),
            }
        }
    }

    impl Drop for Frames {
        fn drop(&mut self) {
            // SAFETY: the handle came from `mere_frames_open` and is given back once.
            unsafe { mere_frames_close(self.handle.as_ptr()) }
        }
    }

    pub struct Film {
        handle: Option<NonNull<c_void>>,
        frame_bytes: usize,
        seconds: f64,
    }

    impl Film {
        /// `sound` plays under the whole of it.
        pub fn create(
            path: &Path,
            (width, height): (usize, usize),
            fps: u32,
            sound: &Path,
            seconds: f64,
        ) -> Result<Self> {
            let (name, sound, mut why) = (c_path(path)?, c_path(sound)?, Why::new());
            // SAFETY: as in `Frames::open`.
            let handle = unsafe {
                mere_film_open(
                    name.as_ptr(),
                    width,
                    height,
                    c_int::try_from(fps)?,
                    sound.as_ptr(),
                    why.0.as_mut_ptr(),
                    why.0.len(),
                )
            };
            let handle =
                NonNull::new(handle).ok_or_else(|| why.error("the take could not be started"))?;
            Ok(Film {
                handle: Some(handle),
                frame_bytes: width * height * PIXEL_BYTES,
                seconds,
            })
        }

        pub fn add(&mut self, frame: &[u8]) -> Result<()> {
            let handle = self
                .handle
                .ok_or_else(|| anyhow!("the take is finished already"))?;
            if frame.len() != self.frame_bytes {
                return Err(anyhow!("a frame has another size than the take"));
            }
            let mut why = Why::new();
            // SAFETY: the frame has as many bytes as the size it was opened with takes.
            let added = unsafe {
                mere_film_add(
                    handle.as_ptr(),
                    frame.as_ptr(),
                    self.seconds,
                    why.0.as_mut_ptr(),
                    why.0.len(),
                )
            };
            if added == 1 {
                return Ok(());
            }
            Err(why.error("a frame could not be saved"))
        }

        pub fn finish(mut self) -> Result<()> {
            let mut why = Why::new();
            let Some(handle) = self.handle.take() else {
                return Ok(());
            };
            // SAFETY: the handle is taken out first, so it is given back once.
            let whole = unsafe {
                mere_film_close(
                    handle.as_ptr(),
                    1,
                    self.seconds,
                    why.0.as_mut_ptr(),
                    why.0.len(),
                )
            };
            if whole == 1 {
                return Ok(());
            }
            Err(why.error("the take could not be saved"))
        }
    }

    impl Drop for Film {
        fn drop(&mut self) {
            if let Some(handle) = self.handle.take() {
                // SAFETY: only a film that was not finished still has its handle.
                unsafe {
                    mere_film_close(handle.as_ptr(), 0, 0.0, std::ptr::null_mut(), 0);
                }
            }
        }
    }

    pub fn picture_size(path: &Path) -> Result<(usize, usize)> {
        let (name, mut width, mut height) = (c_path(path)?, 0, 0);
        // SAFETY: as in `Frames::open`.
        let read = unsafe { mere_picture_size(name.as_ptr(), &mut width, &mut height) };
        if read == 1 && width > 0 && height > 0 {
            return Ok((width, height));
        }
        Err(anyhow!("the picture could not be read"))
    }

    pub fn save_piece(
        path: &Path,
        piece: Place,
        (width, height): (usize, usize),
        to: &Path,
    ) -> Result<()> {
        let (name, to) = (c_path(path)?, c_path(to)?);
        // SAFETY: both names live for the whole call.
        let saved = unsafe {
            mere_picture_piece(
                name.as_ptr(),
                piece.x,
                piece.y,
                piece.width,
                piece.height,
                width,
                height,
                to.as_ptr(),
            )
        };
        if saved == 1 {
            return Ok(());
        }
        Err(anyhow!("a piece of the picture could not be saved"))
    }

    pub fn faces(frame: &[u8], width: usize, height: usize) -> Vec<Face> {
        const MOST: usize = 8;
        const NUMBERS: usize = 8;
        if frame.len() != width * height * PIXEL_BYTES {
            return Vec::new();
        }
        let mut found = [0.0; MOST * NUMBERS];
        // SAFETY: the frame's length was just checked, and there is room for `MOST` faces.
        let count = unsafe { mere_faces(frame.as_ptr(), width, height, found.as_mut_ptr(), MOST) };
        found
            .as_chunks::<NUMBERS>()
            .0
            .iter()
            .take(count)
            .filter(|face| face[5] > 0.0)
            .map(|face| Face {
                middle: (face[0] + face[2]) / 2.0,
                top: face[1],
                width: face[2] - face[0],
                mouth: (face[6], face[7]),
            })
            .collect()
    }
}

#[cfg(target_os = "macos")]
pub use native::{faces, picture_size, save_piece, Film, Frames};

#[cfg(not(target_os = "macos"))]
mod elsewhere {
    use super::{Face, Place};
    use anyhow::{anyhow, Result};
    use std::path::Path;

    fn none<T>() -> Result<T> {
        Err(anyhow!("this needs a Mac"))
    }

    pub struct Frames {
        pub width: usize,
        pub height: usize,
    }

    impl Frames {
        pub fn open(_: &Path) -> Result<Self> {
            none()
        }
        pub fn next(&mut self, _: &mut Vec<u8>) -> Result<bool> {
            none()
        }
    }

    pub struct Film;

    impl Film {
        pub fn create(_: &Path, _: (usize, usize), _: u32, _: &Path, _: f64) -> Result<Self> {
            none()
        }
        pub fn add(&mut self, _: &[u8]) -> Result<()> {
            none()
        }
        pub fn finish(self) -> Result<()> {
            none()
        }
    }

    pub fn picture_size(_: &Path) -> Result<(usize, usize)> {
        none()
    }
    pub fn save_piece(_: &Path, _: Place, _: (usize, usize), _: &Path) -> Result<()> {
        none()
    }
    pub fn faces(_: &[u8], _: usize, _: usize) -> Vec<Face> {
        Vec::new()
    }
}

#[cfg(not(target_os = "macos"))]
pub use elsewhere::{faces, picture_size, save_piece, Film, Frames};
