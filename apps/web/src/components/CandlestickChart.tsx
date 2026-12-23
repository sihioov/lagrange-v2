import { useEffect, useRef } from "react";
import {
  CandlestickSeries,
  ColorType,
  CrosshairMode,
  HistogramSeries,
  createChart,
  type IChartApi,
  type ISeriesApi,
} from "lightweight-charts";

import type { StockBar } from "../api/schemas";

export function CandlestickChart({
  bars,
  emptyLabel,
  ariaLabel,
}: {
  bars: readonly StockBar[];
  emptyLabel: string;
  ariaLabel: string;
}) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const chartRef = useRef<IChartApi | null>(null);
  const candleRef = useRef<ISeriesApi<"Candlestick"> | null>(null);
  const volumeRef = useRef<ISeriesApi<"Histogram"> | null>(null);

  useEffect(() => {
    const container = containerRef.current;
    if (!container) {
      return;
    }

    const chart = createChart(container, {
      width: container.clientWidth || 640,
      height: container.clientHeight || 420,
      layout: {
        background: { type: ColorType.Solid, color: "transparent" },
        textColor: "#93a4b8",
        fontFamily:
          '"Pretendard Variable", Pretendard, system-ui, -apple-system, sans-serif',
        attributionLogo: false,
        panes: {
          separatorColor: "rgba(147, 164, 184, 0.22)",
          separatorHoverColor: "rgba(79, 198, 232, 0.35)",
        },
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

    chart.addPane();
    chart.panes()[0]?.setStretchFactor(3);
    chart.panes()[1]?.setStretchFactor(1);

    const candles = chart.addSeries(
      CandlestickSeries,
      {
        upColor: "#3ddc97",
        downColor: "#ff7a8a",
        borderUpColor: "#3ddc97",
        borderDownColor: "#ff7a8a",
        wickUpColor: "#3ddc97",
        wickDownColor: "#ff7a8a",
        priceLineVisible: false,
        lastValueVisible: true,
      },
      0,
    );

    const volume = chart.addSeries(
      HistogramSeries,
      {
        priceLineVisible: false,
        lastValueVisible: false,
        priceFormat: { type: "volume" },
      },
      1,
    );
    volume.priceScale().applyOptions({
      scaleMargins: { top: 0.15, bottom: 0 },
    });

    chartRef.current = chart;
    candleRef.current = candles;
    volumeRef.current = volume;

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
      candleRef.current = null;
      volumeRef.current = null;
    };
  }, []);

  useEffect(() => {
    const candles = candleRef.current;
    const volume = volumeRef.current;
    if (!candles || !volume) {
      return;
    }
    const valid = bars.filter(
      (bar) =>
        bar.date.length > 0 &&
        [bar.open, bar.high, bar.low, bar.close].every(Number.isFinite),
    );
    candles.setData(
      valid.map((bar) => ({
        time: bar.date,
        open: bar.open,
        high: bar.high,
        low: bar.low,
        close: bar.close,
      })),
    );
    volume.setData(
      valid.map((bar) => ({
        time: bar.date,
        value: bar.volume,
        color:
          bar.close >= bar.open
            ? "rgba(61, 220, 151, 0.42)"
            : "rgba(255, 122, 138, 0.42)",
      })),
    );
    chartRef.current?.timeScale().fitContent();
  }, [bars]);

  return (
    <div className="chart-wrap">
      <div
        className="chart-shell chart-shell-tall"
        ref={containerRef}
        role="img"
        aria-label={ariaLabel}
      />
      {bars.length === 0 && (
        <div className="chart-empty-overlay">{emptyLabel}</div>
      )}
    </div>
  );
}
