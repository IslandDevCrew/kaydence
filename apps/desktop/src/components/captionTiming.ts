// Presentation only. The live text is always the latest complete hypothesis.
// Reused positions, including corrections, are immediately opaque. New groups
// share a single 86 ms visual budget regardless of the size of the burst.
export function captionDelay(
  index: number, previousCount: number, total: number, stride: number, firstVisible: number,
): number | undefined {
  const firstNew = Math.max(firstVisible, Math.ceil(previousCount / stride) * stride);
  if (index < firstNew || index >= total) return undefined;
  const offset = (index - firstNew) / stride;
  const last = Math.floor((total - firstNew - 1) / stride);
  return Math.round(offset * Math.min(23, 46 / Math.max(1, last)));
}
