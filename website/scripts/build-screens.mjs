import fs from 'node:fs/promises';
import path from 'node:path';
import sharp from 'sharp';

const ROOT = path.resolve(import.meta.dirname, '..');
const SRC_DIR = path.join(ROOT, 'public', 'screens');
const OUT_DIR = path.join(ROOT, 'dist', 'screens');

const JOBS = [
  { name: 'home.jpg', widths: [640, 1200, 2400] },
  { name: 'home-dark.jpg', widths: [640, 1200, 2400] },
  { name: 'run-lanes.jpg', widths: [480, 720, 960, 1440] },
  { name: 'recovery-center.jpg', widths: [480, 720, 960, 1440] },
  { name: 'ai-studio.jpg', widths: [480, 720, 960, 1440] },
  { name: 'publish-requests.jpg', widths: [480, 720, 960, 1440] },
  { name: 'agents-access.jpg', widths: [480, 720, 960, 1440] },
  { name: 'activity.jpg', widths: [480, 720, 960, 1440] },
  { name: 'detail-proposal.jpg', widths: [960, 1920] },
  { name: 'detail-proposal-dark.jpg', widths: [960, 1920] },
  { name: 'detail-activity.jpg', widths: [900, 1800] },
  { name: 'detail-failure.jpg', widths: [640, 1280] },
  { name: 'detail-failure-dark.jpg', widths: [640, 1280] },
  { name: 'detail-workflows.jpg', widths: [900, 1800] },
];

async function main() {
  await fs.mkdir(OUT_DIR, { recursive: true });
  let count = 0;

  for (const job of JOBS) {
    const src = path.join(SRC_DIR, job.name);
    const stem = job.name.replace(/\.[^.]+$/, '');
    const meta = await sharp(src).metadata();

    for (const width of job.widths) {
      if (meta.width && width > meta.width) continue;
      const out = path.join(OUT_DIR, `${stem}-${width}.webp`);
      await sharp(src)
        .resize({ width, withoutEnlargement: true })
        .webp({ quality: 82, effort: 5 })
        .toFile(out);
      count++;
    }
  }

  if (count === 0) {
    throw new Error('[screens] No responsive WebP assets generated');
  }

  // Rasterize the Open Graph card to 1200x630 PNG: X, Slack, Discord, and iMessage ignore SVG og:image.
  const ogSrc = path.join(ROOT, 'public', 'og-default.svg');
  const ogOut = path.join(ROOT, 'dist', 'og-default.png');
  await sharp(ogSrc, { density: 144 })
    .resize(1200, 630)
    .png({ compressionLevel: 9 })
    .toFile(ogOut);

  console.log(`[screens] Wrote ${count} responsive WebP asset(s) to dist/screens and dist/og-default.png`);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
