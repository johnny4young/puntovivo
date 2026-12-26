/** True when a row or summary has only uncosted sales or returns and no costed activity. */
export function isPurelyUncostedRow(row: {
  costedRevenue?: number;
  cogs: number;
  uncostedRevenue?: number;
  uncostedLineCount?: number;
}): boolean {
  return (
    (row.costedRevenue ?? 0) === 0 &&
    row.cogs === 0 &&
    ((row.uncostedRevenue ?? 0) !== 0 || (row.uncostedLineCount ?? 0) > 0)
  );
}
