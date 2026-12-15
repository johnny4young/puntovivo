/** Longest profitability range, shared by the report page and the API schema. */
export const PROFIT_MARGIN_MAX_RANGE_DAYS = 366;

const MS_PER_DAY = 86_400_000;

/**
 * True when two inclusive `YYYY-MM-DD` days span more than the limit. An
 * unparseable day is never "too long"; its own validation reports it.
 */
export function exceedsProfitMarginRange(fromDay: string, toDay: string): boolean {
  const spanDays = (Date.parse(toDay) - Date.parse(fromDay)) / MS_PER_DAY + 1;
  return spanDays > PROFIT_MARGIN_MAX_RANGE_DAYS;
}
