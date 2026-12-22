import { describe, expect, it } from "vitest";
import { NO_FILTERS, activityApiQuery, activityFiltersQuery, activityHash, dayStart, parseActivityFilters } from "../activityFilters";

describe("activityFilters", () => {
  it("round-trips through the tab's URL state, dropping what it does not know", () => {
    const f = parseActivityFilters("source=account:3&kind=cleanup,bogus,mirror&outcome=failed&from=2026-01-02&to=x&changes=1&q=report");
    expect(f).toEqual({ ...NO_FILTERS, source: "account:3", kinds: ["cleanup", "mirror"], outcomes: ["failed"], from: "2026-01-02", changes: true, q: "report" });
    expect(activityFiltersQuery(f)).toBe("source=account:3&kind=cleanup,mirror&outcome=failed&from=2026-01-02&changes=1&q=report");
    expect(parseActivityFilters(activityFiltersQuery(f))).toEqual(f);
    expect(activityFiltersQuery(NO_FILTERS)).toBe("");
    expect(parseActivityFilters("source=account:3 x").source).toBeNull();
  });

  it("asks the API for whole local days", () => {
    const q = new URLSearchParams(activityApiQuery({ ...NO_FILTERS, from: "2026-01-02", to: "2026-01-02", quiet: true }, "100:5"));
    expect(Number(q.get("from"))).toBe(dayStart("2026-01-02"));
    expect(Number(q.get("to"))).toBe(dayStart("2026-01-02") + 86_400);
    expect(q.get("quiet")).toBe("true");
    expect(q.get("cursor")).toBe("100:5");
  });

  it("links to the log filtered to an account", () => {
    expect(activityHash({ source: "account:7" })).toBe("#/settings/activity?source=account:7");
    expect(activityHash()).toBe("#/settings/activity");
  });
});
