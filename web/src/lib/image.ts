/**
 * 图片附件读取：类型 / 体积校验，超过 2048px 时长边等比缩放，输出 data URL。
 * 规则与后端 `crates/lumen-api/src/routes/chat.rs` 的 `validate_images` 保持一致：
 * png/jpeg/webp/gif，单张 ≤ 8 MB，每条消息 ≤ 6 张。
 */

export const IMAGE_MIME_TYPES = ['image/png', 'image/jpeg', 'image/webp', 'image/gif'] as const;

export type ImageMime = (typeof IMAGE_MIME_TYPES)[number];

export const MAX_IMAGE_BYTES = 8 * 1024 * 1024;
export const MAX_IMAGES_PER_MESSAGE = 6;
export const MAX_IMAGE_EDGE = 2048;

export type LoadedImage = {
  mime: string;
  dataUrl: string;
  name: string;
  width: number;
  height: number;
  bytes: number;
};

export class ImageError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'ImageError';
  }
}

const EXTENSION_MIME: Record<string, ImageMime> = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  webp: 'image/webp',
  gif: 'image/gif',
};

/** 由 File 推断受支持的 mime，不在白名单时返回 null。 */
export function imageMimeOf(file: File): ImageMime | null {
  const declared = (file.type || '').toLowerCase();
  const match = IMAGE_MIME_TYPES.find(mime => mime === declared);
  if (match) return match;
  const extension = file.name.split('.').pop()?.toLowerCase() ?? '';
  return EXTENSION_MIME[extension] ?? null;
}

/** data URL 的原始字节数（base64 长度换算，去掉 header）。 */
export function dataUrlBytes(dataUrl: string): number {
  const comma = dataUrl.indexOf(',');
  if (comma < 0) return 0;
  const base64 = dataUrl.slice(comma + 1);
  const padding = base64.endsWith('==') ? 2 : base64.endsWith('=') ? 1 : 0;
  return Math.max(0, Math.floor((base64.length * 3) / 4) - padding);
}

/** 人类可读体积，用于附件角标。 */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 KB';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function readAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = reader.result;
      if (typeof result === 'string') resolve(result);
      else reject(new ImageError('读取图片失败'));
    };
    reader.onerror = () => reject(new ImageError('读取图片失败'));
    reader.readAsDataURL(file);
  });
}

function loadImage(dataUrl: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const image = new Image();
    image.onload = () => resolve(image);
    image.onerror = () => reject(new ImageError('图片解码失败'));
    image.src = dataUrl;
  });
}

function encodeMime(mime: string): { mime: string; quality?: number } {
  if (mime === 'image/jpeg') return { mime: 'image/jpeg', quality: 0.9 };
  if (mime === 'image/webp') return { mime: 'image/webp', quality: 0.92 };
  return { mime: 'image/png' };
}

function fallbackName(mime: string): string {
  const extension = mime.split('/')[1]?.replace('jpeg', 'jpg') ?? 'png';
  return `粘贴图片-${Date.now().toString(36)}.${extension}`;
}

/**
 * 读取一张图片附件。失败抛出 `ImageError`（消息可直接展示给用户）。
 * GIF 超过 2048px 时保留原始数据，避免 canvas 缩放把动图压成单帧。
 */
export async function readImageFile(file: File): Promise<LoadedImage> {
  const declared = imageMimeOf(file);
  const isImage = declared !== null || (file.type || '').startsWith('image/');
  if (!isImage) throw new ImageError(`「${file.name || '图片'}」不是图片`);
  if (!declared) {
    throw new ImageError(`不支持的图片格式：${file.type || file.name}（仅 png/jpeg/webp/gif）`);
  }
  if (file.size > MAX_IMAGE_BYTES) {
    throw new ImageError(`「${file.name || '图片'}」${formatBytes(file.size)}，超过单张 8 MB 限制`);
  }

  const original = await readAsDataUrl(file);
  const image = await loadImage(original);
  const width = image.naturalWidth || image.width;
  const height = image.naturalHeight || image.height;
  const name = file.name || fallbackName(declared);

  const longest = Math.max(width, height);
  if (longest <= MAX_IMAGE_EDGE || declared === 'image/gif') {
    return { mime: declared, dataUrl: original, name, width, height, bytes: dataUrlBytes(original) };
  }

  const scale = MAX_IMAGE_EDGE / longest;
  const nextWidth = Math.max(1, Math.round(width * scale));
  const nextHeight = Math.max(1, Math.round(height * scale));
  const canvas = document.createElement('canvas');
  canvas.width = nextWidth;
  canvas.height = nextHeight;
  const context = canvas.getContext('2d');
  if (!context) {
    return { mime: declared, dataUrl: original, name, width, height, bytes: dataUrlBytes(original) };
  }
  context.imageSmoothingEnabled = true;
  context.imageSmoothingQuality = 'high';
  context.drawImage(image, 0, 0, nextWidth, nextHeight);
  const encoded = encodeMime(declared);
  const dataUrl = canvas.toDataURL(encoded.mime, encoded.quality);
  return {
    mime: encoded.mime,
    dataUrl,
    name,
    width: nextWidth,
    height: nextHeight,
    bytes: dataUrlBytes(dataUrl),
  };
}
