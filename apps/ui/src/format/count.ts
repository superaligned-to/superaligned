const whole = new Intl.NumberFormat("en-US", { maximumFractionDigits: 0 });

const compact = new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 1 });

export const formatCount = (n: number): string => (Math.abs(n) >= 100_000 ? compact.format(n) : whole.format(n));

export const formatPercent = (n: number): string => `${n.toFixed(n >= 10 || n === 0 ? 0 : 1)}%`;
