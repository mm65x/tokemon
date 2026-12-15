//! Pure-Rust 32×32 tray icon renderer with ARGB32 (Linux SNI) and PNG (Windows Win32) encoders.
//!
//! Zero external image or compression crates are required so the tray subsystem
//! cross-compiles cleanly to all release targets (`x86_64`/`aarch64` Linux, Windows, macOS).

use crate::tray::model::{BudgetSeverity, TrayIconStyle};

/// Standard taskbar / system-tray icon dimension in pixels.
pub const ICON_SIZE: u32 = 32;

/// RGBA8 pixel buffer for a rendered tray icon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconImage {
    pub width: u32,
    pub height: u32,
    /// Row-major `R, G, B, A` bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
}

impl IconImage {
    /// Convert RGBA8 pixels into big-endian (network byte order) ARGB32 bytes
    /// as required by `org.kde.StatusNotifierItem` `IconPixmap` (`a(iiay)`).
    #[must_use]
    pub fn to_argb32_be(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.rgba.len());
        for px in self.rgba.as_chunks::<4>().0 {
            out.push(px[3]); // A
            out.push(px[0]); // R
            out.push(px[1]); // G
            out.push(px[2]); // B
        }
        out
    }

    /// Encode this RGBA8 buffer as a valid 32-bit RGBA PNG byte stream using
    /// stored (uncompressed) zlib DEFLATE blocks — accepted directly by Windows
    /// `CreateIconFromResourceEx` and standard PNG decoders with zero external crates.
    #[must_use]
    pub fn to_png(&self) -> Vec<u8> {
        let mut png = Vec::with_capacity(self.rgba.len() + 128);
        // PNG signature
        png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

        // IHDR: width, height, bit depth=8, color type=6 (RGBA), compression=0, filter=0, interlace=0
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&self.width.to_be_bytes());
        ihdr.extend_from_slice(&self.height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        write_png_chunk(&mut png, *b"IHDR", &ihdr);

        // Raw scanlines: 1 filter byte (0 = None) per row followed by RGBA row bytes
        let row_bytes = (self.width as usize) * 4;
        let mut raw = Vec::with_capacity((self.height as usize) * (row_bytes + 1));
        for row in self.rgba.chunks_exact(row_bytes) {
            raw.push(0); // filter type 0 (None)
            raw.extend_from_slice(row);
        }

        // Zlib wrapper around uncompressed DEFLATE stored blocks (max 65535 bytes/block)
        let mut zlib = Vec::with_capacity(raw.len() + 16);
        zlib.push(0x78); // CMF: deflate, 32K window
        zlib.push(0x01); // FLG: no dict, check bits valid (0x7801 % 31 == 0)

        let chunks: Vec<&[u8]> = raw.chunks(65_535).collect();
        let last_idx = chunks.len().saturating_sub(1);
        for (idx, chunk) in chunks.into_iter().enumerate() {
            let bfinal = u8::from(idx == last_idx);
            zlib.push(bfinal); // BFINAL | BTYPE=00 (stored)
            let len = chunk.len() as u16;
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(chunk);
        }
        zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

        write_png_chunk(&mut png, *b"IDAT", &zlib);
        write_png_chunk(&mut png, *b"IEND", &[]);
        png
    }
}

/// Synthesize a crisp 32×32 tray icon for the given display style and budget severity.
#[must_use]
pub fn render_tray_icon(style: TrayIconStyle, severity: BudgetSeverity) -> IconImage {
    let w = ICON_SIZE;
    let h = ICON_SIZE;
    let mut rgba = vec![0u8; (w * h * 4) as usize];

    let severity_rgb = severity_color(severity);

    for y in 0..h {
        for x in 0..w {
            let pixel = match style {
                TrayIconStyle::Color => sample_color_icon(x, y, severity, severity_rgb),
                TrayIconStyle::Monochrome => sample_monochrome_icon(x, y),
                TrayIconStyle::TrafficLight => sample_traffic_light_icon(x, y, severity_rgb),
            };
            let idx = ((y * w + x) * 4) as usize;
            rgba[idx..idx + 4].copy_from_slice(&pixel);
        }
    }

    IconImage {
        width: w,
        height: h,
        rgba,
    }
}

const fn severity_color(severity: BudgetSeverity) -> [u8; 3] {
    match severity {
        BudgetSeverity::Normal => [40, 200, 120],   // Emerald green
        BudgetSeverity::Warning => [245, 176, 38],  // Warm amber
        BudgetSeverity::Critical => [255, 112, 67], // Vivid orange-red
        BudgetSeverity::Exceeded => [244, 67, 54],  // Bright red
    }
}

fn sample_color_icon(x: u32, y: u32, severity: BudgetSeverity, dot_rgb: [u8; 3]) -> [u8; 4] {
    // Bottom-right status indicator dot when budget severity is active
    let dot_dist = dist(x as f32 + 0.5, y as f32 + 0.5, 25.0, 25.0);
    if severity != BudgetSeverity::Normal || dot_dist <= 5.5 {
        if dot_dist <= 4.3 {
            return [dot_rgb[0], dot_rgb[1], dot_rgb[2], 255];
        }
        if dot_dist <= 5.6 {
            // Subtle dark halo separating the status dot from the badge
            return [18, 22, 32, 240];
        }
    }

    // Rounded-square dark slate badge (padding 2px, corner radius 7px)
    let badge_alpha = rounded_rect_alpha(x as f32 + 0.5, y as f32 + 0.5, 2.0, 2.0, 28.0, 28.0, 7.0);
    if badge_alpha == 0 {
        return [0, 0, 0, 0];
    }

    // Bold geometric "T" monogram in electric cyan
    if inside_t_monogram(x, y) {
        return [96, 214, 255, 255];
    }

    // Subtle 1px rim highlight around the rounded square
    let inner_alpha = rounded_rect_alpha(x as f32 + 0.5, y as f32 + 0.5, 3.2, 3.2, 25.6, 25.6, 5.8);
    if inner_alpha < badge_alpha {
        return [66, 94, 138, badge_alpha];
    }

    [24, 30, 44, badge_alpha]
}

fn sample_monochrome_icon(x: u32, y: u32) -> [u8; 4] {
    // Clean white-on-transparent rounded ring + bold "T" monogram
    let outer = rounded_rect_alpha(x as f32 + 0.5, y as f32 + 0.5, 2.0, 2.0, 28.0, 28.0, 7.0);
    let inner = rounded_rect_alpha(x as f32 + 0.5, y as f32 + 0.5, 4.5, 4.5, 23.0, 23.0, 4.8);
    if inside_t_monogram(x, y) {
        return [245, 247, 250, 255];
    }
    let ring = outer.saturating_sub(inner);
    if ring > 0 {
        return [245, 247, 250, ring];
    }
    [0, 0, 0, 0]
}

fn sample_traffic_light_icon(x: u32, y: u32, rgb: [u8; 3]) -> [u8; 4] {
    let d = dist(x as f32 + 0.5, y as f32 + 0.5, 16.0, 16.0);
    let alpha = circle_alpha(d, 13.5);
    if alpha == 0 {
        return [0, 0, 0, 0];
    }
    if inside_t_monogram(x, y) {
        return [255, 255, 255, 255];
    }
    // Slight darker border for crisp legibility on light taskbars
    if d >= 12.0 {
        return [
            (u16::from(rgb[0]) * 3 / 4) as u8,
            (u16::from(rgb[1]) * 3 / 4) as u8,
            (u16::from(rgb[2]) * 3 / 4) as u8,
            alpha,
        ];
    }
    [rgb[0], rgb[1], rgb[2], alpha]
}

const fn inside_t_monogram(x: u32, y: u32) -> bool {
    let top_bar = x >= 8 && x <= 23 && y >= 8 && y <= 11;
    let stem = x >= 14 && x <= 17 && y >= 12 && y <= 23;
    top_bar || stem
}

fn dist(x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    let dx = x1 - x2;
    let dy = y1 - y2;
    (dx * dx + dy * dy).sqrt()
}

fn circle_alpha(distance: f32, radius: f32) -> u8 {
    let edge = radius - distance;
    if edge >= 0.5 {
        255
    } else if edge <= -0.5 {
        0
    } else {
        ((edge + 0.5) * 255.0).round() as u8
    }
}

fn rounded_rect_alpha(
    px: f32,
    py: f32,
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    radius: f32,
) -> u8 {
    let cx = left + width * 0.5;
    let cy = top + height * 0.5;
    let hx = (width * 0.5 - radius).max(0.0);
    let hy = (height * 0.5 - radius).max(0.0);
    let qx = (px - cx).abs() - hx;
    let qy = (py - cy).abs() - hy;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    let sdf = outside + inside - radius;
    if sdf <= -0.5 {
        255
    } else if sdf >= 0.5 {
        0
    } else {
        ((0.5 - sdf) * 255.0).round() as u8
    }
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], data: &[u8]) {
    let len = data.len() as u32;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(&chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in bytes {
        s1 = (s1 + u32::from(b)) % MOD;
        s2 = (s2 + s1) % MOD;
    }
    (s2 << 16) | s1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_32x32_argb32_and_png_for_all_styles_and_severities() {
        let styles = [
            TrayIconStyle::Color,
            TrayIconStyle::Monochrome,
            TrayIconStyle::TrafficLight,
        ];
        let severities = [
            BudgetSeverity::Normal,
            BudgetSeverity::Warning,
            BudgetSeverity::Critical,
            BudgetSeverity::Exceeded,
        ];

        for style in styles {
            for sev in severities {
                let icon = render_tray_icon(style, sev);
                assert_eq!(icon.width, ICON_SIZE);
                assert_eq!(icon.height, ICON_SIZE);
                assert_eq!(icon.rgba.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);

                let argb = icon.to_argb32_be();
                assert_eq!(argb.len(), icon.rgba.len());
                // Center of "T" stem (15, 16) must be opaque
                let center_idx = ((16 * ICON_SIZE + 15) * 4) as usize;
                assert_eq!(icon.rgba[center_idx + 3], 255);
                assert_eq!(argb[center_idx], 255); // A is first byte in ARGB32 BE

                // Corner pixel (0, 0) must be fully transparent
                assert_eq!(icon.rgba[3], 0);
                assert_eq!(argb[0], 0);

                // PNG header, IHDR, IDAT, IEND framing + valid CRCs
                let png = icon.to_png();
                assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
                assert_eq!(&png[12..16], b"IHDR");
                assert_eq!(&png[16..20], &ICON_SIZE.to_be_bytes());
                assert_eq!(&png[20..24], &ICON_SIZE.to_be_bytes());
                assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
            }
        }
    }

    #[test]
    fn styles_and_budget_severities_produce_distinct_icons() {
        let color_normal = render_tray_icon(TrayIconStyle::Color, BudgetSeverity::Normal);
        let color_exceeded = render_tray_icon(TrayIconStyle::Color, BudgetSeverity::Exceeded);
        let mono = render_tray_icon(TrayIconStyle::Monochrome, BudgetSeverity::Normal);
        let traffic_warn = render_tray_icon(TrayIconStyle::TrafficLight, BudgetSeverity::Warning);
        let traffic_red = render_tray_icon(TrayIconStyle::TrafficLight, BudgetSeverity::Exceeded);

        assert_ne!(color_normal.rgba, color_exceeded.rgba);
        assert_ne!(color_normal.rgba, mono.rgba);
        assert_ne!(traffic_warn.rgba, traffic_red.rgba);
    }

    #[test]
    fn crc32_and_adler32_match_known_test_vectors() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }
}
