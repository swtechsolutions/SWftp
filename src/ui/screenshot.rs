//! Developer aid: save the app's own framebuffer to a PNG.
//!
//! `SWFTP_SCREENSHOT=out.png` captures the window after it has settled and exits;
//! `SWFTP_SCREENSHOT_DELAY` (seconds, default 2) controls when. Works even when the
//! desktop itself cannot be captured (locked screen, CI).

use std::io::Write;

/// Minimal PNG encoder (RGBA8, zlib via flate2).
pub fn write_png(path: &std::path::Path, width: usize, height: usize, rgba: &[u8]) -> std::io::Result<()> {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(data);
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc.sum().to_be_bytes());
    }
    let mut raw = Vec::with_capacity((width * 4 + 1) * height);
    for row in rgba.chunks(width * 4).take(height) {
        raw.push(0); // filter: none
        raw.extend_from_slice(row);
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(&raw)?;
    let idat = z.finish()?;
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &idat);
    chunk(&mut out, b"IEND", &[]);
    std::fs::write(path, out)
}

pub struct AutoShot {
    path: std::path::PathBuf,
    at: f64,
    requested: bool,
    /// Filled in by egui's screenshot callback once the frame has been captured.
    shot: std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<egui::ColorImage>>>>,
}

impl AutoShot {
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os("SWFTP_SCREENSHOT")?;
        let at = std::env::var("SWFTP_SCREENSHOT_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(2.0);
        Some(Self { path: path.into(), at, requested: false, shot: Default::default() })
    }

    /// Call once per frame. Returns true when the screenshot was written.
    pub fn tick(&mut self, ctx: &egui::Context) -> bool {
        let now = ctx.input(|i| i.time);
        if !self.requested && now >= self.at {
            let (slot, repaint) = (self.shot.clone(), ctx.clone());
            let done = egui::ScreenshotCallback::new(move |image| {
                *slot.lock().unwrap() = Some(image);
                repaint.request_repaint();
            });
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(done));
            self.requested = true;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let shot = self.shot.lock().unwrap().take();
        if let Some(img) = shot {
            let bytes: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
            match write_png(&self.path, img.resolution()[0], img.resolution()[1], &bytes) {
                Ok(()) => eprintln!("screenshot saved to {}", self.path.display()),
                Err(e) => eprintln!("screenshot failed: {e}"),
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return true;
        }
        false
    }
}
