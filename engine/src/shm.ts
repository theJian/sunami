import * as path from "node:path";
import * as fs from "node:fs";
import type { NativeImage, OffscreenSharedTexture, Rectangle } from "electron";

interface PooledCopyStats {
  shmName: string;
  width: number;
  height: number;
  fullWidth: number;
  fullHeight: number;
  dirtyX: number;
  dirtyY: number;
  byteLen: number;
}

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
  copyIosurfacePooled(
    ioSurfaceBuf: Buffer,
    pixelFormat?: string,
    x?: number,
    y?: number,
    w?: number,
    h?: number
  ): PooledCopyStats;
  copyBitmapPooled(
    bitmapBuf: Buffer,
    width: number,
    height: number,
    stride?: number | null,
    x?: number,
    y?: number,
    w?: number,
    h?: number
  ): PooledCopyStats;
  unlinkShm(shmName: string): void;
  cleanupShmPool(): void;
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

export interface DirtyRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface ShmFrameOutput {
  shmName: string;
  seq: number;
  widthPx: number;
  heightPx: number;
  byteLen: number;
  dirtyRect: DirtyRect | null;
}

const MAX_PATCHES_BEFORE_FULL = 40;
const PARTIAL_MAX_AREA_PERCENT = 45;

export function cleanupShmPool(): void {
  try {
    getShmAddon().cleanupShmPool();
  } catch {
    // Ignore cleanup errors during shutdown.
  }
}

function shouldAttemptPartial(
  allowPartial: boolean,
  wholeSurface: boolean,
  lastFullSize: { width: number; height: number } | null,
  patchesSinceFull: number,
  rect: Rectangle | undefined
): rect is Rectangle {
  if (!allowPartial || wholeSurface || !lastFullSize) return false;
  if (patchesSinceFull >= MAX_PATCHES_BEFORE_FULL) return false;
  if (!rect || rect.width <= 0 || rect.height <= 0) return false;
  const rectArea = rect.width * rect.height;
  const fullArea = Math.max(1, lastFullSize.width * lastFullSize.height);
  return rectArea * 100 <= fullArea * PARTIAL_MAX_AREA_PERCENT;
}

function toFullOutput(stats: PooledCopyStats, seq: number): ShmFrameOutput {
  return {
    shmName: stats.shmName,
    seq,
    widthPx: stats.fullWidth,
    heightPx: stats.fullHeight,
    byteLen: stats.byteLen,
    dirtyRect: null,
  };
}

export function copySharedTextureToShm(
  texture: OffscreenSharedTexture,
  allowPartial: boolean,
  wholeSurface: boolean,
  lastFullSize: { width: number; height: number } | null,
  patchesSinceFull: number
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
  frameSeq = (frameSeq + 1) >>> 0;
  const seq = frameSeq;

  if (shouldAttemptPartial(allowPartial, wholeSurface, lastFullSize, patchesSinceFull, rect)) {
    try {
      const stats = addon.copyIosurfacePooled(
        ioSurface,
        info.pixelFormat,
        Math.max(0, Math.floor(rect.x)),
        Math.max(0, Math.floor(rect.y)),
        Math.ceil(rect.width),
        Math.ceil(rect.height)
      );
      if (
        lastFullSize &&
        stats.fullWidth === lastFullSize.width &&
        stats.fullHeight === lastFullSize.height &&
        stats.width * stats.height * 100 <= stats.fullWidth * stats.fullHeight * PARTIAL_MAX_AREA_PERCENT
      ) {
        return {
          shmName: stats.shmName,
          seq,
          widthPx: stats.fullWidth,
          heightPx: stats.fullHeight,
          byteLen: stats.byteLen,
          dirtyRect: {
            x: stats.dirtyX,
            y: stats.dirtyY,
            width: stats.width,
            height: stats.height,
          },
        };
      }
      addon.unlinkShm(stats.shmName);
    } catch {
      // Fall back cleanly to full-frame copy when dirty rect misses surface bounds.
    }
  }

  return toFullOutput(addon.copyIosurfacePooled(ioSurface, info.pixelFormat), seq);
}

export function copyNativeImageToShm(
  image: NativeImage,
  dirtyRect: Rectangle,
  dpr: number,
  allowPartial: boolean,
  wholeSurface: boolean,
  lastFullSize: { width: number; height: number } | null,
  patchesSinceFull: number
): ShmFrameOutput | null {
  const size = image.getSize();
  if (size.width <= 0 || size.height <= 0) {
    return null;
  }
  const bitmap = image.toBitmap();
  if (bitmap.length === 0) {
    return null;
  }
  const addon = getShmAddon();
  frameSeq = (frameSeq + 1) >>> 0;
  const seq = frameSeq;

  if (
    Math.abs(dpr - 1) < 0.01 &&
    shouldAttemptPartial(allowPartial, wholeSurface, lastFullSize, patchesSinceFull, dirtyRect) &&
    size.width === lastFullSize!.width &&
    size.height === lastFullSize!.height
  ) {
    try {
      const stats = addon.copyBitmapPooled(
        bitmap,
        size.width,
        size.height,
        null,
        Math.max(0, Math.floor(dirtyRect.x)),
        Math.max(0, Math.floor(dirtyRect.y)),
        Math.ceil(dirtyRect.width),
        Math.ceil(dirtyRect.height)
      );
      return {
        shmName: stats.shmName,
        seq,
        widthPx: stats.fullWidth,
        heightPx: stats.fullHeight,
        byteLen: stats.byteLen,
        dirtyRect: {
          x: stats.dirtyX,
          y: stats.dirtyY,
          width: stats.width,
          height: stats.height,
        },
      };
    } catch {
      // Fall back to full bitmap copy.
    }
  }

  return toFullOutput(addon.copyBitmapPooled(bitmap, size.width, size.height), seq);
}
