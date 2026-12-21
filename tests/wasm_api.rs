use std::{fs, path::PathBuf};

#[cfg(feature = "text")]
use pdq::{extract_text, extract_text_from_bytes, ExtractTextOptions};
use pdq::{
    fingerprint_pages, fingerprint_pages_from_bytes, merge_from_bytes,
    merge_from_bytes_with_options, optimize, optimize_from_bytes, page_count, page_count_fast,
    page_count_fast_from_bytes, page_count_fast_from_bytes_with_password, page_count_from_bytes,
    page_count_from_bytes_with_password, page_dimensions, page_dimensions_from_bytes,
    page_dimensions_from_bytes_with_password, read_outline, read_outline_from_bytes,
    read_outline_from_bytes_with_password, split_from_bytes, split_from_bytes_with_password,
    split_pages_from_bytes, FingerprintOptions, MergeBytesInput, MergeBytesOptions,
    OptimizeOptions, PageRangeGroup, SplitBytesOutput, SplitPagesOptions,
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
    assert_eq!([outputs[0].index, outputs[1].index], [0, 1]);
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

fn build_oversized_image_pdf_bytes() -> Vec<u8> {
    use lopdf::{dictionary, Document, Object, Stream};

    let width: u32 = 400;
    let height: u32 = 300;
    let mut pixels = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let r = ((x * 255) / width) as u8;
            let g = ((y * 255) / height) as u8;
            let b = (((x ^ y) * 7) & 0xff) as u8;
            pixels.extend_from_slice(&[r, g, b]);
        }
    }

    let mut doc = Document::with_version("1.5");
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(width),
            "Height" => i64::from(height),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        pixels,
    ));

    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"q 72 0 0 54 36 700 cm /Im0 Do Q".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! {
            "XObject" => dictionary! {
                "Im0" => Object::Reference(img_id),
            },
        },
        "Contents" => content_id,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

#[test]
fn byte_optimize_matches_path_api_and_guards_noop_and_options() {
    let input_bytes = build_oversized_image_pdf_bytes();
    let options = OptimizeOptions {
        dpi: 150,
        quality: 80,
        password: None,
    };

    let mem_out = optimize_from_bytes(&input_bytes, &options).unwrap();
    assert!(!mem_out.report.kept_original);
    assert_eq!(mem_out.report.images_total, 1);
    assert_eq!(mem_out.report.images_optimized, 1);
    assert_eq!(mem_out.report.images_skipped, 0);
    assert!(mem_out.pdf.len() < input_bytes.len());
    assert_eq!(mem_out.report.output_bytes, mem_out.pdf.len() as u64);
    assert_eq!(page_count_from_bytes(&mem_out.pdf).unwrap(), 1);

    let dir = tempfile::tempdir().unwrap();
    let in_path = dir.path().join("in.pdf");
    let out_path = dir.path().join("out.pdf");
    fs::write(&in_path, &input_bytes).unwrap();
    let file_report = optimize(&in_path, &out_path, &options).unwrap();
    assert_eq!(mem_out.report, file_report);
    assert_eq!(mem_out.pdf, fs::read(&out_path).unwrap());

    // No-op guard on image-free PDF keeps original bytes intact.
    let no_image_pdf = fs::read(fixture("11-pages.pdf")).unwrap();
    let noop = optimize_from_bytes(&no_image_pdf, &OptimizeOptions::default()).unwrap();
    assert!(noop.report.kept_original);
    assert_eq!(noop.pdf, no_image_pdf);

    // Invalid options are rejected.
    assert!(optimize_from_bytes(
        &no_image_pdf,
        &OptimizeOptions {
            dpi: 10,
            ..OptimizeOptions::default()
        },
    )
    .is_err());
    assert!(optimize_from_bytes(
        &no_image_pdf,
        &OptimizeOptions {
            quality: 0,
            ..OptimizeOptions::default()
        },
    )
    .is_err());
}
