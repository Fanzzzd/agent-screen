//! Off-main-thread JPEG encoding for Web Preview frames (ADR 0019).

use crate::mac::capture::{Frame, Latest};
use crate::mac::screenshot::{self, Format};
use crate::model::DisplayId;
use agent_screen_model::web_preview::MAX_PREVIEW_WIDTH;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static ENCODED_FRAMES: AtomicU64 = AtomicU64::new(0);
static MAIN_THREAD_ENCODES: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" {
    fn pthread_main_np() -> i32;
}

/// What one JPEG is encoded from.
pub(super) enum Source {
    /// A frame the capture stream already delivered.
    Buffer(Frame),
    /// A fresh screenshot of the display, for a feed with no frame yet.
    Display {
        display: DisplayId,
        pixels: (u32, u32),
        latest: Arc<Latest>,
    },
}

/// Encode `source` as a JPEG on a blocking worker, never on the main thread.
pub(super) async fn encode_off_main(source: Source) -> Result<Vec<u8>, String> {
    tokio::task::spawn_blocking(move || {
        // SAFETY: pthread_main_np has no preconditions.
        if unsafe { pthread_main_np() } == 1 {
            MAIN_THREAD_ENCODES.fetch_add(1, Ordering::Relaxed);
            debug_assert!(false, "web preview encoded on main thread");
        }
        let shot = match source {
            Source::Buffer(frame) => {
                screenshot::encode_pixel_buffer(&frame.0, MAX_PREVIEW_WIDTH as usize, Format::Jpeg)?
            }
            Source::Display {
                display,
                pixels,
                latest,
            } => {
                // The user can stop sharing while this worker is queued.
                if latest.user_stopped() {
                    return Err("user stopped sharing".to_owned());
                }
                screenshot::display(
                    display,
                    (f64::from(pixels.0), f64::from(pixels.1)),
                    Format::Jpeg,
                    None,
                )?
            }
        };
        ENCODED_FRAMES.fetch_add(1, Ordering::Relaxed);
        Ok(shot.data)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Frames encoded so far and how many ran on the main thread (a bug if not 0).
pub(super) fn counts() -> (u64, u64) {
    (
        ENCODED_FRAMES.load(Ordering::Relaxed),
        MAIN_THREAD_ENCODES.load(Ordering::Relaxed),
    )
}
