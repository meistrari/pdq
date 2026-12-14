use std::{fs, path::PathBuf};

#[cfg(feature = "text")]
use pdq::{extract_text, extract_text_from_bytes, ExtractTextOptions};
use pdq::{
    fingerprint_pages, fingerprint_pages_from_bytes, merge_from_bytes,
    merge_from_bytes_with_options, page_count, page_count_fast, page_count_fast_from_bytes,
    page_count_fast_from_bytes_with_password, page_count_from_bytes,
    page_count_from_bytes_with_password, page_dimensions, page_dimensions_from_bytes,
    page_dimensions_from_bytes_with_password, read_outline, read_outline_from_bytes,
    read_outline_from_bytes_with_password, split_from_bytes, split_from_bytes_with_password,
    split_pages_from_bytes, FingerprintOptions, MergeBytesInput, MergeBytesOptions, PageRangeGroup,
    SplitBytesOutput, SplitPagesOptions,
};
#[cfg(feature = "render")]
use pdq::{render_pages_from_bytes, RenderOptions};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[test]
fn byte_page_count_matches_path_api_and_handles_encryption() {
    let path = fixture("11-pages.pdf");
    let bytes = fs::read(&path).unwrap();

    assert_eq!(
        page_count_from_bytes(&bytes).unwrap(),
        page_count(&path).unwrap()
    );
    assert_eq!(
        page_count_fast_from_bytes(&bytes).unwrap(),
        page_count_fast(&path).unwrap()
    );

    let encrypted = fs::read(fixture("user-password.pdf")).unwrap();
    assert!(page_count_from_bytes(&encrypted).is_err());
    assert!(page_count_fast_from_bytes(&encrypted).is_err());
    assert!(page_count_from_bytes_with_password(&encrypted, Some("user")).unwrap() > 0);
    assert!(page_count_fast_from_bytes_with_password(&encrypted, Some("user")).unwrap() > 0);
}

#[test]
fn byte_dimensions_match_path_api() {
    let path = fixture("11-pages.pdf");
    let bytes = fs::read(&path).unwrap();
    assert_eq!(
        page_dimensions_from_bytes(&bytes).unwrap(),
        page_dimensions(&path).unwrap()
    );

    let encrypted = fs::read(fixture("user-password.pdf")).unwrap();
    assert!(page_dimensions_from_bytes(&encrypted).is_err());
    assert!(
        !page_dimensions_from_bytes_with_password(&encrypted, Some("user"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn byte_outline_matches_path_api() {
    let path = fixture("11-pages.pdf");
    let bytes = fs::read(&path).unwrap();
    assert_eq!(
        read_outline_from_bytes(&bytes).unwrap(),
        read_outline(&path).unwrap()
    );

    let encrypted = fs::read(fixture("user-password.pdf")).unwrap();
    assert!(read_outline_from_bytes(&encrypted).is_err());
    assert!(
        read_outline_from_bytes_with_password(&encrypted, Some("user"))
            .unwrap()
            .pages
            > 0
    );
}

#[test]
fn byte_fingerprint_matches_path_api() {
    let path = fixture("11-pages.pdf");
    let bytes = fs::read(&path).unwrap();
    let options = FingerprintOptions {
        pages: Some(PageRangeGroup::parse("1-3").unwrap()),
        password: None,
    };
    assert_eq!(
        fingerprint_pages_from_bytes(&bytes, &options).unwrap(),
        fingerprint_pages(&path, &options).unwrap()
    );
}

#[cfg(feature = "text")]
#[test]
fn byte_text_extraction_matches_path_api() {
    let path = fixture("text-simple.pdf");
    let bytes = fs::read(&path).unwrap();
    let options = ExtractTextOptions::default();
    assert_eq!(
        extract_text_from_bytes(&bytes, &options).unwrap(),
        extract_text(&path, &options).unwrap()
    );

    let annot_bytes = fs::read(fixture("text-annotations.pdf")).unwrap();
    let with_annots =
        extract_text_from_bytes(&annot_bytes, &ExtractTextOptions::default()).unwrap();
    let without_annots = extract_text_from_bytes(
        &annot_bytes,
        &ExtractTextOptions {
            annotations: false,
            ..ExtractTextOptions::default()
        },
    )
    .unwrap();
    assert!(with_annots[0].runs.len() > without_annots[0].runs.len());
}

#[cfg(feature = "render")]
#[test]
fn byte_render_produces_valid_pngs() {
    let bytes = fs::read(fixture("text-simple.pdf")).unwrap();
    let rendered = render_pages_from_bytes(
        &bytes,
        &RenderOptions {
            dpi: 72.0,
            pages: Some(PageRangeGroup::parse("1").unwrap()),
        },
    )
    .unwrap();
    assert_eq!(rendered.len(), 1);
    assert_eq!(rendered[0].page, 1);
    assert!(rendered[0].width > 0);
    assert!(rendered[0].height > 0);
    assert!(rendered[0].png.starts_with(b"\x89PNG\r\n\x1a\n"));
}

#[test]
fn byte_split_split_pages_and_merge_round_trip() {
    let bytes = fs::read(fixture("11-pages.pdf")).unwrap();

    let outputs = split_from_bytes(
        &bytes,
        &[
            SplitBytesOutput {
                range: PageRangeGroup::parse("1-3").unwrap(),
            },
            SplitBytesOutput {
                range: PageRangeGroup::parse("10-11").unwrap(),
            },
        ],
    )
    .unwrap();
    assert_eq!(outputs.len(), 2);
    assert_eq!(page_count_from_bytes(&outputs[0].pdf).unwrap(), 3);
    assert_eq!(page_count_from_bytes(&outputs[1].pdf).unwrap(), 2);

    let full = split_from_bytes(
        &bytes,
        &[SplitBytesOutput {
            range: PageRangeGroup::parse("1-z").unwrap(),
        }],
    )
    .unwrap();
    assert_eq!(page_count_from_bytes(&full[0].pdf).unwrap(), 11);

    let chunks = split_pages_from_bytes(
        &bytes,
        &SplitPagesOptions {
            pages_per_file: 4,
            password: None,
        },
    )
    .unwrap();
    assert_eq!(chunks.len(), 3);
    assert_eq!(page_count_from_bytes(&chunks[0].pdf).unwrap(), 4);
    assert_eq!(page_count_from_bytes(&chunks[1].pdf).unwrap(), 4);
    assert_eq!(page_count_from_bytes(&chunks[2].pdf).unwrap(), 3);

    let single_pages = split_pages_from_bytes(
        &bytes,
        &SplitPagesOptions {
            pages_per_file: 1,
            password: None,
        },
    )
    .unwrap();
    assert_eq!(single_pages.len(), 11);
    assert_eq!(page_count_from_bytes(&single_pages[0].pdf).unwrap(), 1);

    let merged_whole = merge_from_bytes(&[
        MergeBytesInput::all(outputs[0].pdf.clone()),
        MergeBytesInput::all(outputs[1].pdf.clone()),
    ])
    .unwrap();
    assert_eq!(page_count_from_bytes(&merged_whole).unwrap(), 5);

    let merged_ranged = merge_from_bytes(&[
        MergeBytesInput {
            bytes: outputs[0].pdf.clone(),
            ranges: vec![PageRangeGroup::parse("1,3").unwrap()],
        },
        MergeBytesInput {
            bytes: outputs[1].pdf.clone(),
            ranges: vec![PageRangeGroup::parse("2").unwrap()],
        },
    ])
    .unwrap();
    assert_eq!(page_count_from_bytes(&merged_ranged).unwrap(), 3);
}

#[test]
fn byte_split_and_merge_handle_encrypted_pdfs() {
    let encrypted = fs::read(fixture("user-password.pdf")).unwrap();
    let expected_pages = page_count_from_bytes_with_password(&encrypted, Some("user")).unwrap();

    let split_out = split_from_bytes_with_password(
        &encrypted,
        &[SplitBytesOutput {
            range: PageRangeGroup::parse("1").unwrap(),
        }],
        Some("user"),
    )
    .unwrap();
    assert_eq!(page_count_from_bytes(&split_out[0].pdf).unwrap(), 1);

    let merged = merge_from_bytes_with_options(
        &[MergeBytesInput::all(encrypted)],
        MergeBytesOptions {
            password: Some("user".to_string()),
        },
    )
    .unwrap();
    assert_eq!(page_count_from_bytes(&merged).unwrap(), expected_pages);
}
