import * as path from "node:path";
import * as fs from "node:fs";
import type { NativeImage, OffscreenSharedTexture } from "electron";

interface NativeAddon {
  copyIosurfaceToShm(
    ioSurfaceBuf: Buffer,
    shmName: string,
    pixelFormat?: string
  ): { width: number; height: number; byteLen: number };
  copyBitmapToShm(
    bitmapBuf: Buffer,
    width: number,
    height: number,
    shmName: string,
    stride?: number
  ): { width: number; height: number; byteLen: number };
  unlinkShm(shmName: string): void;
}

let cachedAddon: NativeAddon | null = null;
let frameSeq = 0;

function resolveAddonPath(): string {
  const candidates = [
    path.resolve(__dirname, "../native/iosurface_shm.node"),
    path.resolve(__dirname, "../../native/iosurface_shm.node"),
    path.resolve(process.cwd(), "native/iosurface_shm.node"),
  ];
  for (const p of candidates) {
    if (fs.existsSync(p)) {
      return p;
    }
  }
  throw new Error(`iosurface_shm.node not found in: ${candidates.join(", ")}`);
}

export function getShmAddon(): NativeAddon {
  if (!cachedAddon) {
    const addonPath = resolveAddonPath();
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    cachedAddon = require(addonPath) as NativeAddon;
  }
  return cachedAddon;
}

/**
 * Generates a unique macOS-safe POSIX SHM name (`<= 31` chars including leading `/`).
 */
export function nextShmName(): { name: string; seq: number } {
  frameSeq = (frameSeq + 1) >>> 0;
  const pidHex = process.pid.toString(16);
  const seqHex = frameSeq.toString(16);
  const name = `/sn_${pidHex}_${seqHex}`;
  return { name, seq: frameSeq };
}

export interface ShmFrameOutput {
  shmName: string;
  seq: number;
  widthPx: number;
  heightPx: number;
  byteLen: number;
}

export function copySharedTextureToShm(
  texture: OffscreenSharedTexture,
  wholeSurface: boolean
): ShmFrameOutput | null {
  const info = texture.textureInfo;
  if (!info || info.widgetType !== "frame" || info.pixelFormat !== "bgra") {
    return null;
  }
  const rect = info.metadata?.captureUpdateRect;
  if (rect && (rect.width <= 0 || rect.height <= 0) && !wholeSurface) {
    return null;
  }
  const ioSurface = info.handle?.ioSurface;
  if (!ioSurface) {
    return null;
  }
  const addon = getShmAddon();
  const { name, seq } = nextShmName();
  const stats = addon.copyIosurfaceToShm(ioSurface, name, info.pixelFormat);
  return {
    shmName: name,
    seq,
    widthPx: stats.width,
    heightPx: stats.height,
    byteLen: stats.byteLen,
  };
}

export function copyNativeImageToShm(image: NativeImage): ShmFrameOutput | null {
  const size = image.getSize();
  if (size.width <= 0 || size.height <= 0) {
    return null;
  }
  const bitmap = image.toBitmap();
  if (bitmap.length === 0) {
    return null;
  }
  const addon = getShmAddon();
  const { name, seq } = nextShmName();
  const stats = addon.copyBitmapToShm(bitmap, size.width, size.height, name);
  return {
    shmName: name,
    seq,
    widthPx: stats.width,
    heightPx: stats.height,
    byteLen: stats.byteLen,
  };
}
