// Loaded on demand by the orders page (dynamic import).
export function summarize(items) {
  const units = items.reduce((n, it) => n + it.qty, 0);
  const total = items.reduce((n, it) => n + it.total, 0);
  return `${items.length} orders, ${units} units, $${total.toFixed(2)}`;
}
