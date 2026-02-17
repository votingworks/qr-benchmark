use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Instant;

use clap::Parser;
use image::{DynamicImage, EncodableLayout, GenericImageView, GrayImage};
use rayon::prelude::*;
use serde::Serialize;
use zbar_rust::{ZBarImageScanner, ZBarSymbolType};
use zedbar::{config, DecoderConfig, Image, Scanner, SymbolType};

#[derive(Parser)]
#[command(about = "Benchmark QR code readers on ballot images")]
struct Args {
    /// Directory containing ballot PNG images (searched recursively)
    image_dir: PathBuf,

    /// Limit the number of images to process
    #[arg(long)]
    limit: Option<usize>,

    /// Output JSON results to this file
    #[arg(long, default_value = "rust_results.json")]
    output: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
struct ReaderResult {
    reader: String,
    success: bool,
    data_hex: Option<String>,
    time_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
struct ImageResult {
    path: String,
    width: u32,
    height: u32,
    readers: Vec<ReaderResult>,
}

#[derive(Debug, Clone, Serialize)]
struct BenchmarkResults {
    total_images: usize,
    results: Vec<ImageResult>,
}

fn get_crop_areas(img: &GrayImage) -> Vec<GrayImage> {
    let (width, height) = img.dimensions();
    let crop_size = width / 4;

    let bottom_left = DynamicImage::from(
        img.view(0, height - crop_size, crop_size, crop_size)
            .to_image(),
    )
    .into_luma8();

    let top_right = DynamicImage::from(
        img.view(width - crop_size, 0, crop_size, crop_size)
            .to_image(),
    )
    .into_luma8();

    vec![bottom_left, top_right]
}

fn detect_rqrr(crops: &[GrayImage]) -> (bool, Option<Vec<u8>>, f64) {
    let start = Instant::now();
    let mut result = None;
    for crop in crops {
        let mut prepared = rqrr::PreparedImage::prepare(crop.clone());
        if let Some(grid) = prepared.detect_grids().first() {
            let mut bytes = Vec::new();
            if grid.decode_to(&mut bytes).is_ok() {
                result = Some(bytes);
                break;
            }
        }
    }
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    let success = result.is_some();
    (success, result, elapsed)
}

fn detect_zbar(crops: &[GrayImage]) -> (bool, Option<Vec<u8>>, f64) {
    let start = Instant::now();
    let mut result = None;
    for crop in crops {
        let mut scanner = ZBarImageScanner::new();
        let _ = scanner.set_config(
            ZBarSymbolType::ZBarNone,
            zbar_rust::ZBarConfig::ZBarCfgEnable,
            0,
        );
        let _ = scanner.set_config(
            ZBarSymbolType::ZBarQRCode,
            zbar_rust::ZBarConfig::ZBarCfgEnable,
            1,
        );
        if let Ok(results) = scanner.scan_y800(crop.as_bytes(), crop.width(), crop.height()) {
            for r in results {
                if r.symbol_type == ZBarSymbolType::ZBarQRCode {
                    result = Some(r.data);
                    break;
                }
            }
        }
        if result.is_some() {
            break;
        }
    }
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    let success = result.is_some();
    (success, result, elapsed)
}

fn detect_zedbar(crops: &[GrayImage]) -> (bool, Option<Vec<u8>>, f64) {
    let start = Instant::now();
    let mut result = None;
    for crop in crops {
        let config = DecoderConfig::new().enable(config::QrCode);
        let mut scanner = Scanner::with_config(config);
        if let Ok(mut img) = Image::from_gray(crop.as_bytes(), crop.width(), crop.height()) {
            let symbols = scanner.scan(&mut img);
            for s in symbols {
                if s.symbol_type() == SymbolType::QrCode {
                    result = Some(s.data().to_vec());
                    break;
                }
            }
        }
        if result.is_some() {
            break;
        }
    }
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    let success = result.is_some();
    (success, result, elapsed)
}

fn to_hex(data: &Option<Vec<u8>>) -> Option<String> {
    data.as_ref().map(|d| hex::encode(d))
}

fn main() {
    let args = Args::parse();

    // Find all PNG files recursively
    let mut png_files: Vec<PathBuf> = Vec::new();
    collect_pngs(&args.image_dir, &mut png_files);
    png_files.sort();

    if let Some(limit) = args.limit {
        png_files.truncate(limit);
    }

    let total = png_files.len();
    eprintln!("Found {} PNG files", total);

    let progress = Mutex::new(0usize);

    let results: Vec<ImageResult> = png_files
        .par_iter()
        .map(|path| {
            let img = image::open(path).expect("Failed to open image").into_luma8();
            let (width, height) = img.dimensions();
            let crops = get_crop_areas(&img);

            let (rqrr_ok, rqrr_data, rqrr_ms) = detect_rqrr(&crops);
            let (zbar_ok, zbar_data, zbar_ms) = detect_zbar(&crops);
            let (zedbar_ok, zedbar_data, zedbar_ms) = detect_zedbar(&crops);

            let result = ImageResult {
                path: path.to_string_lossy().to_string(),
                width,
                height,
                readers: vec![
                    ReaderResult {
                        reader: "rqrr".to_string(),
                        success: rqrr_ok,
                        data_hex: to_hex(&rqrr_data),
                        time_ms: rqrr_ms,
                    },
                    ReaderResult {
                        reader: "zbar".to_string(),
                        success: zbar_ok,
                        data_hex: to_hex(&zbar_data),
                        time_ms: zbar_ms,
                    },
                    ReaderResult {
                        reader: "zedbar".to_string(),
                        success: zedbar_ok,
                        data_hex: to_hex(&zedbar_data),
                        time_ms: zedbar_ms,
                    },
                ],
            };

            let mut count = progress.lock().unwrap();
            *count += 1;
            if *count % 100 == 0 || *count == total {
                eprintln!("Progress: {}/{}", *count, total);
            }

            result
        })
        .collect();

    let benchmark = BenchmarkResults {
        total_images: total,
        results,
    };

    let json = serde_json::to_string_pretty(&benchmark).expect("Failed to serialize");
    std::fs::write(&args.output, &json).expect("Failed to write output");
    eprintln!("Results written to {}", args.output.display());

    // Print summary
    print_summary(&benchmark);
}

fn collect_pngs(dir: &PathBuf, files: &mut Vec<PathBuf>) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_pngs(&path, files);
            } else if path.extension().map_or(false, |ext| ext == "png") {
                files.push(path);
            }
        }
    }
}

fn print_summary(benchmark: &BenchmarkResults) {
    let readers = ["rqrr", "zbar", "zedbar"];
    println!("\nRust QR Code Reader Benchmark");
    println!("=============================");
    println!("Images: {}\n", benchmark.total_images);

    println!(
        "{:<8} | {:>7} | {:>4} | {:>6} | {:>8} | {:>8} | {:>8} | {:>8} | {:>8}",
        "Reader", "Success", "Fail", "Rate", "Mean", "Median", "Min", "Max", "p95"
    );
    println!("{}", "-".repeat(95));

    for reader_name in &readers {
        let mut successes = 0;
        let mut failures = 0;
        let mut times: Vec<f64> = Vec::new();

        for result in &benchmark.results {
            for reader in &result.readers {
                if reader.reader == *reader_name {
                    if reader.success {
                        successes += 1;
                    } else {
                        failures += 1;
                    }
                    times.push(reader.time_ms);
                }
            }
        }

        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let total = successes + failures;
        let rate = if total > 0 {
            100.0 * successes as f64 / total as f64
        } else {
            0.0
        };
        let mean = if !times.is_empty() {
            times.iter().sum::<f64>() / times.len() as f64
        } else {
            0.0
        };
        let median = if !times.is_empty() {
            times[times.len() / 2]
        } else {
            0.0
        };
        let min = times.first().copied().unwrap_or(0.0);
        let max = times.last().copied().unwrap_or(0.0);
        let p95 = if !times.is_empty() {
            times[(times.len() as f64 * 0.95) as usize]
        } else {
            0.0
        };

        println!(
            "{:<8} | {:>7} | {:>4} | {:>5.1}% | {:>6.2}ms | {:>6.2}ms | {:>6.2}ms | {:>6.2}ms | {:>6.2}ms",
            reader_name, successes, failures, rate, mean, median, min, max, p95
        );
    }

    // Discrepancies: zbar vs zedbar
    println!("\nDiscrepancies (zbar vs zedbar):");
    let mut zbar_only: Vec<String> = Vec::new();
    let mut zedbar_only: Vec<String> = Vec::new();
    let mut data_mismatches: Vec<String> = Vec::new();

    for result in &benchmark.results {
        let zbar_r = result.readers.iter().find(|r| r.reader == "zbar");
        let zedbar_r = result.readers.iter().find(|r| r.reader == "zedbar");
        if let (Some(zbar), Some(zedbar)) = (zbar_r, zedbar_r) {
            if zbar.success && !zedbar.success {
                zbar_only.push(result.path.clone());
            } else if !zbar.success && zedbar.success {
                zedbar_only.push(result.path.clone());
            } else if zbar.success && zedbar.success && zbar.data_hex != zedbar.data_hex {
                data_mismatches.push(result.path.clone());
            }
        }
    }

    println!(
        "  zbar succeeded, zedbar failed ({}): {}",
        zbar_only.len(),
        if zbar_only.is_empty() {
            "none".to_string()
        } else {
            format!("\n    {}", zbar_only.join("\n    "))
        }
    );
    println!(
        "  zedbar succeeded, zbar failed ({}): {}",
        zedbar_only.len(),
        if zedbar_only.is_empty() {
            "none".to_string()
        } else {
            format!("\n    {}", zedbar_only.join("\n    "))
        }
    );
    println!("  Data mismatches: {}", data_mismatches.len());
    for p in &data_mismatches {
        println!("    {}", p);
    }
}
