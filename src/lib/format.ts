const enNumbers = new Intl.NumberFormat("en-US");

export function formatCount(value: number): string {
  return enNumbers.format(value);
}
