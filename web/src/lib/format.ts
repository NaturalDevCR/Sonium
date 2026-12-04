export function formatMeasurement(value: number | null | undefined, unit = '', digits = 0): string {
  if (value == null || !Number.isFinite(value)) return '—';
  const measurement = value.toLocaleString(undefined, { maximumFractionDigits: digits });
  return unit ? `${measurement} ${unit}` : measurement;
}
