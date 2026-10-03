// One stable color per capability, in engine dimension order, so the
// trend chart, its legend, and the card sparklines always agree.
// Okabe-Ito colorblind-safe palette via the theme chart vars.
const CHART_VARS: Record<string, string> = {
  classification: "var(--chart-1)",
  threading: "var(--chart-2)",
  matters: "var(--chart-3)",
  extraction: "var(--chart-4)",
  resolution: "var(--chart-5)",
  ask: "var(--chart-6)",
  trust: "var(--chart-7)",
};

export function dimensionColor(key: string): string {
  return CHART_VARS[key] ?? "var(--muted-foreground)";
}
