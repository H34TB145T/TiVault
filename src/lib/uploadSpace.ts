const CHUNK_BYTES = 1_000_000_000;
const FRAME_BYTES = 8 * 1024 ** 2;
export const UPLOAD_SAFETY_RESERVE = 256 * 1024 ** 2;

/** Browser uploads stage a full copy before desktop-style chunk preparation. */
export function browserUploadRequiredSpace(sizes: number[], reservedBytes = 0): number {
  const staging = sizes.reduce((sum, size) => sum + size, 0);
  const chunks = sizes.map(size => Math.min(size + Math.ceil(size / FRAME_BYTES) * 44 + 8, CHUNK_BYTES))
    .sort((a, b) => b - a).slice(0, 4).reduce((sum, size) => sum + size, 0);
  return staging + chunks + reservedBytes + UPLOAD_SAFETY_RESERVE;
}
