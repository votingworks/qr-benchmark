import { readdir, stat, writeFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';
import { parseArgs } from 'node:util';
import sharp from 'sharp';
import { detect as qrdetect } from '@votingworks/qrdetect';
import { decode as quircDecode } from 'node-quirc';
import { scanGrayscale } from 'zedbar';

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    limit: { type: 'string', short: 'l' },
    output: { type: 'string', short: 'o', default: 'node_results.json' },
  },
});

const imageDir = positionals[0];
if (!imageDir) {
  console.error('Usage: node benchmark.mjs [--limit N] [--output FILE] <image_dir>');
  process.exit(1);
}

const limit = values.limit ? parseInt(values.limit, 10) : undefined;
const outputFile = values.output;

async function collectPngs(dir) {
  const files = [];
  const entries = await readdir(dir, { withFileTypes: true });
  for (const entry of entries) {
    const fullPath = join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...await collectPngs(fullPath));
    } else if (entry.name.endsWith('.png')) {
      files.push(fullPath);
    }
  }
  return files;
}

function rgbaToGrayscale(data, width, height) {
  const grayscale = new Uint8Array(width * height);
  for (let rgbaIndex = 0, grayIndex = 0; rgbaIndex < data.length; rgbaIndex += 4, grayIndex += 1) {
    const r = data[rgbaIndex];
    const g = data[rgbaIndex + 1];
    const b = data[rgbaIndex + 2];
    grayscale[grayIndex] = Math.round(0.299 * r + 0.587 * g + 0.114 * b);
  }
  return grayscale;
}

async function getCrops(imagePath) {
  const img = sharp(imagePath);
  const metadata = await img.metadata();
  const { width, height } = metadata;
  const cropSize = Math.floor(width / 4);

  // Bottom-left crop
  const blRgba = await sharp(imagePath)
    .extract({ left: 0, top: height - cropSize, width: cropSize, height: cropSize })
    .ensureAlpha()
    .raw()
    .toBuffer({ resolveWithObject: true });

  // Top-right crop
  const trRgba = await sharp(imagePath)
    .extract({ left: width - cropSize, top: 0, width: cropSize, height: cropSize })
    .ensureAlpha()
    .raw()
    .toBuffer({ resolveWithObject: true });

  return {
    width,
    height,
    crops: [
      { rgba: new Uint8ClampedArray(blRgba.data), width: blRgba.info.width, height: blRgba.info.height },
      { rgba: new Uint8ClampedArray(trRgba.data), width: trRgba.info.width, height: trRgba.info.height },
    ],
  };
}

function detectQrdetect(crops) {
  const start = performance.now();
  let data = null;
  for (const crop of crops) {
    try {
      const results = qrdetect(crop.rgba, crop.width, crop.height);
      if (results && results.length > 0) {
        data = Buffer.from(results[0].data);
        break;
      }
    } catch {
      // ignore
    }
  }
  const elapsed = performance.now() - start;
  return { success: data !== null, data, timeMs: elapsed };
}

async function detectQuirc(crops) {
  const start = performance.now();
  let data = null;
  for (const crop of crops) {
    try {
      const imageData = { data: crop.rgba, width: crop.width, height: crop.height };
      const results = await quircDecode(imageData);
      const valid = results.filter(r => !('err' in r));
      if (valid.length > 0) {
        data = valid[0].data;
        break;
      }
    } catch {
      // ignore
    }
  }
  const elapsed = performance.now() - start;
  return { success: data !== null, data, timeMs: elapsed };
}

function detectZedbarWasm(crops) {
  const start = performance.now();
  let data = null;
  for (const crop of crops) {
    try {
      const grayscale = rgbaToGrayscale(crop.rgba, crop.width, crop.height);
      const results = scanGrayscale(grayscale, crop.width, crop.height);
      if (results && results.length > 0) {
        data = Buffer.from(results[0].data);
        break;
      }
    } catch {
      // ignore
    }
  }
  const elapsed = performance.now() - start;
  return { success: data !== null, data, timeMs: elapsed };
}

function toHex(buf) {
  if (!buf) return null;
  return Buffer.from(buf).toString('hex');
}

async function main() {
  let pngFiles = await collectPngs(resolve(imageDir));
  pngFiles.sort();

  if (limit) {
    pngFiles = pngFiles.slice(0, limit);
  }

  const total = pngFiles.length;
  console.error(`Found ${total} PNG files`);

  const results = [];

  for (let i = 0; i < pngFiles.length; i++) {
    const path = pngFiles[i];
    try {
      const { width, height, crops } = await getCrops(path);

      const qrdetectResult = detectQrdetect(crops);
      const quircResult = await detectQuirc(crops);
      const zedbarResult = detectZedbarWasm(crops);

      results.push({
        path,
        width,
        height,
        readers: [
          {
            reader: 'quirc',
            success: quircResult.success,
            data_hex: toHex(quircResult.data),
            time_ms: quircResult.timeMs,
          },
          {
            reader: 'qrdetect',
            success: qrdetectResult.success,
            data_hex: toHex(qrdetectResult.data),
            time_ms: qrdetectResult.timeMs,
          },
          {
            reader: 'zedbar-wasm',
            success: zedbarResult.success,
            data_hex: toHex(zedbarResult.data),
            time_ms: zedbarResult.timeMs,
          },
        ],
      });
    } catch (err) {
      console.error(`Error processing ${path}: ${err.message}`);
      results.push({
        path,
        width: 0,
        height: 0,
        readers: [
          { reader: 'quirc', success: false, data_hex: null, time_ms: 0 },
          { reader: 'qrdetect', success: false, data_hex: null, time_ms: 0 },
          { reader: 'zedbar-wasm', success: false, data_hex: null, time_ms: 0 },
        ],
      });
    }

    if ((i + 1) % 100 === 0 || i + 1 === total) {
      console.error(`Progress: ${i + 1}/${total}`);
    }
  }

  const benchmark = { total_images: total, results };
  await writeFile(outputFile, JSON.stringify(benchmark, null, 2));
  console.error(`Results written to ${outputFile}`);

  printSummary(benchmark);
}

function printSummary(benchmark) {
  const readerNames = ['quirc', 'qrdetect', 'zedbar-wasm'];
  console.log('\nNode QR Code Reader Benchmark');
  console.log('=============================');
  console.log(`Images: ${benchmark.total_images}\n`);

  console.log(
    `${'Reader'.padEnd(12)} | ${'Success'.padStart(7)} | ${'Fail'.padStart(4)} | ${'Rate'.padStart(6)} | ${'Mean'.padStart(8)} | ${'Median'.padStart(8)} | ${'Min'.padStart(8)} | ${'Max'.padStart(8)} | ${'p95'.padStart(8)}`
  );
  console.log('-'.repeat(100));

  for (const readerName of readerNames) {
    let successes = 0;
    let failures = 0;
    const times = [];

    for (const result of benchmark.results) {
      const reader = result.readers.find(r => r.reader === readerName);
      if (reader) {
        if (reader.success) successes++;
        else failures++;
        times.push(reader.time_ms);
      }
    }

    times.sort((a, b) => a - b);
    const total = successes + failures;
    const rate = total > 0 ? (100.0 * successes / total) : 0;
    const mean = times.length > 0 ? times.reduce((a, b) => a + b, 0) / times.length : 0;
    const median = times.length > 0 ? times[Math.floor(times.length / 2)] : 0;
    const min = times.length > 0 ? times[0] : 0;
    const max = times.length > 0 ? times[times.length - 1] : 0;
    const p95 = times.length > 0 ? times[Math.floor(times.length * 0.95)] : 0;

    console.log(
      `${readerName.padEnd(12)} | ${String(successes).padStart(7)} | ${String(failures).padStart(4)} | ${rate.toFixed(1).padStart(5)}% | ${mean.toFixed(2).padStart(6)}ms | ${median.toFixed(2).padStart(6)}ms | ${min.toFixed(2).padStart(6)}ms | ${max.toFixed(2).padStart(6)}ms | ${p95.toFixed(2).padStart(6)}ms`
    );
  }

  // Discrepancies: qrdetect vs zedbar-wasm
  console.log('\nDiscrepancies (qrdetect vs zedbar-wasm):');
  const qrdetectOnly = [];
  const zedbarWasmOnly = [];
  const dataMismatches = [];

  for (const result of benchmark.results) {
    const qr = result.readers.find(r => r.reader === 'qrdetect');
    const zw = result.readers.find(r => r.reader === 'zedbar-wasm');
    if (qr && zw) {
      if (qr.success && !zw.success) qrdetectOnly.push(result.path);
      else if (!qr.success && zw.success) zedbarWasmOnly.push(result.path);
      else if (qr.success && zw.success && qr.data_hex !== zw.data_hex) dataMismatches.push(result.path);
    }
  }

  console.log(`  qrdetect succeeded, zedbar-wasm failed (${qrdetectOnly.length}): ${qrdetectOnly.length === 0 ? 'none' : '\n    ' + qrdetectOnly.join('\n    ')}`);
  console.log(`  zedbar-wasm succeeded, qrdetect failed (${zedbarWasmOnly.length}): ${zedbarWasmOnly.length === 0 ? 'none' : '\n    ' + zedbarWasmOnly.join('\n    ')}`);
  console.log(`  Data mismatches: ${dataMismatches.length}`);
  for (const p of dataMismatches) {
    console.log(`    ${p}`);
  }
}

main().catch(err => {
  console.error(err);
  process.exit(1);
});
