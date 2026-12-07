use anyhow::{anyhow, Result};

/// Build a valid PDF 1.4 document embedding one JPEG image per page (pure Rust, zero external deps).
/// Parses each JPEG's SOF0/SOF2 header to determine exact pixel width and height.
pub fn jpegs_to_pdf(jpegs: &[Vec<u8>]) -> Result<Vec<u8>> {
    if jpegs.is_empty() {
        return Err(anyhow!("Minimal 1 gambar JPEG diperlukan untuk membuat PDF"));
    }

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let mut offsets: Vec<usize> = vec![0]; // 1-indexed object offsets

    // Object 1: Catalog
    offsets.push(pdf.len());
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // Reserve Object 2 for Pages (we compute kids IDs deterministically: each page uses 3 objects)
    // Page i (0-based):
    //   page_obj  = 3 + i*3
    //   img_obj   = 4 + i*3
    //   cont_obj  = 5 + i*3
    let page_count = jpegs.len();
    let kids: String = (0..page_count)
        .map(|i| format!("{} 0 R", 3 + i * 3))
        .collect::<Vec<_>>()
        .join(" ");

    offsets.push(pdf.len());
    pdf.extend_from_slice(
        format!("2 0 obj\n<< /Type /Pages /Kids [ {kids} ] /Count {page_count} >>\nendobj\n")
            .as_bytes(),
    );

    for (i, jpg) in jpegs.iter().enumerate() {
        let (w, h) = parse_jpeg_dimensions(jpg).unwrap_or((595, 842));
        let page_id = 3 + i * 3;
        let img_id = 4 + i * 3;
        let cont_id = 5 + i * 3;

        // Scale to fit A4 (595 x 842 pt) preserving aspect ratio
        let (pw, ph) = (595.0_f64, 842.0_f64);
        let scale = (pw / w as f64).min(ph / h as f64);
        let draw_w = w as f64 * scale;
        let draw_h = h as f64 * scale;
        let x = (pw - draw_w) / 2.0;
        let y = (ph - draw_h) / 2.0;

        // Page object
        offsets.push(pdf.len());
        pdf.extend_from_slice(
            format!(
                "{page_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] \
                 /Resources << /XObject << /Im0 {img_id} 0 R >> >> /Contents {cont_id} 0 R >>\nendobj\n"
            )
            .as_bytes(),
        );

        // Image XObject (DCTDecode = raw JPEG bytes!)
        offsets.push(pdf.len());
        pdf.extend_from_slice(
            format!(
                "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {w} /Height {h} \
                 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
                jpg.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(jpg);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        // Content stream drawing the image centered on A4
        let stream = format!("q\n{draw_w:.2} 0 0 {draw_h:.2} {x:.2} {y:.2} cm\n/Im0 Do\nQ\n");
        offsets.push(pdf.len());
        pdf.extend_from_slice(
            format!(
                "{cont_id} 0 obj\n<< /Length {} >>\nstream\n{stream}endstream\nendobj\n",
                stream.len()
            )
            .as_bytes(),
        );
    }

    // Cross-reference table
    let xref_pos = pdf.len();
    let total_objs = offsets.len();
    pdf.extend_from_slice(format!("xref\n0 {total_objs}\n").as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }

    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {total_objs} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n"
        )
        .as_bytes(),
    );

    Ok(pdf)
}

/// Extract (width, height) from JPEG SOF0/SOF1/SOF2 marker.
fn parse_jpeg_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 9 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        if matches!(marker, 0xC0 | 0xC1 | 0xC2) {
            let h = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            let w = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
            if w > 0 && h > 0 {
                return Some((w, h));
            }
            return None;
        }
        if i + 4 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if seg_len < 2 {
            break;
        }
        i += 2 + seg_len;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_pdf_from_jpeg_bytes() {
        // Minimal fake JPEG with SOF0 header (width=100, height=200)
        let fake_jpg = vec![
            0xFF, 0xD8, // SOI
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0xC8, 0x00, 0x64, 0x03, 0x01, 0x11, 0x00,
            0xFF, 0xD9, // EOI
        ];
        assert_eq!(parse_jpeg_dimensions(&fake_jpg), Some((100, 200)));
        let pdf = jpegs_to_pdf(&[fake_jpg]).unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4\n"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        let as_str = String::from_utf8_lossy(&pdf);
        assert!(as_str.contains("/Width 100 /Height 200"));
        assert!(as_str.contains("/Count 1"));
    }
}
