const enNumbers = new Intl.NumberFormat("en-US");

export function formatCount(value: number): string {
  return enNumbers.format(value);
}

export function percent(done: number, total: number): number {
  return Math.min(100, Math.max(0, Math.round((done / total) * 100)));
}
