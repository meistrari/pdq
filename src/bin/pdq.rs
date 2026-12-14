use std::{path::PathBuf, process::ExitCode};

use clap::{Args, Parser, Subcommand};
use pdq::{
    merge_with_options, optimize, optimize_report_to_json, page_count_fast_with_password,
    page_count_with_password, page_dimensions_with_password, split_pages_with_options,
    split_with_password, MergeInput, MergeOptions, OptimizeOptions, PageRangeGroup, SplitOutput,
    SplitPagesOptions, DEFAULT_DPI, DEFAULT_QUALITY, MAX_DPI, MIN_DPI,
};

#[derive(Debug, Parser)]
#[command(name = "pdq")]
#[command(about = "Rust-native PDF split and merge MVP")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    Split(SplitArgs),
    SplitPages(SplitPagesArgs),
    Merge(MergeArgs),
    /// Print the number of pages (trusts the root /Count like qpdf; --strict walks the page tree)
    PageCount(PageCountArgs),
    /// Print each page's size in PDF points and rotation as JSON, without rendering
    Dimensions(DimensionsArgs),
    /// Print the outline (bookmarks) as JSON: each entry's title, nesting depth and 1-based page
    Outline(OutlineArgs),
    /// Print a content fingerprint per page as JSON (equal only for pages that draw the same)
    Fingerprint(FingerprintArgs),
    /// Reduce PDF size by downscaling oversized images and re-encoding heavy lossless images
    Optimize(OptimizeArgs),
    #[cfg(feature = "render")]
    Render(RenderArgs),
    /// Extract positioned text runs as JSON (points at 72 dpi, top-left origin)
    #[cfg(feature = "text")]
    Text(TextArgs),
}

#[derive(Debug, Args)]
struct SplitArgs {
    input: PathBuf,

    #[arg(long = "out", required = true, value_names = ["RANGE", "PATH"], num_args = 2)]
    outputs: Vec<String>,

    /// Password for encrypted inputs; outputs are always written decrypted
    #[arg(long, value_name = "PASSWORD")]
    password: Option<String>,
}

#[derive(Debug, Args)]
struct MergeArgs {
    #[arg(short, long)]
    output: PathBuf,

    #[arg(required = true)]
    inputs: Vec<PathBuf>,

    /// Password for encrypted inputs; outputs are always written decrypted
    #[arg(long, value_name = "PASSWORD")]
    password: Option<String>,
}

#[derive(Debug, Args)]
struct SplitPagesArgs {
    input: PathBuf,

    #[arg(short, long, value_name = "PATTERN")]
    output: String,

    /// Maximum number of pages per output file (%d becomes the chunk index)
    #[arg(
        long,
        value_name = "N",
        default_value_t = 1,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pages_per_file: u64,

    /// Password for encrypted inputs; outputs are always written decrypted
    #[arg(long, value_name = "PASSWORD")]
    password: Option<String>,
}

#[derive(Debug, Args)]
struct PageCountArgs {
    input: PathBuf,

    /// Validate the count by walking every page-tree node instead of trusting
    /// the root /Count (slower, but immune to lying metadata; a missing or
    /// implausible /Count already falls back to this walk automatically)
    #[arg(long)]
    strict: bool,

    /// Password for encrypted inputs
    #[arg(long, value_name = "PASSWORD")]
    password: Option<String>,
}

#[derive(Debug, Args)]
struct DimensionsArgs {
    input: PathBuf,

    /// Password for encrypted inputs
    #[arg(long, value_name = "PASSWORD")]
    password: Option<String>,
}

#[derive(Debug, Args)]
struct OutlineArgs {
    input: PathBuf,

    /// Password for encrypted inputs
    #[arg(long, value_name = "PASSWORD")]
    password: Option<String>,
}

#[derive(Debug, Args)]
struct FingerprintArgs {
    input: PathBuf,

    /// Page ranges to fingerprint (same syntax as render); all pages when omitted
    #[arg(long, value_name = "RANGES")]
    pages: Option<String>,

    /// Password for encrypted inputs
    #[arg(long, value_name = "PASSWORD")]
    password: Option<String>,
}

#[derive(Debug, Args)]
struct OptimizeArgs {
    input: PathBuf,

    #[arg(short, long)]
    output: PathBuf,

    /// Target effective resolution in DPI for raster images
    #[arg(
        long,
        default_value_t = DEFAULT_DPI,
        value_parser = clap::value_parser!(u32).range(MIN_DPI as i64..=MAX_DPI as i64)
    )]
    dpi: u32,

    /// JPEG quality (1-100)
    #[arg(
        long,
        default_value_t = DEFAULT_QUALITY,
        value_parser = clap::value_parser!(u8).range(1..=100)
    )]
    quality: u8,

    /// Password for encrypted inputs
    #[arg(long, value_name = "PASSWORD")]
    password: Option<String>,

    /// Print optimization summary as JSON
    #[arg(long)]
    json: bool,
}

#[cfg(feature = "render")]
#[derive(Debug, Args)]
struct RenderArgs {
    input: PathBuf,

    #[arg(short, long, value_name = "PATTERN")]
    output: String,

    #[arg(long, default_value_t = 150.0)]
    dpi: f32,

    #[arg(long, value_name = "RANGES")]
    pages: Option<String>,
}

#[cfg(feature = "text")]
#[derive(Debug, Args)]
struct TextArgs {
    input: PathBuf,

    /// Page ranges to extract (same syntax as render); all pages when omitted
    #[arg(long, value_name = "RANGES")]
    pages: Option<String>,

    /// Password for encrypted inputs
    #[arg(long, value_name = "PASSWORD")]
    password: Option<String>,

    /// Skip annotation and form-field appearance streams (page content only)
    #[arg(long)]
    no_annotations: bool,
}

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

fn main() -> ExitCode {
    #[cfg(feature = "dhat-heap")]
    let _profiler = dhat::Profiler::new_heap();
    if let Err(err) = run() {
        eprintln!("error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    match Cli::parse().command {
        Command::Split(args) => {
            let outputs = parse_split_outputs(args.outputs)?;
            split_with_password(&args.input, &outputs, args.password.as_deref())?;
        }
        Command::SplitPages(args) => {
            split_pages_with_options(
                &args.input,
                &args.output,
                &SplitPagesOptions {
                    pages_per_file: args.pages_per_file as usize,
                    password: args.password,
                },
            )?;
        }
        Command::Merge(args) => {
            let inputs = parse_merge_inputs(args.inputs);
            merge_with_options(
                &inputs,
                &args.output,
                MergeOptions {
                    preserve_whole_single_input: true,
                    password: args.password,
                },
            )?;
        }
        Command::PageCount(args) => {
            let count = if args.strict {
                page_count_with_password(&args.input, args.password.as_deref())?
            } else {
                page_count_fast_with_password(&args.input, args.password.as_deref())?
            };
            println!("{count}");
        }
        Command::Dimensions(args) => {
            let pages = page_dimensions_with_password(&args.input, args.password.as_deref())?;
            println!("{}", dimensions_json(&pages));
        }
        Command::Outline(args) => {
            let outline = pdq::read_outline_with_password(&args.input, args.password.as_deref())?;
            println!("{}", pdq::outline_to_json(&outline));
        }
        Command::Fingerprint(args) => {
            let options = pdq::FingerprintOptions {
                pages: args.pages.map(PageRangeGroup::parse).transpose()?,
                password: args.password,
            };
            let pages = pdq::fingerprint_pages(&args.input, &options)?;
            println!("{}", pdq::fingerprints_to_json(&pages));
        }
        Command::Optimize(args) => {
            let options = OptimizeOptions {
                dpi: args.dpi,
                quality: args.quality,
                password: args.password,
            };
            let report = optimize(&args.input, &args.output, &options)?;
            if args.json {
                println!("{}", optimize_report_to_json(&report));
            } else if report.kept_original {
                println!(
                    "unchanged: {} bytes (0.0%), kept original | images: 0 optimized, {} skipped ({} total)",
                    report.input_bytes, report.images_skipped, report.images_total
                );
            } else {
                println!(
                    "optimized: {} -> {} bytes (-{:.1}%) | images: {} optimized, {} skipped ({} total)",
                    report.input_bytes,
                    report.output_bytes,
                    report.saved_percent(),
                    report.images_optimized,
                    report.images_skipped,
                    report.images_total
                );
            }
        }
        #[cfg(feature = "render")]
        Command::Render(args) => {
            let options = pdq::RenderOptions {
                dpi: args.dpi,
                pages: args.pages.map(PageRangeGroup::parse).transpose()?,
            };
            pdq::render_pages(&args.input, &args.output, &options)?;
        }
        #[cfg(feature = "text")]
        Command::Text(args) => {
            let options = pdq::ExtractTextOptions {
                pages: args.pages.map(PageRangeGroup::parse).transpose()?,
                password: args.password,
                annotations: !args.no_annotations,
            };
            let pages = pdq::extract_text(&args.input, &options)?;
            println!("{}", pdq::text::pages_to_json(&pages));
        }
    }
    Ok(())
}

fn parse_split_outputs(
    values: Vec<String>,
) -> Result<Vec<SplitOutput>, Box<dyn std::error::Error>> {
    let mut outputs = Vec::new();
    let (pairs, _) = values.as_chunks::<2>();
    for [range, path] in pairs {
        outputs.push(SplitOutput {
            range: PageRangeGroup::parse(range.clone())?,
            path: PathBuf::from(path),
        });
    }
    Ok(outputs)
}

fn parse_merge_inputs(paths: Vec<PathBuf>) -> Vec<MergeInput> {
    paths.into_iter().map(MergeInput::all).collect()
}

fn dimensions_json(pages: &[pdq::PageDimensions]) -> String {
    use std::fmt::Write;

    let mut json = format!("{{\"pages\":{},\"page_sizes\":[", pages.len());
    for (index, page) in pages.iter().enumerate() {
        if index > 0 {
            json.push(',');
        }
        write!(
            json,
            "{{\"width\":{},\"height\":{},\"rotation\":{}}}",
            page.width, page.height, page.rotation
        )
        .expect("writing to a String cannot fail");
    }
    json.push_str("]}");
    json
}
