import { expect, it } from "vitest";
import { parseWire } from "./wire";

it("reads the old mode name `safe` as `approve`, wherever a mode is carried", () => {
  expect(parseWire('{"cwd":"/a","mode":"safe"}')).toMatchObject({ mode: "approve" });
  expect(parseWire('{"type":"mode.changed","mode":"safe"}')).toMatchObject({ mode: "approve" });
  expect(parseWire('{"defaults":{"mode":"safe","auto_compact":true},"modes":["plan","safe"]}')).toEqual({
    defaults: { mode: "approve", auto_compact: true },
    modes: ["plan", "approve"],
  });
  expect(parseWire('{"settings":{"policy.mode":"safe"}}')).toEqual({ settings: { "policy.mode": "approve" } });
  expect(parseWire('{"input":{"mode":"safe"},"text":"safe"}')).toEqual({ input: { mode: "safe" }, text: "safe" });
});
