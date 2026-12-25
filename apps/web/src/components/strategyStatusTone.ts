import type { StrategyStatus } from "../api/schemas";
import type { BadgeTone } from "./ui";

export function statusTone(status: StrategyStatus): BadgeTone {
  switch (status) {
    case "VTS_ELIGIBLE":
    case "LIVE_ELIGIBLE":
      return "success";
    case "SHADOW":
      return "accent";
    case "RESEARCH":
      return "info";
    case "DEPRECATED":
      return "neutral";
    default: {
      const exhaustive: never = status;
      return exhaustive;
    }
  }
}
