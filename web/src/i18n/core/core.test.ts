import { expect, it } from "vitest";
import { formatElapsed, formatTokens } from "./format";
import { t } from "./index";

it("fills arguments and picks the plural form", () => {
  expect(t("new.heading", { project: "orbit" })).toBe("What should change in orbit?");
  expect(t("changes.files", { n: 1 })).toBe("1 file");
  expect(t("changes.files", { n: 1200 })).toBe("1,200 files");
});

it("formats durations and token counts as the spec does", () => {
  expect([48_000, 72_000, 3_840_000].map(formatElapsed)).toEqual(["48s", "1m 12s", "1h 04m"]);
  expect([840, 7000, 41_200, 156_000, 1_000_000, 1_200_000].map(formatTokens)).toEqual([
    "840", "7K", "41.2K", "156K", "1M", "1.2M",
  ]);
});
