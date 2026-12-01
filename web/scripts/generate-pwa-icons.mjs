import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import sharp from "sharp";

const root = new URL("../", import.meta.url);
const logoSvg = await readFile(new URL("../assets/logo.svg", root), "utf8");
const inner = logoSvg
  .replace(/^<svg[^>]*>/, "")
  .replace(/<\/svg>\s*$/, "");

function buildIconSvg(size, scale) {
  const pad = ((1 - scale) / 2) * size;
  const logoSize = size * scale;
  const bg = `<defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#162720"/><stop offset="100%" stop-color="#0b1612"/></linearGradient></defs><rect width="${size}" height="${size}" fill="url(#bg)"/>`;
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 ${size} ${size}">${bg}<svg x="${pad}" y="${pad}" width="${logoSize}" height="${logoSize}" viewBox="0 0 120 120">${inner}</svg></svg>`;
}

const targets = [
  { path: "public/assets/apple-touch-icon.png", size: 180, scale: 0.72 },
  { path: "public/assets/icon-192.png", size: 192, scale: 0.72 },
  { path: "public/assets/icon-512.png", size: 512, scale: 0.72 },
  { path: "public/assets/icon-512-maskable.png", size: 512, scale: 0.64 },
];

for (const target of targets) {
  const svg = Buffer.from(buildIconSvg(target.size, target.scale));
  const out = fileURLToPath(new URL(target.path, root));
  await sharp(svg)
    .resize(target.size, target.size)
    .flatten({ background: "#0b1612" })
    .png({ compressionLevel: 9 })
    .toFile(out);
  console.log(`${out} (${target.size}x${target.size}, opaque)`);
}
