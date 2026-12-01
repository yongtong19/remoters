import jsQR from 'jsqr';
import QRCode from 'qrcode';

export interface PairingQrPayload {
  address: string;
  code: string;
}

export type QrImageSource =
  | Blob
  | ImageBitmap
  | HTMLVideoElement
  | HTMLImageElement
  | HTMLCanvasElement
  | OffscreenCanvas;

/**
 * Encodes a host address and pairing code into the canonical Remote.rs pairing URI.
 */
export function encodePairingUri(address: string, code: string): string {
  const cleanAddress = address.trim();
  const cleanCode = code.trim();
  const params = new URLSearchParams();
  if (cleanAddress) {
    params.set('address', cleanAddress);
  }
  if (cleanCode) {
    params.set('code', cleanCode);
  }
  return `remoters://connect?${params.toString()}`;
}

/**
 * Parses a Remote.rs pairing URI (`remoters://connect?...` or `remoters://pair?...`,
 * supporting `address=` or `addr=` aliases). Returns null for invalid payloads.
 */
export function parsePairingUri(raw: string): PairingQrPayload | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed || !/^remoters:\/\//i.test(trimmed)) {
    return null;
  }

  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol.toLowerCase() !== 'remoters:') {
      return null;
    }

    let action = parsed.hostname.toLowerCase();
    let pathname = parsed.pathname.replace(/^\/+/, '');
    if (!action && pathname) {
      const parts = pathname.split('/');
      action = (parts[0] || '').toLowerCase();
      pathname = parts.slice(1).join('/');
    }

    if ((action !== 'connect' && action !== 'pair') || pathname !== '') {
      return null;
    }

    const address = (parsed.searchParams.get('address') ?? parsed.searchParams.get('addr') ?? '').trim();
    const code = (parsed.searchParams.get('code') ?? '').trim();
    if (!code) {
      return null;
    }

    return { address, code };
  } catch {
    return null;
  }
}

/**
 * Renders a crisp PNG data URL (`data:image/png;base64,...`) for the pairing URI.
 */
export async function renderPairingQrDataUrl(address: string, code: string): Promise<string> {
  const uri = encodePairingUri(address, code);
  return QRCode.toDataURL(uri, {
    type: 'image/png',
    width: 240,
    margin: 3,
    errorCorrectionLevel: 'M',
    color: {
      dark: '#000000ff',
      light: '#ffffffff',
    },
  });
}

function create2dCanvas(
  width: number,
  height: number
): {
  canvas: OffscreenCanvas | HTMLCanvasElement;
  ctx: OffscreenCanvasRenderingContext2D | CanvasRenderingContext2D;
} | null {
  if (typeof OffscreenCanvas !== 'undefined') {
    const canvas = new OffscreenCanvas(width, height);
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    if (ctx) return { canvas, ctx };
  }
  if (typeof document !== 'undefined') {
    const canvas = document.createElement('canvas');
    canvas.width = width;
    canvas.height = height;
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    if (ctx) return { canvas, ctx };
  }
  return null;
}

function decodeDrawable(
  drawable: CanvasImageSource,
  srcWidth: number,
  srcHeight: number,
  maxDimension: number
): string | null {
  if (srcWidth <= 0 || srcHeight <= 0) return null;

  const scale = Math.min(1, maxDimension / Math.max(srcWidth, srcHeight));
  const width = Math.max(1, Math.round(srcWidth * scale));
  const height = Math.max(1, Math.round(srcHeight * scale));

  const target = create2dCanvas(width, height);
  if (!target) return null;

  const { ctx } = target;
  ctx.fillStyle = '#ffffff';
  ctx.fillRect(0, 0, width, height);
  ctx.drawImage(drawable, 0, 0, width, height);

  const imageData = ctx.getImageData(0, 0, width, height);
  const result = jsQR(imageData.data, width, height, {
    inversionAttempts: 'attemptBoth',
  });
  return result?.data ?? null;
}

function loadImageElementFromBlob(blob: Blob): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const url = URL.createObjectURL(blob);
    const img = new Image();
    img.onload = () => {
      URL.revokeObjectURL(url);
      resolve(img);
    };
    img.onerror = () => {
      URL.revokeObjectURL(url);
      reject(new Error('Failed to decode image'));
    };
    img.src = url;
  });
}

/**
 * Decodes a QR code string from a Blob/File (PNG/JPG/WebP/BMP), ImageBitmap,
 * HTMLImageElement, Canvas, or live HTMLVideoElement frame via offscreen Canvas + jsQR.
 */
export async function decodeQrFromImageSource(source: QrImageSource): Promise<string | null> {
  if (typeof Blob !== 'undefined' && source instanceof Blob) {
    if (typeof createImageBitmap === 'function') {
      let bitmap: ImageBitmap | null = null;
      try {
        bitmap = await createImageBitmap(source);
        return decodeDrawable(bitmap, bitmap.width, bitmap.height, 2400);
      } catch {
        // Fallback to HTMLImageElement below if createImageBitmap rejects this format
      } finally {
        bitmap?.close();
      }
    }
    const img = await loadImageElementFromBlob(source);
    return decodeDrawable(img, img.naturalWidth || img.width, img.naturalHeight || img.height, 2400);
  }

  if (typeof HTMLVideoElement !== 'undefined' && source instanceof HTMLVideoElement) {
    if (source.readyState < 2 || source.videoWidth <= 0 || source.videoHeight <= 0) {
      return null;
    }
    return decodeDrawable(source, source.videoWidth, source.videoHeight, 1280);
  }

  if (typeof HTMLImageElement !== 'undefined' && source instanceof HTMLImageElement) {
    const width = source.naturalWidth || source.width;
    const height = source.naturalHeight || source.height;
    return decodeDrawable(source, width, height, 2400);
  }

  return decodeDrawable(
    source as CanvasImageSource,
    (source as { width: number }).width,
    (source as { height: number }).height,
    2400
  );
}

function dataUrlToPngBlob(dataUrl: string): Blob {
  const commaIdx = dataUrl.indexOf(',');
  if (commaIdx < 0) {
    throw new Error('Invalid data URL');
  }
  const base64 = dataUrl.slice(commaIdx + 1);
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return new Blob([bytes], { type: 'image/png' });
}

/**
 * Copies a PNG QR data URL to the clipboard as `image/png` (falling back to text URI if unsupported).
 */
export async function copyQrDataUrlToClipboard(dataUrl: string, fallbackUri?: string): Promise<void> {
  if (typeof ClipboardItem !== 'undefined' && navigator.clipboard?.write) {
    const blob = dataUrlToPngBlob(dataUrl);
    await navigator.clipboard.write([new ClipboardItem({ 'image/png': blob })]);
    return;
  }
  if (fallbackUri && navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(fallbackUri);
    return;
  }
  throw new Error('Clipboard image write unavailable');
}
