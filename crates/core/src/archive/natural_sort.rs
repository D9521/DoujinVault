//! Zero-allocation natural sort comparator and archive image entry filtering.

use std::cmp::Ordering;

/// Allow common manga raster image formats matching `image` crate's pure-Rust features
/// (`jpeg`, `png`, `webp`, `gif`, `bmp`, `tiff`).
pub fn is_supported_image_ext(path: &str) -> bool {
    let ext = match path.rsplit('.').next() {
        Some(e) if path.contains('.') => e,
        _ => return false,
    };
    ext.eq_ignore_ascii_case("jpg")
        || ext.eq_ignore_ascii_case("jpeg")
        || ext.eq_ignore_ascii_case("png")
        || ext.eq_ignore_ascii_case("webp")
        || ext.eq_ignore_ascii_case("gif")
        || ext.eq_ignore_ascii_case("bmp")
        || ext.eq_ignore_ascii_case("tif")
        || ext.eq_ignore_ascii_case("tiff")
}

/// Filter out macOS metadata forks (`__MACOSX/`), dotfiles (`.DS_Store`, `._01.jpg`),
/// directories, and unsupported image formats.
pub fn is_valid_archive_image_entry(raw_path: &str) -> bool {
    if raw_path.is_empty() || raw_path.ends_with('/') || raw_path.ends_with('\\') {
        return false;
    }
    for segment in raw_path.split(['/', '\\']) {
        if segment.is_empty() {
            continue;
        }
        if segment.eq_ignore_ascii_case("__MACOSX") || segment.starts_with('.') {
            return false;
        }
    }
    is_supported_image_ext(raw_path)
}

/// Natural order comparison: `"2.jpg" < "10.jpg"`, case-insensitive ASCII,
/// arbitrary-length integer runs (no `u64` overflow), deterministic tie-breaking.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);

    while i < ab.len() && j < bb.len() {
        let ca = ab[i];
        let cb = bb[j];

        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let start_a = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let start_b = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }

            let num_a = &ab[start_a..i];
            let num_b = &bb[start_b..j];

            let trim_a = strip_leading_zeros(num_a);
            let trim_b = strip_leading_zeros(num_b);

            let ord = trim_a
                .len()
                .cmp(&trim_b.len())
                .then_with(|| trim_a.cmp(trim_b))
                .then_with(|| num_a.len().cmp(&num_b.len()));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let la = normalize_sep(ca).to_ascii_lowercase();
            let lb = normalize_sep(cb).to_ascii_lowercase();
            let ord = la.cmp(&lb);
            if ord != Ordering::Equal {
                return ord;
            }
            i += 1;
            j += 1;
        }
    }

    ab.len().cmp(&bb.len()).then_with(|| a.cmp(b))
}

fn strip_leading_zeros(digits: &[u8]) -> &[u8] {
    let first_nonzero = digits.iter().position(|&b| b != b'0');
    match first_nonzero {
        Some(idx) => &digits[idx..],
        None => &digits[digits.len().saturating_sub(1)..],
    }
}

fn normalize_sep(b: u8) -> u8 {
    if b == b'\\' { b'/' } else { b }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sort_orders_numeric_filenames_properly() {
        let mut names = vec![
            "10.jpg",
            "2.jpg",
            "1.jpg",
            "100.jpg",
            "20.jpg",
            "03.jpg",
            "page_12.png",
            "page_2.png",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec![
                "1.jpg",
                "2.jpg",
                "03.jpg",
                "10.jpg",
                "20.jpg",
                "100.jpg",
                "page_2.png",
                "page_12.png",
            ]
        );
    }

    #[test]
    fn natural_sort_handles_arbitrary_huge_numbers_without_overflow() {
        let a = "img_99999999999999999999999999999.jpg";
        let b = "img_100000000000000000000000000000.jpg";
        assert_eq!(natural_cmp(a, b), Ordering::Less);
    }

    #[test]
    fn filters_macosx_hidden_and_non_image_entries() {
        assert!(is_valid_archive_image_entry("001.jpg"));
        assert!(is_valid_archive_image_entry("ch1/002.JPEG"));
        assert!(is_valid_archive_image_entry("images\\003.png"));
        assert!(is_valid_archive_image_entry("pages/004.WeBp"));
        assert!(is_valid_archive_image_entry("pages/005.gif"));
        assert!(is_valid_archive_image_entry("pages/006.BMP"));
        assert!(is_valid_archive_image_entry("pages/007.tif"));
        assert!(is_valid_archive_image_entry("pages/008.TIFF"));

        assert!(!is_valid_archive_image_entry("__MACOSX/001.jpg"));
        assert!(!is_valid_archive_image_entry("book/__MACOSX/._001.jpg"));
        assert!(!is_valid_archive_image_entry(".DS_Store"));
        assert!(!is_valid_archive_image_entry("pages/.hidden.png"));
        assert!(!is_valid_archive_image_entry("pages/"));
        assert!(!is_valid_archive_image_entry("readme.txt"));
        assert!(!is_valid_archive_image_entry("icon.ico"));
        assert!(!is_valid_archive_image_entry("nextgen.jxl"));
        assert!(!is_valid_archive_image_entry("vector.svg"));
    }
}
