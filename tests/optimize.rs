use std::{fs, io::Write, path::Path};

use assert_cmd::Command;
use flate2::{write::ZlibEncoder, Compression};
use jpeg_encoder::{ColorType, Encoder};
use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use pdq::{optimize, OptimizeOptions};
use predicates::prelude::*;
use tempfile::tempdir;

fn make_gradient_rgb(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 255) / w.max(1)) as u8;
            let g = ((y * 255) / h.max(1)) as u8;
            let b = (((x ^ y) * 7) & 0xff) as u8;
            out.extend_from_slice(&[r, g, b]);
        }
    }
    out
}

fn make_noisy_rgb(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    let mut seed: u32 = 0x1234_5678;
    for y in 0..h {
        for x in 0..w {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = (((x + y) & 0xff) as u8).wrapping_add((seed >> 24) as u8 & 0x1f);
            let g = (((x * 2 + y) & 0xff) as u8).wrapping_add((seed >> 16) as u8 & 0x1f);
            let b = (((y * 3) & 0xff) as u8).wrapping_add((seed >> 8) as u8 & 0x1f);
            out.extend_from_slice(&[r, g, b]);
        }
    }
    out
}

fn make_noisy_cmyk(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    let mut seed: u32 = 0x9e37_79b9;
    for y in 0..h {
        for x in 0..w {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let c = (((x * 3 + y) & 0xff) as u8).wrapping_add((seed >> 24) as u8 & 0x1f);
            let m = (((y * 3) & 0xff) as u8).wrapping_add((seed >> 16) as u8 & 0x1f);
            let yl = (((x ^ y) & 0xff) as u8).wrapping_add((seed >> 8) as u8 & 0x1f);
            let k = ((seed >> 20) as u8) & 0x3f;
            out.extend_from_slice(&[c, m, yl, k]);
        }
    }
    out
}

fn make_gray(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            out.push((((x + y) * 3) & 0xff) as u8);
        }
    }
    out
}

fn encode_jpeg(pixels: &[u8], w: u16, h: u16, color_type: ColorType, quality: u8) -> Vec<u8> {
    let mut buf = Vec::new();
    let encoder = Encoder::new(&mut buf, quality);
    encoder.encode(pixels, w, h, color_type).unwrap();
    buf
}

fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

/// Build a single-page PDF containing one or more XObjects and a custom content stream.
fn build_single_page_pdf(
    doc: &mut Document,
    xobjects: Vec<(&str, ObjectId)>,
    content_stream: &[u8],
    add_font: bool,
) {
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(dictionary! {}, content_stream.to_vec()));

    let mut xobj_dict = lopdf::Dictionary::new();
    for (name, id) in xobjects {
        xobj_dict.set(name, Object::Reference(id));
    }

    let mut resources = dictionary! {
        "XObject" => Object::Dictionary(xobj_dict),
    };
    if add_font {
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        resources.set("Font", dictionary! { "F1" => font_id });
    }

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => resources,
        "Contents" => content_id,
    });

    let pages = dictionary! {
        "Type" => "Pages",
        "Kids" => vec![page_id.into()],
        "Count" => 1,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages));

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
}

fn save_doc(doc: &mut Document, path: &Path) {
    doc.save(path).unwrap();
}

#[test]
fn jpeg_above_hysteresis_is_downscaled_and_shrunk() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("in.pdf");
    let output = temp.path().join("out.pdf");

    // 800x800 JPEG drawn at 144x144 pt (2x2 in) => 400 DPI > 200 * 1.25 (250 DPI)
    let pixels = make_noisy_rgb(800, 800);
    let jpeg = encode_jpeg(&pixels, 800, 800, ColorType::Rgb, 95);

    let mut doc = Document::with_version("1.7");
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 800,
            "Height" => 800,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
            "Length" => jpeg.len() as i64,
        },
        jpeg,
    ));
    build_single_page_pdf(
        &mut doc,
        vec![("Im0", img_id)],
        b"q 144 0 0 144 0 0 cm /Im0 Do Q",
        false,
    );
    save_doc(&mut doc, &input);

    let report = optimize(&input, &output, &OptimizeOptions::default()).unwrap();
    assert!(!report.kept_original);
    assert_eq!(report.images_total, 1);
    assert_eq!(report.images_optimized, 1);
    assert!(report.output_bytes < report.input_bytes);

    let out_doc = Document::load(&output).unwrap();
    let stream = out_doc.get_object(img_id).unwrap().as_stream().unwrap();
    assert_eq!(stream.dict.get(b"Width").unwrap().as_i64().unwrap(), 400);
    assert_eq!(stream.dict.get(b"Height").unwrap().as_i64().unwrap(), 400);
    assert_eq!(
        stream.dict.get(b"ColorSpace").unwrap().as_name().unwrap(),
        b"DeviceRGB"
    );
}

#[test]
fn jpeg_within_hysteresis_is_skipped_and_original_kept_intact() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("in.pdf");
    let output = temp.path().join("out.pdf");

    // 480x480 JPEG drawn at 144x144 pt (2x2 in) => 240 DPI <= 200 * 1.25 (250 DPI)
    let pixels = make_noisy_rgb(480, 480);
    let jpeg = encode_jpeg(&pixels, 480, 480, ColorType::Rgb, 95);

    let mut doc = Document::with_version("1.7");
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 480,
            "Height" => 480,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
            "Length" => jpeg.len() as i64,
        },
        jpeg,
    ));
    build_single_page_pdf(
        &mut doc,
        vec![("Im0", img_id)],
        b"q 144 0 0 144 0 0 cm /Im0 Do Q",
        false,
    );
    save_doc(&mut doc, &input);

    let report = optimize(&input, &output, &OptimizeOptions::default()).unwrap();
    assert!(report.kept_original);
    assert_eq!(report.images_optimized, 0);
    assert_eq!(report.images_skipped, 1);
    assert_eq!(report.input_bytes, report.output_bytes);
    assert_eq!(fs::read(&input).unwrap(), fs::read(&output).unwrap());
}

#[test]
fn heavy_flate_rgb_reencoded_to_jpeg_even_below_hysteresis() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("in.pdf");
    let output = temp.path().join("out.pdf");

    // 300x300 noisy RGB Flate (~150KB > 16KB) drawn at 144x144 pt => 150 DPI <= 200 DPI
    let raw = make_noisy_rgb(300, 300);
    let flate = zlib_compress(&raw);
    assert!(flate.len() > 16 * 1024);

    let mut doc = Document::with_version("1.7");
    let icc_id = doc.add_object(Stream::new(
        dictionary! { "N" => 3, "Length" => 4 },
        vec![0, 0, 0, 0],
    ));
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 300,
            "Height" => 300,
            "ColorSpace" => vec![Object::Name(b"ICCBased".to_vec()), Object::Reference(icc_id)],
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
            "DecodeParms" => dictionary! { "Predictor" => 1 },
            "Length" => flate.len() as i64,
        },
        flate,
    ));
    build_single_page_pdf(
        &mut doc,
        vec![("Im0", img_id)],
        b"q 144 0 0 144 0 0 cm /Im0 Do Q",
        false,
    );
    save_doc(&mut doc, &input);

    let report = optimize(&input, &output, &OptimizeOptions::default()).unwrap();
    assert!(!report.kept_original);
    assert_eq!(report.images_optimized, 1);
    assert!(report.output_bytes < report.input_bytes);

    let out_doc = Document::load(&output).unwrap();
    let stream = out_doc.get_object(img_id).unwrap().as_stream().unwrap();
    assert_eq!(
        stream.dict.get(b"Filter").unwrap().as_name().unwrap(),
        b"DCTDecode"
    );
    assert_eq!(stream.dict.get(b"Width").unwrap().as_i64().unwrap(), 300);
    assert_eq!(stream.dict.get(b"Height").unwrap().as_i64().unwrap(), 300);
    // /DecodeParms must be removed and /ColorSpace (/ICCBased) preserved!
    assert!(!stream.dict.has(b"DecodeParms"));
    let cs = stream.dict.get(b"ColorSpace").unwrap().as_array().unwrap();
    assert_eq!(cs[0].as_name().unwrap(), b"ICCBased");
    assert_eq!(cs[1].as_reference().unwrap(), icc_id);
}

#[test]
fn skips_all_forbidden_image_types_and_keeps_original() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("in.pdf");
    let output = temp.path().join("out.pdf");

    let mut doc = Document::with_version("1.7");

    // 1. 1-bit CCITT
    let ccitt_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 1,
            "Filter" => "CCITTFaxDecode",
        },
        vec![0u8; 64],
    ));
    // 2. ImageMask = true
    let mask_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ImageMask" => true, "BitsPerComponent" => 1,
            "Filter" => "FlateDecode",
        },
        zlib_compress(&[0u8; 100]),
    ));
    // 3. JBIG2
    let jbig2_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            "Filter" => "JBIG2Decode",
        },
        vec![0u8; 64],
    ));
    // 4. JPX (JPEG2000)
    let jpx_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
            "Filter" => "JPXDecode",
        },
        vec![0u8; 64],
    ));
    // 5. Indexed
    let indexed_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => vec![Object::Name(b"Indexed".to_vec()), Object::Name(b"DeviceRGB".to_vec()), 1.into(), Object::string_literal(b"\x00\x00\x00\xff\xff\xff".as_slice())],
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        },
        zlib_compress(&vec![0u8; 800 * 800]),
    ));
    // 6. DeviceN
    let devn_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => vec![Object::Name(b"DeviceN".to_vec())],
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        },
        vec![0u8; 64],
    ));
    // 7. Separation
    let sep_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => vec![Object::Name(b"Separation".to_vec()), Object::Name(b"Black".to_vec())],
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        },
        vec![0u8; 64],
    ));
    // 8. Explicit /Mask with resize
    let jpeg = encode_jpeg(&make_noisy_rgb(800, 800), 800, 800, ColorType::Rgb, 95);
    let explicit_mask_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
            "Mask" => vec![0.into(), 0.into(), 0.into(), 0.into(), 0.into(), 0.into()],
        },
        jpeg,
    ));

    build_single_page_pdf(
        &mut doc,
        vec![
            ("I1", ccitt_id),
            ("I2", mask_id),
            ("I3", jbig2_id),
            ("I4", jpx_id),
            ("I5", indexed_id),
            ("I6", devn_id),
            ("I7", sep_id),
            ("I8", explicit_mask_id),
        ],
        b"q 144 0 0 144 0 0 cm /I1 Do /I2 Do /I3 Do /I4 Do /I5 Do /I6 Do /I7 Do /I8 Do Q",
        false,
    );
    save_doc(&mut doc, &input);

    let report = optimize(&input, &output, &OptimizeOptions::default()).unwrap();
    assert!(report.kept_original);
    assert_eq!(report.images_total, 8);
    assert_eq!(report.images_optimized, 0);
    assert_eq!(report.images_skipped, 8);
    assert_eq!(fs::read(&input).unwrap(), fs::read(&output).unwrap());
}

#[test]
fn preserves_cmyk_decode_array_and_handles_chained_flate_dct_filter() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("in.pdf");
    let output = temp.path().join("out.pdf");

    // 800x800 CMYK JPEG wrapped in [/FlateDecode, /DCTDecode] with Adobe inverted /Decode
    let cmyk_pixels = make_noisy_cmyk(800, 800);
    let jpeg = encode_jpeg(&cmyk_pixels, 800, 800, ColorType::Cmyk, 95);
    let flate_wrapped_jpeg = zlib_compress(&jpeg);

    let mut doc = Document::with_version("1.7");
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 800,
            "Height" => 800,
            "ColorSpace" => "DeviceCMYK",
            "BitsPerComponent" => 8,
            "Decode" => vec![1.into(), 0.into(), 1.into(), 0.into(), 1.into(), 0.into(), 1.into(), 0.into()],
            "Filter" => vec![Object::Name(b"FlateDecode".to_vec()), Object::Name(b"DCTDecode".to_vec())],
            "DecodeParms" => vec![Object::Null, Object::Null],
            "Length" => flate_wrapped_jpeg.len() as i64,
        },
        flate_wrapped_jpeg,
    ));
    build_single_page_pdf(
        &mut doc,
        vec![("Im0", img_id)],
        b"q 144 0 0 144 0 0 cm /Im0 Do Q",
        false,
    );
    save_doc(&mut doc, &input);

    let report = optimize(&input, &output, &OptimizeOptions::default()).unwrap();
    assert!(!report.kept_original);
    assert_eq!(report.images_optimized, 1);

    let out_doc = Document::load(&output).unwrap();
    let stream = out_doc.get_object(img_id).unwrap().as_stream().unwrap();
    assert_eq!(
        stream.dict.get(b"Filter").unwrap().as_name().unwrap(),
        b"DCTDecode"
    );
    assert!(!stream.dict.has(b"DecodeParms"));
    assert_eq!(
        stream.dict.get(b"ColorSpace").unwrap().as_name().unwrap(),
        b"DeviceCMYK"
    );
    let decode: Vec<i64> = stream
        .dict
        .get(b"Decode")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o.as_i64().unwrap())
        .collect();
    assert_eq!(decode, vec![1, 0, 1, 0, 1, 0, 1, 0]);
}

#[test]
fn resizes_smask_alongside_parent_as_flate_gray_and_skips_on_broken_smask() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("in.pdf");
    let output = temp.path().join("out.pdf");

    let jpeg1 = encode_jpeg(&make_noisy_rgb(800, 800), 800, 800, ColorType::Rgb, 95);
    let smask_raw = make_gray(800, 800);
    let smask_flate = zlib_compress(&smask_raw);

    let jpeg2 = encode_jpeg(&make_noisy_rgb(800, 800), 800, 800, ColorType::Rgb, 95);

    let mut doc = Document::with_version("1.7");
    let good_smask_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
            "Length" => smask_flate.len() as i64,
        },
        smask_flate,
    ));
    let good_img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
            "SMask" => good_smask_id,
            "Length" => jpeg1.len() as i64,
        },
        jpeg1,
    ));

    // Broken SMask (truncated data) -> parent image must be skipped safely!
    let bad_smask_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        },
        zlib_compress(&[0u8; 10]),
    ));
    let bad_img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
            "SMask" => bad_smask_id,
            "Length" => jpeg2.len() as i64,
        },
        jpeg2,
    ));

    build_single_page_pdf(
        &mut doc,
        vec![("Good", good_img_id), ("Bad", bad_img_id)],
        b"q 144 0 0 144 0 0 cm /Good Do /Bad Do Q",
        false,
    );
    save_doc(&mut doc, &input);

    let report = optimize(&input, &output, &OptimizeOptions::default()).unwrap();
    assert!(!report.kept_original);
    assert_eq!(report.images_total, 2);
    assert_eq!(report.images_optimized, 1);
    assert_eq!(report.images_skipped, 1);
    assert_eq!(report.smasks_resized, 1);

    let out_doc = Document::load(&output).unwrap();
    let smask = out_doc
        .get_object(good_smask_id)
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(smask.dict.get(b"Width").unwrap().as_i64().unwrap(), 400);
    assert_eq!(smask.dict.get(b"Height").unwrap().as_i64().unwrap(), 400);
    assert_eq!(
        smask.dict.get(b"Filter").unwrap().as_name().unwrap(),
        b"FlateDecode"
    );

    // Bad parent must remain untouched at 800x800
    let bad = out_doc.get_object(bad_img_id).unwrap().as_stream().unwrap();
    assert_eq!(bad.dict.get(b"Width").unwrap().as_i64().unwrap(), 800);
}

#[test]
fn form_xobject_ctm_and_shared_image_uses_max_effective_dpi() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("in.pdf");
    let output = temp.path().join("out.pdf");

    // Shared 800x800 JPEG:
    // - Drawn directly on page at 576x576 pt (8x8 in) => 100 DPI (would be skipped!)
    // - Drawn inside Form XObject with /Matrix [0.5 0 0 0.5 0 0] and inner cm [288 0 0 288 0 0]
    //   => effective drawn size 144x144 pt (2x2 in) => 400 DPI!
    // Max DPI across occurrences = 400 DPI => MUST downscale to 400x400!
    let jpeg = encode_jpeg(&make_noisy_rgb(800, 800), 800, 800, ColorType::Rgb, 95);

    let mut doc = Document::with_version("1.7");
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
            "Length" => jpeg.len() as i64,
        },
        jpeg,
    ));

    let form_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 288.into(), 288.into()],
            "Matrix" => vec![0.5_f32.into(), 0.into(), 0.into(), 0.5_f32.into(), 0.into(), 0.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Im0" => img_id },
            },
        },
        b"q 288 0 0 288 0 0 cm /Im0 Do Q".to_vec(),
    ));

    build_single_page_pdf(
        &mut doc,
        vec![("Im0", img_id), ("Fm0", form_id)],
        b"q 576 0 0 576 0 0 cm /Im0 Do Q q 1 0 0 1 0 0 cm /Fm0 Do Q",
        false,
    );
    save_doc(&mut doc, &input);

    let report = optimize(&input, &output, &OptimizeOptions::default()).unwrap();
    assert!(!report.kept_original);
    assert_eq!(report.images_total, 1);
    assert_eq!(report.images_optimized, 1);

    let out_doc = Document::load(&output).unwrap();
    let stream = out_doc.get_object(img_id).unwrap().as_stream().unwrap();
    assert_eq!(stream.dict.get(b"Width").unwrap().as_i64().unwrap(), 400);
    assert_eq!(stream.dict.get(b"Height").unwrap().as_i64().unwrap(), 400);
}

#[test]
fn per_image_size_guard_rejects_bloated_reencode() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("in.pdf");
    let output = temp.path().join("out.pdf");

    // A very heavily compressed (quality=5) 800x800 gradient JPEG at 400 DPI:
    // re-encoding at quality=98 will be LARGER than the original, so the
    // per-image size guard must reject it and keep the original intact.
    let pixels = make_gradient_rgb(800, 800);
    let tiny_jpeg = encode_jpeg(&pixels, 800, 800, ColorType::Rgb, 5);

    let mut doc = Document::with_version("1.7");
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
            "Length" => tiny_jpeg.len() as i64,
        },
        tiny_jpeg,
    ));
    build_single_page_pdf(
        &mut doc,
        vec![("Im0", img_id)],
        b"q 144 0 0 144 0 0 cm /Im0 Do Q",
        false,
    );
    save_doc(&mut doc, &input);

    let opts = OptimizeOptions {
        dpi: 200,
        quality: 98,
        password: None,
    };
    let report = optimize(&input, &output, &opts).unwrap();
    assert!(report.kept_original);
    assert_eq!(report.images_optimized, 0);
    assert_eq!(report.skipped_reasons.get("size_guard"), Some(&1));
    assert_eq!(fs::read(&input).unwrap(), fs::read(&output).unwrap());
}

#[cfg(feature = "text")]
#[test]
fn digital_text_layer_is_preserved_after_optimization() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("in.pdf");
    let output = temp.path().join("out.pdf");

    let jpeg = encode_jpeg(&make_noisy_rgb(800, 800), 800, 800, ColorType::Rgb, 95);
    let mut doc = Document::with_version("1.7");
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
            "Length" => jpeg.len() as i64,
        },
        jpeg,
    ));
    build_single_page_pdf(
        &mut doc,
        vec![("Im0", img_id)],
        b"q 144 0 0 144 0 0 cm /Im0 Do Q BT /F1 12 Tf 72 700 Td (Contrato 2026) Tj ET",
        true,
    );
    save_doc(&mut doc, &input);

    let report = optimize(&input, &output, &OptimizeOptions::default()).unwrap();
    assert!(!report.kept_original);

    let orig_text = pdq::extract_text(&input, &pdq::ExtractTextOptions::default()).unwrap();
    let opt_text = pdq::extract_text(&output, &pdq::ExtractTextOptions::default()).unwrap();
    assert_eq!(orig_text, opt_text);
    assert!(opt_text[0]
        .runs
        .iter()
        .any(|r| r.text.contains("Contrato 2026")));
}

#[test]
fn cli_optimize_outputs_summary_and_json_and_validates_flags() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("in.pdf");
    let output = temp.path().join("out.pdf");
    let output_json = temp.path().join("out-json.pdf");

    let jpeg = encode_jpeg(&make_noisy_rgb(800, 800), 800, 800, ColorType::Rgb, 95);
    let mut doc = Document::with_version("1.7");
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 800, "Height" => 800,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
            "Length" => jpeg.len() as i64,
        },
        jpeg,
    ));
    build_single_page_pdf(
        &mut doc,
        vec![("Im0", img_id)],
        b"q 144 0 0 144 0 0 cm /Im0 Do Q",
        false,
    );
    save_doc(&mut doc, &input);

    Command::cargo_bin("pdq")
        .unwrap()
        .args([
            "optimize",
            input.to_str().unwrap(),
            "-o",
            output.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("optimized:"))
        .stdout(predicate::str::contains("1 optimized"));

    let assert = Command::cargo_bin("pdq")
        .unwrap()
        .args([
            "optimize",
            input.to_str().unwrap(),
            "-o",
            output_json.to_str().unwrap(),
            "--json",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(parsed["images_optimized"], 1);
    assert_eq!(parsed["kept_original"], false);

    // Invalid DPI must fail without writing output
    let bad_out = temp.path().join("bad.pdf");
    Command::cargo_bin("pdq")
        .unwrap()
        .args([
            "optimize",
            input.to_str().unwrap(),
            "-o",
            bad_out.to_str().unwrap(),
            "--dpi",
            "5",
        ])
        .assert()
        .failure();
    assert!(!bad_out.exists());

    // Invalid quality must fail without writing output
    Command::cargo_bin("pdq")
        .unwrap()
        .args([
            "optimize",
            input.to_str().unwrap(),
            "-o",
            bad_out.to_str().unwrap(),
            "--quality",
            "0",
        ])
        .assert()
        .failure();
    assert!(!bad_out.exists());
}
