// Procedurally drawn SWftp icon: rounded blue square with a white cloud + upload arrow.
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
fn icon_sample(fx: f32, fy: f32) -> Option<(f32, f32, f32)> {
    let size = 64.0f32;
    let circle = |cx: f32, cy: f32, r: f32| (fx - cx).powi(2) + (fy - cy).powi(2) <= r * r;
    let corner = 14.0;
    let (cx, cy) = (fx.clamp(corner, size - corner), fy.clamp(corner, size - corner));
    if (fx - cx).powi(2) + (fy - cy).powi(2) > corner * corner {
        return None;
    }
    let t = fy / size;
    let mut c = (60.0 + 30.0 * t, 110.0 + 40.0 * (1.0 - t), 255.0 - 40.0 * t);
    let cloud = circle(24.0, 34.0, 10.0)
        || circle(34.0, 27.0, 12.0)
        || circle(44.0, 35.0, 9.0)
        || ((34.0..=44.0).contains(&fy) && (24.0..=44.0).contains(&fx));
    if cloud {
        c = (255.0, 255.0, 255.0);
        let arrow_shaft = (fx - 34.0).abs() <= 2.5 && (30.0..=41.0).contains(&fy);
        let arrow_head = (26.0..=33.0).contains(&fy) && (fx - 34.0).abs() <= (fy - 26.0) * 0.9 + 0.5;
        if arrow_shaft || arrow_head {
            c = (60.0, 120.0, 245.0);
        }
    }
    Some(c)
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

#[allow(dead_code)]
fn ico_bmp_entry(size: usize, rgba: &[u8]) -> Vec<u8> {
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
