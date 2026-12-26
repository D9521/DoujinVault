//! Shared fixture builders for `doujinvault-core` integration test suites.

use image::{ImageBuffer, ImageFormat, Rgba};
use std::io::{Cursor, Write};
use std::path::Path;
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

/// Encode a tiny solid-color PNG with distinct RGBA marker color so tests can verify page order.
#[allow(dead_code)]
pub fn make_solid_png(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let img = ImageBuffer::from_pixel(width, height, Rgba(color));
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png)
        .expect("PNG encode must succeed");
    buf.into_inner()
}

/// Encode a minimal uncompressed RAR4 archive (method 0x30 = Store) in pure Rust
/// so `unrar` C++ decoding can be integration-tested without external `rar.exe`.
#[allow(dead_code)]
pub fn build_minimal_rar4(files: &[(&str, &[u8])]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    let mut out = Vec::new();
    out.extend_from_slice(&[0x52, 0x61, 0x72, 0x21, 0x1A, 0x07, 0x00]);

    let mut main_body = Vec::new();
    main_body.push(0x73u8);
    main_body.extend_from_slice(&0x0000u16.to_le_bytes());
    main_body.extend_from_slice(&13u16.to_le_bytes());
    main_body.extend_from_slice(&0u16.to_le_bytes());
    main_body.extend_from_slice(&0u32.to_le_bytes());
    let main_crc = (crc32(&main_body) & 0xFFFF) as u16;
    out.extend_from_slice(&main_crc.to_le_bytes());
    out.extend_from_slice(&main_body);

    for (name, data) in files {
        let name_bytes = name.as_bytes();
        let head_size = (32 + name_bytes.len()) as u16;
        let data_crc = crc32(data);
        let data_len = data.len() as u32;

        let mut fh = Vec::new();
        fh.push(0x74u8);
        fh.extend_from_slice(&0x8000u16.to_le_bytes());
        fh.extend_from_slice(&head_size.to_le_bytes());
        fh.extend_from_slice(&data_len.to_le_bytes());
        fh.extend_from_slice(&data_len.to_le_bytes());
        fh.push(0x02u8);
        fh.extend_from_slice(&data_crc.to_le_bytes());
        fh.extend_from_slice(&0u32.to_le_bytes());
        fh.push(20u8);
        fh.push(0x30u8);
        fh.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        fh.extend_from_slice(&0x20u32.to_le_bytes());
        fh.extend_from_slice(name_bytes);

        let fh_crc = (crc32(&fh) & 0xFFFF) as u16;
        out.extend_from_slice(&fh_crc.to_le_bytes());
        out.extend_from_slice(&fh);
        out.extend_from_slice(data);
    }

    let end_body = [0x7Bu8, 0x00, 0x40, 0x07, 0x00];
    let end_crc = (crc32(&end_body) & 0xFFFF) as u16;
    out.extend_from_slice(&end_crc.to_le_bytes());
    out.extend_from_slice(&end_body);

    out
}

#[allow(dead_code)]
pub fn write_cbz(path: &Path, entries: &[(&str, &[u8])]) {
    let file = std::fs::File::create(path).expect("create cbz");
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, data) in entries {
        zip.start_file(*name, opts).expect("start file");
        zip.write_all(data).expect("write data");
    }
    zip.finish().expect("finish zip");
}
