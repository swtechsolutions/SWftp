// Procedurally drawn SWftp icon: orange circuit-trace arrows on dark teal (the Southwest Tech
// Solutions brand colours).
//
// Shared by the binary (window icon) and build.rs (Windows .exe icon) via `include!`,
// so it must stay dependency-free and use plain `//` comments.

/// Renders the icon as straight (non-premultiplied) RGBA, `size` x `size`, anti-aliased.
#[allow(dead_code)]
pub fn render_icon_rgba(size: usize) -> Vec<u8> {
    const SS: usize = 4; // supersamples per axis
    let scale = 64.0 / size as f32; // drawing is designed on a 64-unit grid
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let (mut sr, mut sg, mut sb, mut covered) = (0.0f32, 0.0f32, 0.0f32, 0usize);
            for sy in 0..SS {
                for sx in 0..SS {
                    let fx = (x as f32 + (sx as f32 + 0.5) / SS as f32) * scale;
                    let fy = (y as f32 + (sy as f32 + 0.5) / SS as f32) * scale;
                    if let Some((r, g, b)) = icon_sample(fx, fy) {
                        sr += r;
                        sg += g;
                        sb += b;
                        covered += 1;
                    }
                }
            }
            if covered == 0 {
                continue;
            }
            let n = covered as f32;
            let i = (y * size + x) * 4;
            rgba[i] = (sr / n).round() as u8;
            rgba[i + 1] = (sg / n).round() as u8;
            rgba[i + 2] = (sb / n).round() as u8;
            rgba[i + 3] = ((covered * 255) as f32 / (SS * SS) as f32).round() as u8;
        }
    }
    rgba
}

/// Colour at a point on the 64-unit grid, or `None` if transparent.
///
/// The design follows the Southwest Tech Solutions logo: orange circuit traces that start at a
/// ring-shaped node and bend at 45 degrees. Here two traces end in arrowheads, one pointing
/// right (upload) and one left (download), on the brand's dark teal.
fn icon_sample(fx: f32, fy: f32) -> Option<(f32, f32, f32)> {
    let size = 64.0f32;
    let corner = 14.0;
    let (cx, cy) = (fx.clamp(corner, size - corner), fy.clamp(corner, size - corner));
    if (fx - cx).powi(2) + (fy - cy).powi(2) > corner * corner {
        return None;
    }
    // Distance from the point to the segment a-b.
    let seg = |ax: f32, ay: f32, bx: f32, by: f32| {
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((fx - ax) * dx + (fy - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        ((fx - ax - t * dx).powi(2) + (fy - ay - t * dy).powi(2)).sqrt()
    };
    let ring = |x: f32, y: f32| {
        let d = ((fx - x).powi(2) + (fy - y).powi(2)).sqrt();
        (2.6..=5.4).contains(&d)
    };
    // Arrowhead with its tip at (tx, ty), pointing right (dir 1) or left (dir -1).
    let head = |tx: f32, ty: f32, dir: f32| {
        let along = (tx - fx) * dir; // 0 at the tip, growing towards the base
        (0.0..=9.0).contains(&along) && (fy - ty).abs() <= along * 0.85
    };
    const W: f32 = 2.4; // half the trace width
    // Upload: node on the left, kinks down, arrow points right.
    let up = ring(13.0, 20.0)
        || seg(18.0, 20.0, 26.0, 20.0) <= W
        || seg(26.0, 20.0, 32.0, 26.0) <= W
        || seg(32.0, 26.0, 46.0, 26.0) <= W
        || head(55.0, 26.0, 1.0);
    // Download: the same shape turned half a circle.
    let down = ring(51.0, 44.0)
        || seg(46.0, 44.0, 38.0, 44.0) <= W
        || seg(38.0, 44.0, 32.0, 38.0) <= W
        || seg(32.0, 38.0, 18.0, 38.0) <= W
        || head(9.0, 38.0, -1.0);
    if up {
        return Some((236.0, 84.0, 12.0)); // brand orange, lifted slightly for contrast
    }
    if down {
        return Some((247.0, 144.0, 7.0)); // brand amber
    }
    // Background: the brand's dark teal (#17252a), a little lighter at the top.
    let t = fy / size;
    Some((34.0 - 14.0 * t, 54.0 - 20.0 * t, 61.0 - 22.0 * t))
}

/// Encodes several sizes into a Windows .ico (32-bit BMP entries with alpha).
#[allow(dead_code)]
pub fn encode_ico(sizes: &[usize]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes.iter().map(|&s| ico_bmp_entry(s, &render_icon_rgba(s))).collect();
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len();
    for (&s, img) in sizes.iter().zip(&images) {
        let dim = if s >= 256 { 0u8 } else { s as u8 }; // 0 means 256
        out.extend_from_slice(&[dim, dim, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes()); // colour planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(img.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += img.len();
    }
    for img in images {
        out.extend_from_slice(&img);
    }
    out
}

/// One .ico image (BITMAPINFOHEADER + pixels + mask); also what `CreateIconFromResourceEx` takes.
#[allow(dead_code)]
pub fn ico_bmp_entry(size: usize, rgba: &[u8]) -> Vec<u8> {
    let mask_row = size.div_ceil(32) * 4; // 1bpp AND mask, rows padded to 4 bytes
    let mut out = Vec::with_capacity(40 + size * size * 4 + mask_row * size);
    out.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER size
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // XOR + AND masks
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&((size * size * 4) as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]); // resolution + palette fields
    for y in (0..size).rev() {
        // bottom-up rows, BGRA
        for x in 0..size {
            let i = (y * size + x) * 4;
            out.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
        }
    }
    out.resize(out.len() + mask_row * size, 0); // alpha channel does the masking
    out
}
