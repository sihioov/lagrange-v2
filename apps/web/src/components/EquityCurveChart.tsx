import { useEffect, useRef } from "react";
import {
  AreaSeries,
  ColorType,
  CrosshairMode,
  createChart,
  type IChartApi,
  type ISeriesApi,
} from "lightweight-charts";

export interface EquityPoint {
  date: string;
  nav: number;
}

export function EquityCurveChart({
  data,
  emptyLabel,
  ariaLabel,
}: {
  data: readonly EquityPoint[];
  emptyLabel: string;
  ariaLabel: string;
}) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const chartRef = useRef<IChartApi | null>(null);
  const seriesRef = useRef<ISeriesApi<"Area"> | null>(null);

  useEffect(() => {
    const container = containerRef.current;
    if (!container) {
      return;
    }

    const chart = createChart(container, {
      width: container.clientWidth || 640,
      height: container.clientHeight || 320,
      layout: {
        background: { type: ColorType.Solid, color: "transparent" },
        textColor: "#93a4b8",
        fontFamily:
          '"Pretendard Variable", Pretendard, system-ui, -apple-system, sans-serif',
        attributionLogo: false,
      },
      grid: {
        vertLines: { color: "rgba(147, 164, 184, 0.08)" },
        horzLines: { color: "rgba(147, 164, 184, 0.08)" },
      },
      rightPriceScale: { borderColor: "rgba(147, 164, 184, 0.22)" },
      timeScale: {
        borderColor: "rgba(147, 164, 184, 0.22)",
        rightOffset: 4,
        timeVisible: false,
      },
      crosshair: { mode: CrosshairMode.Normal },
      localization: { locale: "ko-KR" },
      handleScroll: {
        mouseWheel: false,
        pressedMouseMove: true,
        horzTouchDrag: true,
        vertTouchDrag: false,
      },
      handleScale: {
        mouseWheel: true,
        pinch: true,
        axisPressedMouseMove: true,
      },
    });

    const series = chart.addSeries(AreaSeries, {
      lineColor: "#4fc6e8",
      topColor: "rgba(79, 198, 232, 0.28)",
      bottomColor: "rgba(79, 198, 232, 0.02)",
      lineWidth: 2,
      priceLineVisible: false,
      lastValueVisible: true,
    });

    chartRef.current = chart;
    seriesRef.current = series;

    const observer = new ResizeObserver((entries) => {
      const entry = entries[0];
      if (!entry) {
        return;
      }
      const { width, height } = entry.contentRect;
      if (width > 0 && height > 0) {
        chart.applyOptions({
          width: Math.floor(width),
          height: Math.floor(height),
        });
      }
    });
    observer.observe(container);

    return () => {
      observer.disconnect();
      chart.remove();
      chartRef.current = null;
      seriesRef.current = null;
    };
  }, []);

  useEffect(() => {
    const series = seriesRef.current;
    if (!series) {
      return;
    }
    series.setData(
      data
        .filter((point) => Number.isFinite(point.nav) && point.date.length > 0)
        .map((point) => ({ time: point.date, value: point.nav })),
    );
    chartRef.current?.timeScale().fitContent();
  }, [data]);

  return (
    <div className="chart-wrap">
      <div className="chart-shell" ref={containerRef} role="img" aria-label={ariaLabel} />
      {data.length === 0 && (
        <div className="chart-empty-overlay">{emptyLabel}</div>
      )}
    </div>
  );
}
