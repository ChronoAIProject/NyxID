use super::{Pixels, rgb_from_bgra};
use anyhow::{Context, Result};
use screencapturekit::{cv::CVPixelBufferLockFlags, prelude::*};
use std::{
    ffi::c_void,
    sync::{Arc, Mutex},
};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGDisplayCopyDisplayMode(display: u32) -> *mut c_void;
    fn CGDisplayModeGetWidth(mode: *mut c_void) -> usize;
    fn CGDisplayModeGetPixelWidth(mode: *mut c_void) -> usize;
    fn CGDisplayModeRelease(mode: *mut c_void);
}

pub struct Capture {
    stream: SCStream,
    latest: Arc<Mutex<Option<Pixels>>>,
}
impl Capture {
    pub fn for_display(_display: nyxid_machine::desktop::Display) -> Result<Self> {
        Self::new()
    }
    pub fn new() -> Result<Self> {
        let content = SCShareableContent::get()?;
        // SAFETY: This function only reads the system's current main display ID.
        let main_display_id = unsafe { CGMainDisplayID() };
        let display = content
            .displays()
            .into_iter()
            .find(|display| display.display_id() == main_display_id)
            .context("Screen Recording permission or main display unavailable")?;
        let points = [f64::from(display.width()), f64::from(display.height())];
        // The owner CUA driver maps native screenshot pixels to logical points.
        let backing_scale = display_backing_scale(main_display_id)?;
        let screen = points.map(|size| size * backing_scale);
        let scale = (1920.0 / points[0]).min(1200.0 / points[1]).min(1.0);
        let width = (points[0] * scale) as u32;
        let height = (points[1] * scale) as u32;
        let filter = SCContentFilter::create()
            .with_display(&display)
            .with_excluding_windows(&[])
            .build()?;
        let config = SCStreamConfiguration::new()
            .with_width(width)
            .with_height(height)
            .with_pixel_format(PixelFormat::BGRA)
            .with_shows_cursor(true)
            .with_minimum_frame_interval(&CMTime::new(1, 30));
        let mut stream = SCStream::new(&filter, &config)?;
        let latest = Arc::new(Mutex::new(None));
        let received = latest.clone();
        stream.add_output_handler(
            move |sample: CMSampleBuffer, kind: SCStreamOutputType| {
                if kind != SCStreamOutputType::Screen {
                    return;
                }
                let Some(buffer) = sample.pixel_buffer() else {
                    return;
                };
                let Ok(guard) = buffer.lock(CVPixelBufferLockFlags::READ_ONLY) else {
                    return;
                };
                // The read lock owns the pointer for the entire copy.
                let Some(bytes) = (unsafe { guard.as_slice() }) else {
                    return;
                };
                let width = buffer.width() as u32;
                let height = buffer.height() as u32;
                if let Ok(rgb) = rgb_from_bgra(width, height, buffer.bytes_per_row(), bytes)
                    && let Ok(mut latest) = received.lock()
                {
                    *latest = Some(Pixels {
                        width,
                        height,
                        screen,
                        rgb,
                    });
                }
            },
            SCStreamOutputType::Screen,
        )?;
        stream.start_capture()?;
        Ok(Self { stream, latest })
    }
    pub fn capture(&mut self) -> Result<Option<Pixels>> {
        Ok(self
            .latest
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop capture stopped"))?
            .as_ref()
            .cloned())
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.stream.stop_capture();
    }
}

fn display_backing_scale(display: u32) -> Result<f64> {
    // SAFETY: The returned mode is retained. Check it for null before reading
    // its dimensions and release it once both reads have finished.
    let (point_width, pixel_width) = unsafe {
        let mode = CGDisplayCopyDisplayMode(display);
        anyhow::ensure!(!mode.is_null(), "main display mode unavailable");
        let point_width = CGDisplayModeGetWidth(mode);
        let pixel_width = CGDisplayModeGetPixelWidth(mode);
        CGDisplayModeRelease(mode);
        (point_width, pixel_width)
    };
    anyhow::ensure!(
        point_width > 0 && pixel_width > 0,
        "invalid main display mode"
    );
    Ok((pixel_width as f64 / point_width as f64).max(1.0))
}
