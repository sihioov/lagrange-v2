import type { WalkForwardFold } from "../api/schemas";
import {
  formatDate,
  formatKrw,
  formatNumber,
  formatPercent,
} from "../format";
import { type Locale, t } from "../i18n";
import { EmptyState } from "./ui";

export function WalkForwardFoldsTable({
  locale,
  strategyName,
  folds,
}: {
  locale: Locale;
  strategyName: string;
  folds: readonly WalkForwardFold[];
}) {
  return (
    <div className="compare-folds">
      <h4>
        {t(locale, "compare.foldTitle", { strategy: strategyName })}
      </h4>
      {folds.length === 0 ? (
        <EmptyState>{t(locale, "compare.foldEmpty")}</EmptyState>
      ) : (
        <div className="table-wrap">
          <table className="data-table">
            <thead>
              <tr>
                <th>{t(locale, "compare.colFold")}</th>
                <th>{t(locale, "compare.colTestStart")}</th>
                <th>{t(locale, "compare.colTestEnd")}</th>
                <th className="num">{t(locale, "compare.colFoldCagr")}</th>
                <th className="num">
                  {t(locale, "compare.colFoldExcessSharpe")}
                </th>
                <th className="num">{t(locale, "compare.colFoldMdd")}</th>
                <th className="num">
                  {t(locale, "compare.colFoldTurnover")}
                </th>
                <th className="num">{t(locale, "compare.colFoldTax")}</th>
                <th className="num">
                  {t(locale, "compare.colFoldLotDrag")}
                </th>
              </tr>
            </thead>
            <tbody>
              {folds.map((fold) => (
                <tr key={fold.fold_index}>
                  <td className="mono">{fold.fold_index + 1}</td>
                  <td className="mono">{formatDate(fold.test_start_date)}</td>
                  <td className="mono">{formatDate(fold.test_end_date)}</td>
                  <td className="num">{formatPercent(fold.cagr)}</td>
                  <td className="num">
                    {formatNumber(fold.excess_sharpe, 2)}
                  </td>
                  <td className="num">{formatPercent(fold.max_drawdown)}</td>
                  <td className="num">{formatPercent(fold.turnover)}</td>
                  <td className="num">
                    {formatKrw(fold.total_tax_paid, locale)}
                  </td>
                  <td className="num">
                    {formatPercent(fold.mean_lot_quantization_l1_drag)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
